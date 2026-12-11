//! Host-side Bot Routine Scheduler with 6 production safeguards and idempotent migration of
//! legacy Desktop `schedules.json` tasks into persistent Bot Routines.
//!
//! The 6 safeguards enforced across scheduled ticks and manual `trigger_routine_now` invocations:
//! 1. **Wake-settle & Missed-Run Guard**: detects wall-clock sleep/wake jumps (`> 120s`), settles
//!    for `30s` before scanning, and honors `Skip` / `RunOnceWithinGrace` without catch-up storms
//!    or resetting failure counters.
//! 2. **At-Most-Once Crash Guarantee**: claims `(routine_id, scheduled_instant)` atomically via
//!    SQLite `INSERT OR IGNORE` and disables `Once` routines upon claim.
//! 3. **Global `ESTOP` Safeguard**: short-circuits to `SkippedEstop` with zero LLM runs and zero
//!    increment to `consecutive_failures`.
//! 4. **Zero-Token `precheck_cmd` Safeguard**: strictly validates `target_project_id`, policy-checks
//!    `cwd` via [`BotPolicySnapshot`], strips sensitive host env vars, runs the isolated process
//!    group with bounded timeout, and skips (`SkippedPrecheck`) on non-zero exit with zero tokens.
//! 5. **`AgentUsageManager` Quota Hold + Backup Model Fallback**: skips exhausted cached instances
//!    onto `bot.backup_models`, or computes exact multi-window hold expiry (`min_c max_w resets_at`)
//!    and records `SkippedQuota` when all candidates are exhausted.
//! 6. **Execution, Quiet Run Folding & 10-Failure Fatigue Rule**: routes into `BotHome`,
//!    `ReuseSideThread` (re-validating target project match), or `Isolated` (with shared Git
//!    Worktree allocation + rollback), folds `bot_quiet_finish` and `[[no-update]]` runs into
//!    `QuietOk` (`silent_unread = true` under `thread_state_lock`), and creates a single atomic
//!    `NeedsYou` alert Work Item when 10 consecutive failures auto-pause a Routine.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use pigcode_protocol::{
    AgentUsageWindow, BotAvatarConfig, BotCodeWorktreeMode, BotCreateParams, BotId,
    BotItemQuestion, BotPermissionLevel, BotRoutineId, BotRoutineMissedPolicy, BotRoutineRunId,
    BotRoutineRunStatus, BotRoutineRunSummary, BotRoutineSessionMode, BotRoutineTriggerKind,
    BotTaskState, BotThreadKind, BotUpdateParams, InitiatorKind, ProjectId, ProjectSummary, RunId,
    RunStatus, ThreadId,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::agents::process_tree::{configure_isolated_command, kill_process_group};
use crate::config::write_private_file_atomic;
use crate::crypto::ENV_CREDENTIAL_KEY;
use crate::git::cli::{GitError, resolve_repo_layout};
use crate::storage::bots::permission_level_to_thread_mode;
use crate::storage::{
    BotRecord, BotRoutineRecord, BotRoutineRunRecord, NewBotSideThread, ThreadItemKind,
    UpsertBotRoutine, now_utc_iso8601,
};

use super::BotError;
use super::approvals::{PolicyApprovalRequest, approval_fingerprint};
use super::cron::{MAX_ROUTINE_INTERVAL_SECS, MIN_OWNER_ROUTINE_INTERVAL_SECS, compute_next_run};
use super::home::BotHome;
#[cfg(unix)]
use super::home::same_unix_file_identity;
use super::policy::{PolicyAction, PolicyOutcome};
use super::service::{BotItemAskParams, BotRunRequest, BotService, WorktreeRollback};

/// Default interval between background due-routine scans (`15s`).
pub const DEFAULT_ROUTINE_TICK_INTERVAL: Duration = Duration::from_secs(15);

/// Default wall-clock vs monotonic jump threshold indicating system sleep/wake (`120s`).
pub const DEFAULT_WAKE_JUMP_THRESHOLD: Duration = Duration::from_secs(120);

/// Default delay after a detected sleep/wake jump before scanning due routines (`30s`).
pub const DEFAULT_WAKE_SETTLE_DELAY: Duration = Duration::from_secs(30);

/// Default timeout for a routine's zero-token `precheck_cmd` subprocess (`60s`).
pub const DEFAULT_PRECHECK_TIMEOUT: Duration = Duration::from_secs(60);

/// Default safety buffer added after an exhausted quota window's `resets_at_ms` (`60s`).
pub const DEFAULT_QUOTA_HOLD_BUFFER: Duration = Duration::from_secs(60);

/// Default fallback quota hold duration when an exhausted window omits `resets_at_ms` (`300s`).
pub const DEFAULT_QUOTA_HOLD_FALLBACK: Duration = Duration::from_secs(300);

/// Default maximum number of due routines processed per scheduler tick (`32`).
pub const DEFAULT_MAX_DUE_PER_TICK: u32 = 32;

/// Default maximum number of concurrently monitored routine dispatches (`8`).
pub const DEFAULT_MAX_CONCURRENT_DISPATCHES: usize = 8;

/// Consecutive failure count at which a Routine is automatically paused and escalates a
/// `NeedsYou` Work Item (Fatigue Rule).
pub const DEFAULT_FATIGUE_FAILURE_THRESHOLD: u32 = 10;

/// Legacy Desktop schedule file name inside `profile_dir`.
pub const LEGACY_SCHEDULES_FILE_NAME: &str = "schedules.json";

/// Idempotency marker written atomically once legacy Desktop schedules have been migrated.
pub const LEGACY_SCHEDULES_MIGRATED_FILE_NAME: &str = "schedules.json.migrated";

/// Standalone assistant text sentinel requesting quiet completion folding.
pub const NO_UPDATE_SENTINEL: &str = "[[no-update]]";

/// Grace floor (seconds) for normal tick lag so `BotRoutineMissedPolicy::Skip` does not skip
/// slots that are merely slightly behind the 15s tick cadence.
const MISSED_SKIP_GRACE_FLOOR_SECS: i64 = 90;

/// Maximum byte size (`2 MiB`) accepted when reading legacy `<profile_dir>/schedules.json`.
const MAX_LEGACY_SCHEDULES_BYTES: usize = 2 * 1024 * 1024;

/// Maximum number of owed transactional outbox events drained on each tick.
const DEFAULT_OUTBOX_DRAIN_BATCH: u32 = 16;

/// Maximum characters stored in `bot_routine_runs.summary`.
const MAX_ROUTINE_SUMMARY_CHARS: usize = 512;

/// Maximum stderr bytes captured from `precheck_cmd` for concise failure diagnostics.
const MAX_PRECHECK_STDERR_CAPTURE_BYTES: usize = 512;

/// Brief grace window given to an in-flight monitor when `shutdown()` signals stop so already
/// finishing fast runs settle cleanly without delaying Host shutdown.
const SHUTDOWN_MONITOR_GRACE: Duration = Duration::from_millis(150);

/// Overall upper bound waited by [`BotRoutineScheduler::shutdown`] for spawned dispatch tasks.
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Configuration knobs for [`BotRoutineScheduler`].
#[derive(Debug, Clone)]
pub struct RoutineSchedulerConfig {
    pub tick_interval: Duration,
    pub wake_jump_threshold: Duration,
    pub wake_settle_delay: Duration,
    pub precheck_timeout: Duration,
    pub quota_hold_buffer: Duration,
    pub default_quota_hold_fallback: Duration,
    pub max_due_per_tick: u32,
    pub max_concurrent_dispatches: usize,
    pub enable_background_loop: bool,
}

impl Default for RoutineSchedulerConfig {
    fn default() -> Self {
        Self {
            tick_interval: DEFAULT_ROUTINE_TICK_INTERVAL,
            wake_jump_threshold: DEFAULT_WAKE_JUMP_THRESHOLD,
            wake_settle_delay: DEFAULT_WAKE_SETTLE_DELAY,
            precheck_timeout: DEFAULT_PRECHECK_TIMEOUT,
            quota_hold_buffer: DEFAULT_QUOTA_HOLD_BUFFER,
            default_quota_hold_fallback: DEFAULT_QUOTA_HOLD_FALLBACK,
            max_due_per_tick: DEFAULT_MAX_DUE_PER_TICK,
            max_concurrent_dispatches: DEFAULT_MAX_CONCURRENT_DISPATCHES,
            enable_background_loop: true,
        }
    }
}

/// Summary returned by [`migrate_legacy_desktop_schedules`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyScheduleMigrationReport {
    pub imported: usize,
    pub skipped: usize,
    pub already_migrated: bool,
    pub bot_id: Option<BotId>,
}

/// Exact legacy Desktop `ScheduledTask` JSON schema (`apps/desktop/src/state.rs`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyScheduledTask {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    project_id: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    interval_mins: u32,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    next_run_epoch_secs: Option<i64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LegacyMigrationMarker {
    migrated_at: String,
    bot_id: Option<String>,
    imported: usize,
    skipped: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModelCandidate {
    agent_id: String,
    instance_id: Option<String>,
    model_id: Option<String>,
    effort: Option<String>,
}

struct ResolvedRoutineThread {
    thread_id: ThreadId,
    enable_checkpoints: Option<bool>,
    created_new_thread: bool,
    previous_reuse_thread: Option<Option<ThreadId>>,
    worktree_rollback: Option<WorktreeRollback>,
}

enum PrecheckOutcome {
    Passed,
    AwaitingApproval,
    Skipped(String),
    Failed(String),
    ShutdownCancelled,
}

enum DispatchExecutionMode {
    /// Used by `tick_at` inside a spawned worker task: awaits `wait_for_run` inline without
    /// spawning a second task.
    AwaitInline,
    /// Used by `trigger_routine_now`: returns the `Running` summary immediately after
    /// `start_bot_run` and spawns a tracked background monitor task holding `permit`.
    SpawnMonitor,
}

#[derive(Default)]
struct DispatchRegistry {
    shutting_down: bool,
    tasks: HashMap<u64, JoinHandle<()>>,
}

struct DispatchTaskGuard {
    inner: Arc<RoutineSchedulerInner>,
    task_id: u64,
}

impl Drop for DispatchTaskGuard {
    fn drop(&mut self) {
        {
            let mut reg = self
                .inner
                .dispatch_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _removed = reg.tasks.remove(&self.task_id);
        }
        let prev = self.inner.in_flight_count.fetch_sub(1, Ordering::AcqRel);
        let next = prev.saturating_sub(1);
        let _prev_val = self.inner.in_flight_tx.send_replace(next);
    }
}

struct RoutineSchedulerInner {
    service: BotService,
    config: RoutineSchedulerConfig,
    wake_notify: Notify,
    shutdown_tx: watch::Sender<bool>,
    dispatch_semaphore: Arc<Semaphore>,
    bg_handle: AsyncMutex<Option<JoinHandle<()>>>,
    next_task_id: AtomicU64,
    dispatch_registry: StdMutex<DispatchRegistry>,
    reuse_thread_locks: StdMutex<HashMap<BotRoutineId, Arc<AsyncMutex<()>>>>,
    in_flight_count: AtomicUsize,
    in_flight_tx: watch::Sender<usize>,
}

/// Cloneable Host-side Bot Routine Scheduler handle.
#[derive(Clone)]
pub struct BotRoutineScheduler {
    inner: Arc<RoutineSchedulerInner>,
}

impl fmt::Debug for BotRoutineScheduler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BotRoutineScheduler")
            .field("config", &self.inner.config)
            .field(
                "in_flight_dispatches",
                &self.inner.in_flight_count.load(Ordering::Acquire),
            )
            .finish()
    }
}

impl BotRoutineScheduler {
    /// Starts a new [`BotRoutineScheduler`] backed by `service` and `config`.
    ///
    /// When `config.enable_background_loop` is `false`, no background ticker is spawned and
    /// callers drive scans deterministically via [`Self::tick_once`].
    #[must_use]
    pub fn start(service: BotService, config: RoutineSchedulerConfig) -> Self {
        let max_dispatches = config.max_concurrent_dispatches.max(1);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (in_flight_tx, _in_flight_rx) = watch::channel(0usize);

        let inner = Arc::new(RoutineSchedulerInner {
            service,
            config: config.clone(),
            wake_notify: Notify::new(),
            shutdown_tx,
            dispatch_semaphore: Arc::new(Semaphore::new(max_dispatches)),
            bg_handle: AsyncMutex::new(None),
            next_task_id: AtomicU64::new(1),
            dispatch_registry: StdMutex::new(DispatchRegistry::default()),
            reuse_thread_locks: StdMutex::new(HashMap::new()),
            in_flight_count: AtomicUsize::new(0),
            in_flight_tx,
        });

        let scheduler = Self {
            inner: Arc::clone(&inner),
        };

        if config.enable_background_loop {
            let loop_scheduler = scheduler.clone();
            let handle = tokio::spawn(async move {
                loop_scheduler.run_background_loop(shutdown_rx).await;
            });
            if let Ok(mut guard) = inner.bg_handle.try_lock() {
                *guard = Some(handle);
            }
            inner.service.wake_side_task_queue();
        }

        scheduler
    }

    /// Signals the background loop to wake immediately and scan newly created/enabled routines
    /// without waiting for the next `tick_interval`.
    pub fn wake(&self) {
        self.inner.wake_notify.notify_one();
    }

    /// Executes a single deterministic scheduling tick: drains owed transactional item outbox
    /// wakeups (best-effort) and processes up to `config.max_due_per_tick` due routines.
    ///
    /// Claimed routines execute concurrently inside tracked worker tasks bounded by
    /// `max_concurrent_dispatches` so a slow `precheck_cmd` never head-of-line blocks other Bots.
    /// Returns the number of due routines handled (skipped-missed or claimed).
    pub async fn tick_once(&self) -> Result<usize, BotError> {
        self.tick_at(Utc::now()).await
    }

    async fn tick_at(&self, now: DateTime<Utc>) -> Result<usize, BotError> {
        if *self.inner.shutdown_tx.borrow() {
            return Ok(0);
        }

        // Best-effort transactional outbox wakeup drain so answered NeedsYou items never stall.
        if let Err(err) = self
            .inner
            .service
            .drain_item_outbox(DEFAULT_OUTBOX_DRAIN_BATCH)
            .await
        {
            warn!(
                error = %err,
                "best-effort bot item outbox drain failed during routine tick"
            );
        }

        let now_iso = now.to_rfc3339_opts(SecondsFormat::Millis, true);
        let due_routines = self
            .inner
            .service
            .storage()
            .list_due_bot_routines(&now_iso, self.inner.config.max_due_per_tick)
            .await?;

        let mut processed = self.resume_answered_prechecks(now).await?;
        let skip_grace_secs = MISSED_SKIP_GRACE_FLOOR_SECS.max(
            i64::try_from(self.inner.config.tick_interval.as_secs())
                .unwrap_or(15)
                .saturating_mul(2),
        );

        for mut routine in due_routines {
            if *self.inner.shutdown_tx.borrow() {
                break;
            }

            let Some(scheduled_instant_str) = routine.next_run_at.as_deref() else {
                continue;
            };
            let scheduled_dt = match DateTime::parse_from_rfc3339(scheduled_instant_str) {
                Ok(parsed) => parsed.with_timezone(&Utc),
                Err(err) => {
                    warn!(
                        routine_id = %routine.id.0,
                        next_run_at = scheduled_instant_str,
                        error = %err,
                        "auto-pausing routine with corrupt next_run_at timestamp"
                    );
                    self.pause_corrupt_routine(&routine, "invalid-schedule")
                        .await;
                    continue;
                }
            };

            let next_future_iso = match compute_next_future_iso(&routine, now) {
                Ok(next) => next,
                Err(err) => {
                    warn!(
                        routine_id = %routine.id.0,
                        error = %err,
                        "auto-pausing routine whose schedule failed to compute next firing instant"
                    );
                    self.pause_corrupt_routine(&routine, "invalid-schedule")
                        .await;
                    continue;
                }
            };

            // Safeguard 1: Missed-Run Guard (prevent catch-up storms after sleep/offline windows).
            let missed_age = now.signed_duration_since(scheduled_dt);
            let is_missed = match routine.missed_run_policy {
                BotRoutineMissedPolicy::Skip => {
                    missed_age > ChronoDuration::seconds(skip_grace_secs)
                }
                BotRoutineMissedPolicy::RunOnceWithinGrace => {
                    missed_age > ChronoDuration::seconds(i64::from(routine.grace_secs))
                }
            };

            if is_missed {
                self.advance_missed_routine(&routine, next_future_iso)
                    .await?;
                processed += 1;
                continue;
            }

            // Respect max_concurrent_dispatches without blocking the tick loop.
            let Ok(permit) = Arc::clone(&self.inner.dispatch_semaphore).try_acquire_owned() else {
                debug!(
                    max_concurrent = self.inner.config.max_concurrent_dispatches,
                    "routine dispatch semaphore saturated; deferring remaining due routines to next tick"
                );
                break;
            };

            if *self.inner.shutdown_tx.borrow() {
                drop(permit);
                break;
            }

            // Atomically check AND reserve a per-Bot `max_concurrent_tasks` admission slot BEFORE
            // claiming the routine slot so saturated Bots defer cleanly to the next tick without
            // permanently disabling `Once` routines or allowing concurrent workers to overshoot.
            let admission_guard = if routine.session_mode != BotRoutineSessionMode::BotHome
                && let Ok(Some(bot)) = self.inner.service.storage().get_bot(&routine.bot_id).await
            {
                let max_tasks = bot.max_concurrent_tasks.max(1);
                match self
                    .inner
                    .service
                    .try_reserve_side_task_admission(&bot.id, max_tasks, true)
                    .await
                {
                    Ok(Some(guard)) => Some(guard),
                    Ok(None) => {
                        debug!(
                            bot_id = %bot.id.0,
                            routine_id = %routine.id.0,
                            max_tasks,
                            "bot at max_concurrent_tasks; deferring routine before slot claim"
                        );
                        drop(permit);
                        continue;
                    }
                    Err(err) => {
                        debug!(
                            bot_id = %bot.id.0,
                            routine_id = %routine.id.0,
                            error = %err,
                            "failed to check bot max_concurrent_tasks before slot claim"
                        );
                        drop(permit);
                        continue;
                    }
                }
            } else {
                None
            };

            // Safeguard 2: At-Most-Once Crash Guarantee via atomic INSERT OR IGNORE claim.
            let Some(ledger) = self
                .inner
                .service
                .storage()
                .try_claim_routine_slot(
                    &routine.id,
                    scheduled_instant_str,
                    next_future_iso.as_deref(),
                )
                .await?
            else {
                // Already claimed by a previous execution or concurrent tick.
                drop(admission_guard);
                continue;
            };

            if routine.trigger_kind == BotRoutineTriggerKind::Once {
                // `try_claim_routine_slot` atomically disables non-manual `Once` routines inside
                // the same `IMMEDIATE` transaction; mirror that state on the in-memory copy.
                routine.enabled = false;
                routine.next_run_at = None;
            }

            // Spawn the claimed routine pipeline into a tracked worker task so slow prechecks
            // never head-of-line block remaining due routines or outbox draining.
            self.spawn_claimed_routine_worker(routine, ledger, now, permit, None, admission_guard)
                .await;
            processed += 1;
        }

        self.dispatch_waiting_side_tasks().await?;
        Ok(processed)
    }

    /// Triggers a single Routine immediately using a `manual:<uuid>` slot key while honoring
    /// ESTOP, archived/paused Bot checks, precheck, quota hold/fallback, and session mode without
    /// disturbing the routine's scheduled `next_run_at`.
    pub async fn trigger_routine_now(
        &self,
        routine_id: &BotRoutineId,
    ) -> Result<BotRoutineRunSummary, BotError> {
        if *self.inner.shutdown_tx.borrow() {
            return Err(BotError::Conflict("例程调度器正在停止".to_owned()));
        }

        let storage = self.inner.service.storage();
        let routine = storage
            .get_bot_routine(routine_id)
            .await?
            .ok_or_else(|| BotError::NotFound(format!("未找到例程 `{}`", routine_id.0)))?;

        let bot = storage
            .get_bot(&routine.bot_id)
            .await?
            .ok_or_else(|| BotError::NotFound(format!("未找到 Bot `{}`", routine.bot_id.0)))?;
        if bot.archived_at.is_some() {
            return Err(BotError::Conflict(format!("Bot `{}` 已归档", bot.id.0)));
        }
        if bot.paused {
            return Err(BotError::Conflict(format!("Bot `{}` 已暂停", bot.id.0)));
        }

        let permit = Arc::clone(&self.inner.dispatch_semaphore)
            .acquire_owned()
            .await
            .map_err(|_| BotError::Conflict("例程调度器正在停止".to_owned()))?;

        // Re-check shutdown and reload live routine/bot after awaiting semaphore permit so
        // concurrent edits, pauses, archives, or scheduled ticks cannot be clobbered.
        if *self.inner.shutdown_tx.borrow() {
            drop(permit);
            return Err(BotError::Conflict("例程调度器正在停止".to_owned()));
        }
        let routine = storage
            .get_bot_routine(routine_id)
            .await?
            .ok_or_else(|| BotError::NotFound(format!("未找到例程 `{}`", routine_id.0)))?;
        let bot = storage
            .get_bot(&routine.bot_id)
            .await?
            .ok_or_else(|| BotError::NotFound(format!("未找到 Bot `{}`", routine.bot_id.0)))?;
        if bot.archived_at.is_some() {
            drop(permit);
            return Err(BotError::Conflict(format!("Bot `{}` 已归档", bot.id.0)));
        }
        if bot.paused {
            drop(permit);
            return Err(BotError::Conflict(format!("Bot `{}` 已暂停", bot.id.0)));
        }

        let manual_slot = format!("manual:{}", Uuid::new_v4());
        // `try_claim_routine_slot_in_tx` leaves `next_run_at` untouched for `manual:*` slots.
        let ledger = storage
            .try_claim_routine_slot(&routine.id, &manual_slot, None)
            .await?
            .ok_or_else(|| {
                BotError::Conflict(format!(
                    "failed to claim manual slot for routine `{}`",
                    routine.id.0
                ))
            })?;

        Box::pin(self.execute_claimed_routine(
            routine,
            ledger,
            Utc::now(),
            permit,
            DispatchExecutionMode::SpawnMonitor,
            None,
            None,
        ))
        .await
    }

    /// Waits until all currently spawned routine dispatch worker/monitor tasks have settled.
    pub async fn wait_for_active_dispatches(&self) {
        let mut rx = self.inner.in_flight_tx.subscribe();
        let _settled = rx.wait_for(|&count| count == 0).await;
    }

    /// Signals shutdown, closes the dispatch semaphore, awaits the background tick loop cleanly,
    /// waits briefly for spawned routine dispatch tasks, and aborts any remaining stragglers so
    /// zero detached tasks touch storage after shutdown returns.
    pub async fn shutdown(&self) {
        let _prev = self.inner.shutdown_tx.send_replace(true);
        self.inner.dispatch_semaphore.close();
        self.inner.wake_notify.notify_waiters();

        let bg_handle = {
            let mut guard = self.inner.bg_handle.lock().await;
            guard.take()
        };
        if let Some(handle) = bg_handle
            && let Err(err) = handle.await
        {
            debug!(error = %err, "routine scheduler background loop join error during shutdown");
        }

        let handles: Vec<JoinHandle<()>> = {
            let mut reg = self
                .inner
                .dispatch_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            reg.shutting_down = true;
            reg.tasks.drain().map(|(_, handle)| handle).collect()
        };

        if !handles.is_empty() {
            let deadline = tokio::time::Instant::now() + SHUTDOWN_DRAIN_TIMEOUT;
            for mut handle in handles {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero()
                    || tokio::time::timeout(remaining, &mut handle).await.is_err()
                {
                    handle.abort();
                    let _aborted = handle.await;
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Background Loop (Safeguard 1: Sleep/Wake Jump Detection)
    // -----------------------------------------------------------------------

    async fn run_background_loop(&self, mut shutdown_rx: watch::Receiver<bool>) {
        let mut last_tick_wall = Utc::now();
        let mut last_tick_mono = Instant::now();
        let tick_interval = self
            .inner
            .config
            .tick_interval
            .max(Duration::from_millis(50));
        let mut next_tick = tokio::time::Instant::now() + tick_interval;

        loop {
            if *shutdown_rx.borrow() {
                return;
            }

            let sleep = tokio::time::sleep_until(next_tick);
            tokio::pin!(sleep);
            tokio::select! {
                biased;
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        return;
                    }
                    continue;
                }
                () = self.inner.wake_notify.notified() => {}
                () = &mut sleep => {}
                () = self.inner.service.side_task_queue_changed() => {
                    if let Err(error) = self.dispatch_waiting_side_tasks().await {
                        warn!(%error, "Bot side task queue scan failed");
                    }
                    continue;
                }
            }

            if *shutdown_rx.borrow() {
                return;
            }

            let now_wall = Utc::now();
            let now_mono = Instant::now();
            let wall_elapsed = now_wall.signed_duration_since(last_tick_wall);
            let mono_elapsed = now_mono.saturating_duration_since(last_tick_mono);

            if detect_wake_jump(
                wall_elapsed,
                mono_elapsed,
                self.inner.config.wake_jump_threshold,
            ) {
                info!(
                    wall_elapsed_secs = wall_elapsed.num_seconds(),
                    mono_elapsed_secs = mono_elapsed.as_secs(),
                    settle_secs = self.inner.config.wake_settle_delay.as_secs(),
                    "detected system sleep/wake clock jump; settling before scanning due routines"
                );
                let settle_sleep = tokio::time::sleep(self.inner.config.wake_settle_delay);
                tokio::pin!(settle_sleep);
                tokio::select! {
                    biased;
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            return;
                        }
                    }
                    () = &mut settle_sleep => {}
                }
                if *shutdown_rx.borrow() {
                    return;
                }
            }

            if detect_host_power_state().await == HostPowerState::DarkWake {
                debug!(
                    "skipping background routine tick while macOS host is in Dark Wake / maintenance sleep"
                );
                last_tick_wall = Utc::now();
                last_tick_mono = Instant::now();
                next_tick = tokio::time::Instant::now() + tick_interval;
                continue;
            }

            if let Err(err) = self.tick_once().await {
                warn!(error = %err, "BotRoutineScheduler background tick failed");
            }

            last_tick_wall = Utc::now();
            last_tick_mono = Instant::now();
            next_tick = tokio::time::Instant::now() + tick_interval;
        }
    }

    async fn advance_missed_routine(
        &self,
        routine: &BotRoutineRecord,
        next_future_iso: Option<String>,
    ) -> Result<(), BotError> {
        let storage = self.inner.service.storage();
        let disable_if_none =
            routine.trigger_kind == BotRoutineTriggerKind::Once || next_future_iso.is_none();
        let updated = storage
            .advance_routine_next_run_if_enabled(
                &routine.id,
                next_future_iso.clone(),
                disable_if_none,
            )
            .await?;
        if updated {
            debug!(
                routine_id = %routine.id.0,
                next_run_at = ?next_future_iso,
                disable_if_none,
                "advanced missed routine without catch-up storm or failure counter reset"
            );
            self.inner.service.emit_bot_changed(&routine.bot_id).await;
        }
        Ok(())
    }

    async fn pause_corrupt_routine(&self, routine: &BotRoutineRecord, reason: &str) {
        match self
            .inner
            .service
            .storage()
            .auto_pause_corrupt_routine(&routine.id, reason.to_owned())
            .await
        {
            Ok(true) => {
                self.inner.service.emit_bot_changed(&routine.bot_id).await;
            }
            Ok(false) => {}
            Err(err) => {
                warn!(
                    routine_id = %routine.id.0,
                    error = %err,
                    "failed to auto-pause routine with corrupt schedule"
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Tracked Task Registration & Claimed Execution Pipeline (Safeguards 3-6)
    // -----------------------------------------------------------------------

    fn spawn_tracked_dispatch<F>(&self, fut_builder: F) -> bool
    where
        F: FnOnce(DispatchTaskGuard) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>>,
    {
        let inner = Arc::clone(&self.inner);
        let task_id = inner.next_task_id.fetch_add(1, Ordering::Relaxed);

        // Lock registry across shutdown check + spawn insertion so shutdown() can never race
        // with a concurrent spawn and miss a task handle.
        let mut reg = inner
            .dispatch_registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if reg.shutting_down || *inner.shutdown_tx.borrow() {
            return false;
        }

        let prev = inner.in_flight_count.fetch_add(1, Ordering::AcqRel);
        let _prev_val = inner.in_flight_tx.send_replace(prev + 1);
        let guard = DispatchTaskGuard {
            inner: Arc::clone(&inner),
            task_id,
        };
        let handle = tokio::spawn(fut_builder(guard));
        reg.tasks.insert(task_id, handle);
        true
    }

    async fn resume_answered_prechecks(&self, now: DateTime<Utc>) -> Result<usize, BotError> {
        let service = &self.inner.service;
        if service.estop_status().engaged || *self.inner.shutdown_tx.borrow() {
            return Ok(0);
        }
        let storage = service.storage();
        let mut processed = 0;
        for approval in storage
            .list_answered_prechecks(self.inner.config.max_due_per_tick)
            .await?
        {
            let Ok(permit) = Arc::clone(&self.inner.dispatch_semaphore).try_acquire_owned() else {
                break;
            };
            let Some((item, execution)) = storage.claim_precheck_approval(&approval).await? else {
                continue;
            };
            let bot_id = item.bot_id.clone();
            service.emit_item_changed(&item.into_summary(service.host_id()));
            service.emit_bot_changed(&bot_id).await;
            if let Some((routine, ledger)) = execution {
                self.spawn_claimed_routine_worker(
                    routine,
                    ledger,
                    now,
                    permit,
                    Some(approval.fingerprint),
                    None,
                )
                .await;
            }
            processed += 1;
        }
        Ok(processed)
    }

    async fn dispatch_waiting_side_tasks(&self) -> Result<(), BotError> {
        let service = &self.inner.service;
        if service.estop_status().engaged || *self.inner.shutdown_tx.borrow() {
            return Ok(());
        }
        let bots = service
            .storage()
            .bots_with_side_task_slots(self.inner.config.max_due_per_tick)
            .await?;
        for bot in bots {
            let Ok(permit) = Arc::clone(&self.inner.dispatch_semaphore).try_acquire_owned() else {
                break;
            };
            let service = service.clone();
            let shutdown = self.inner.shutdown_tx.subscribe();
            let spawned = self.spawn_tracked_dispatch(move |guard| {
                Box::pin(async move {
                    let _guard = guard;
                    let result = service.dispatch_next_side_task(&bot, &shutdown).await;
                    drop(permit);
                    match result {
                        Ok(true) => service.wake_side_task_queue(),
                        Ok(false) => {}
                        Err(error) => {
                            warn!(bot_id = %bot.0, %error, "Bot side task queue dispatch failed")
                        }
                    }
                })
            });
            if !spawned {
                break;
            }
        }
        Ok(())
    }

    async fn spawn_claimed_routine_worker(
        &self,
        routine: BotRoutineRecord,
        ledger: BotRoutineRunRecord,
        now: DateTime<Utc>,
        permit: OwnedSemaphorePermit,
        approved_precheck: Option<String>,
        admission_guard: Option<super::service::AdmissionSlotGuard>,
    ) {
        let scheduler = self.clone();
        let ledger_id_worker = ledger.id.clone();
        let ledger_id_fallback = ledger.id.clone();
        let spawned = self.spawn_tracked_dispatch(move |guard| {
            Box::pin(async move {
                let _guard = guard;
                if let Err(err) = scheduler
                    .execute_claimed_routine(
                        routine.clone(),
                        ledger,
                        now,
                        permit,
                        DispatchExecutionMode::AwaitInline,
                        approved_precheck,
                        admission_guard,
                    )
                    .await
                {
                    warn!(
                        routine_id = %routine.id.0,
                        error = %err,
                        "routine worker execution pipeline failed unexpectedly"
                    );
                    let _settled = scheduler
                        .inner
                        .service
                        .storage()
                        .settle_interrupted_routine_run(
                            &ledger_id_worker,
                            None,
                            Some(truncate_summary(&format!("例程执行异常：{err}"))),
                        )
                        .await;
                }
            })
        });

        if !spawned {
            // Scheduler began shutting down between slot claim and worker spawn; settle inline
            // without spawning detached work or incrementing consecutive_failures.
            let _settled = self
                .inner
                .service
                .storage()
                .settle_interrupted_routine_run(
                    &ledger_id_fallback,
                    None,
                    Some("因主机关闭而中断".to_owned()),
                )
                .await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_claimed_routine(
        &self,
        routine: BotRoutineRecord,
        ledger: BotRoutineRunRecord,
        now: DateTime<Utc>,
        permit: OwnedSemaphorePermit,
        mode: DispatchExecutionMode,
        approved_precheck: Option<String>,
        mut admission_guard: Option<super::service::AdmissionSlotGuard>,
    ) -> Result<BotRoutineRunSummary, BotError> {
        let service = &self.inner.service;
        let storage = service.storage();

        // Safeguard 3: Global ESTOP short-circuit (zero LLM tokens, consecutive_failures untouched).
        let estop = service.estop().status();
        if estop.engaged {
            let reason = match estop
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(detail) => format!("已跳过：全局急停已激活（{detail}）"),
                None => "已跳过：全局急停已激活".to_owned(),
            };
            let (finished, _) = storage
                .finish_routine_run(
                    &ledger.id,
                    BotRoutineRunStatus::SkippedEstop,
                    None,
                    Some(truncate_summary(&reason)),
                    DEFAULT_FATIGUE_FAILURE_THRESHOLD,
                )
                .await?;
            let summary = finished.into_summary();
            service.emit_routine_changed(&routine.bot_id, &summary);
            return Ok(summary);
        }

        // Load a fresh Bot snapshot (guarding against concurrent archive/pause/delete).
        let Some(bot) = storage.get_bot(&routine.bot_id).await? else {
            let (finished, _) = storage
                .finish_routine_run(
                    &ledger.id,
                    BotRoutineRunStatus::Failed,
                    None,
                    Some("所属 Bot 已不存在".to_owned()),
                    0,
                )
                .await?;
            let summary = finished.into_summary();
            service.emit_routine_changed(&routine.bot_id, &summary);
            return Ok(summary);
        };
        if bot.archived_at.is_some() || bot.paused {
            let reason = if bot.archived_at.is_some() {
                "所属 Bot 已归档"
            } else {
                "所属 Bot 已暂停"
            };
            let (finished, _) = storage
                .finish_routine_run(
                    &ledger.id,
                    BotRoutineRunStatus::Failed,
                    None,
                    Some(reason.to_owned()),
                    0,
                )
                .await?;
            let summary = finished.into_summary();
            service.emit_routine_changed(&bot.id, &summary);
            return Ok(summary);
        }

        // Safeguard 4: Zero-Token `precheck_cmd`. A stale approval cannot start a routine
        // after its precheck has been removed.
        let precheck_cmd = routine
            .precheck_cmd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let precheck = match precheck_cmd {
            Some(command) => {
                self.run_precheck(
                    &bot,
                    &routine,
                    &ledger.id,
                    command,
                    approved_precheck.as_deref(),
                )
                .await
            }
            None if approved_precheck.is_some() => {
                PrecheckOutcome::Skipped("例程预检已变更".to_owned())
            }
            None => PrecheckOutcome::Passed,
        };
        match precheck {
            PrecheckOutcome::Passed => {}
            outcome @ (PrecheckOutcome::Skipped(_) | PrecheckOutcome::AwaitingApproval) => {
                let reason = match outcome {
                    PrecheckOutcome::Skipped(reason) => reason,
                    _ => "例程预检等待人工确认".to_owned(),
                };
                let (finished, _) = storage
                    .finish_routine_run(
                        &ledger.id,
                        BotRoutineRunStatus::SkippedPrecheck,
                        None,
                        Some(truncate_summary(&reason)),
                        DEFAULT_FATIGUE_FAILURE_THRESHOLD,
                    )
                    .await?;
                let summary = finished.into_summary();
                service.emit_routine_changed(&bot.id, &summary);
                return Ok(summary);
            }
            PrecheckOutcome::Failed(reason) => {
                return finalize_failed_routine_run(
                    service,
                    &bot,
                    &routine,
                    &ledger.id,
                    None,
                    reason,
                    bot.home_thread_id.clone(),
                )
                .await;
            }
            PrecheckOutcome::ShutdownCancelled => {
                let settled = storage
                    .settle_interrupted_routine_run(
                        &ledger.id,
                        None,
                        Some("主机关闭，预检已取消".to_owned()),
                    )
                    .await?
                    .unwrap_or(ledger);
                let summary = settled.into_summary();
                service.emit_routine_changed(&bot.id, &summary);
                return Ok(summary);
            }
        }

        // Safeguard 5: AgentUsageManager Quota Hold + Backup Model Fallback.
        if let Some(hold_str) = routine.quota_hold_until.as_deref()
            && let Ok(hold_dt) = DateTime::parse_from_rfc3339(hold_str)
            && hold_dt.with_timezone(&Utc) > now
        {
            let reason = format!("已跳过：例程正处于配额冷却挂起期，预计恢复时间 {hold_str}");
            let (finished, _) = storage
                .finish_routine_run(
                    &ledger.id,
                    BotRoutineRunStatus::SkippedQuota,
                    None,
                    Some(truncate_summary(&reason)),
                    DEFAULT_FATIGUE_FAILURE_THRESHOLD,
                )
                .await?;
            let summary = finished.into_summary();
            service.emit_routine_changed(&bot.id, &summary);
            return Ok(summary);
        }

        let selected_candidate = match self.select_model_candidate(&bot, &routine, now) {
            Ok(candidate) => candidate,
            Err(hold_until_iso) => {
                if let Err(err) = storage
                    .set_routine_quota_hold(&routine.id, Some(&hold_until_iso))
                    .await
                {
                    warn!(
                        routine_id = %routine.id.0,
                        hold_until = %hold_until_iso,
                        error = %err,
                        "failed to persist quota_hold_until on routine"
                    );
                }
                let reason = format!("已跳过：所有候选模型配额均已耗尽，已挂起至 {hold_until_iso}");
                let (finished, _) = storage
                    .finish_routine_run(
                        &ledger.id,
                        BotRoutineRunStatus::SkippedQuota,
                        None,
                        Some(truncate_summary(&reason)),
                        DEFAULT_FATIGUE_FAILURE_THRESHOLD,
                    )
                    .await?;
                let summary = finished.into_summary();
                service.emit_routine_changed(&bot.id, &summary);
                service.emit_bot_changed(&bot.id).await;
                return Ok(summary);
            }
        };

        // P1-2: Enforce per-Bot `max_concurrent_tasks` atomically via `AdmissionSlotGuard` when
        // no pre-claim guard was passed (e.g. manual `trigger_routine_now` or precheck approval).
        if routine.session_mode != BotRoutineSessionMode::BotHome && admission_guard.is_none() {
            let max_tasks = bot.max_concurrent_tasks.max(1);
            match service
                .try_reserve_side_task_admission(&bot.id, max_tasks, true)
                .await?
            {
                Some(guard) => admission_guard = Some(guard),
                None => {
                    let running = storage
                        .count_running_bot_tasks(&bot.id)
                        .await?
                        .saturating_add(service.in_flight_admission_count(&bot.id));
                    let reason =
                        format!("已跳过：Bot 已达到并发任务上限 ({running}/{max_tasks})，稍后重试");
                    let (finished, _) = storage
                        .finish_routine_run(
                            &ledger.id,
                            BotRoutineRunStatus::SkippedQuota,
                            None,
                            Some(truncate_summary(&reason)),
                            DEFAULT_FATIGUE_FAILURE_THRESHOLD,
                        )
                        .await?;
                    let summary = finished.into_summary();
                    service.emit_routine_changed(&bot.id, &summary);
                    return Ok(summary);
                }
            }
        }

        // Round 4 P1-8: For `ReuseSideThread`, hold `reuse_thread_lock` across thread creation,
        // `start_bot_run`, and failure rollback so a concurrent manual/scheduled trigger can never
        // adopt a freshly created thread while our start is still pending or rolling back.
        let _reuse_guard = if routine.session_mode == BotRoutineSessionMode::ReuseSideThread {
            let lock = self.reuse_thread_lock(&routine.id);
            Some(lock.lock_owned().await)
        } else {
            None
        };

        // Safeguard 6 (Part A): Resolve or create target thread per `routine.session_mode`.
        let resolved_thread = match self
            .resolve_or_create_routine_thread(
                &bot,
                &routine,
                &selected_candidate,
                &mut admission_guard,
            )
            .await
        {
            Ok(resolved) => resolved,
            Err(reason) => {
                drop(_reuse_guard);
                return finalize_failed_routine_run(
                    service,
                    &bot,
                    &routine,
                    &ledger.id,
                    None,
                    reason,
                    bot.home_thread_id.clone(),
                )
                .await;
            }
        };

        let mut run_req = BotRunRequest::new(
            bot.id.clone(),
            resolved_thread.thread_id.clone(),
            routine.prompt.clone(),
        );
        run_req.skill_refs = routine.skill_refs.clone();
        run_req.initiator_kind = InitiatorKind::Routine;
        run_req.initiator_ref = Some(format!("routine:{}", routine.id.0));
        run_req.agent_id = Some(selected_candidate.agent_id);
        run_req.instance_id = selected_candidate.instance_id;
        run_req.model_id = selected_candidate.model_id;
        run_req.effort = selected_candidate.effort;
        run_req.exact_model_selection = true;
        run_req.enable_checkpoints = resolved_thread.enable_checkpoints;
        run_req.pre_reserved_admission = admission_guard.take();

        let started = match service.start_bot_run(run_req).await {
            Ok(started) => {
                drop(_reuse_guard);
                started
            }
            Err(err) => {
                self.cleanup_failed_routine_thread_locked(&routine, resolved_thread)
                    .await;
                drop(_reuse_guard);
                if let BotError::EstopEngaged(detail) = err {
                    let reason = match detail.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        Some(msg) => format!("已跳过：全局急停已激活（{msg}）"),
                        None => "已跳过：全局急停已激活".to_owned(),
                    };
                    let (finished, _) = storage
                        .finish_routine_run(
                            &ledger.id,
                            BotRoutineRunStatus::SkippedEstop,
                            None,
                            Some(truncate_summary(&reason)),
                            DEFAULT_FATIGUE_FAILURE_THRESHOLD,
                        )
                        .await?;
                    let summary = finished.into_summary();
                    service.emit_routine_changed(&bot.id, &summary);
                    return Ok(summary);
                }
                return finalize_failed_routine_run(
                    service,
                    &bot,
                    &routine,
                    &ledger.id,
                    None,
                    format!("例程启动运行失败：{err}"),
                    bot.home_thread_id.clone(),
                )
                .await;
            }
        };

        let running_ledger = match storage
            .attach_routine_run_id(&ledger.id, &started.run_id)
            .await
        {
            Ok(updated) => updated,
            Err(err) => {
                warn!(
                    routine_run_id = %ledger.id.0,
                    run_id = %started.run_id.0,
                    error = %err,
                    "failed to attach run_id to routine execution ledger"
                );
                ledger
            }
        };

        let running_summary = running_ledger.into_summary();
        service.emit_routine_changed(&bot.id, &running_summary);

        // Safeguard 6 (Part B): Monitor run completion (inline inside worker task for ticks, or
        // in a tracked background monitor for `trigger_routine_now`).
        match mode {
            DispatchExecutionMode::AwaitInline => {
                let _permit = permit;
                monitor_routine_run(
                    Arc::clone(&self.inner),
                    bot,
                    routine,
                    running_summary.id.clone(),
                    started.thread_id,
                    started.run_id,
                )
                .await;
            }
            DispatchExecutionMode::SpawnMonitor => {
                let inner_for_task = Arc::clone(&self.inner);
                let bot_clone = bot.clone();
                let routine_clone = routine.clone();
                let ledger_id_clone = running_summary.id.clone();
                let thread_id_clone = started.thread_id.clone();
                let run_id_clone = started.run_id.clone();
                let spawned = self.spawn_tracked_dispatch(move |guard| {
                    Box::pin(async move {
                        let _permit = permit;
                        let _guard = guard;
                        monitor_routine_run(
                            inner_for_task,
                            bot_clone,
                            routine_clone,
                            ledger_id_clone,
                            thread_id_clone,
                            run_id_clone,
                        )
                        .await;
                    })
                });
                if !spawned {
                    // Scheduler entered shutdown right after start_bot_run; settle ledger cleanly.
                    let settled = storage
                        .settle_interrupted_routine_run(
                            &running_summary.id,
                            Some(started.run_id),
                            Some("因主机关闭而中断".to_owned()),
                        )
                        .await?;
                    if let Some(record) = settled {
                        let summary = record.into_summary();
                        service.emit_routine_changed(&bot.id, &summary);
                        return Ok(summary);
                    }
                }
            }
        }

        Ok(running_summary)
    }

    async fn run_precheck(
        &self,
        bot: &BotRecord,
        routine: &BotRoutineRecord,
        ledger_id: &BotRoutineRunId,
        precheck_cmd: &str,
        approved: Option<&str>,
    ) -> PrecheckOutcome {
        if precheck_cmd.contains('\0') {
            return PrecheckOutcome::Failed("预检命令包含非法 NUL 字符".to_owned());
        }

        let service = &self.inner.service;
        let cwd = match self
            .resolve_precheck_cwd(bot, routine.target_project_id.as_ref())
            .await
        {
            Ok(path) => path,
            Err(reason) => {
                return PrecheckOutcome::Failed(format!("无法解析预检工作目录：{reason}"));
            }
        };

        let mut snapshot = match service.build_policy_snapshot(bot).await {
            Ok(snapshot) => snapshot,
            Err(err) => {
                return PrecheckOutcome::Failed(format!("无法构建 Bot 策略快照：{err}"));
            }
        };
        snapshot.unattended_override = routine.unattended_override;
        let action = PolicyAction::ShellCommand {
            command: precheck_cmd.to_owned(),
            cwd: cwd.clone(),
        };
        let eval = snapshot.evaluate(InitiatorKind::Routine, &action);
        let fingerprint = precheck_fingerprint(routine, &cwd);
        if let Some(approved) = approved {
            let current = service.storage().get_bot_routine(&routine.id).await;
            if fingerprint != approved
                || !matches!(current, Ok(Some(current)) if precheck_fingerprint(&current, &cwd) == approved)
            {
                return PrecheckOutcome::Skipped("例程预检已变更或停用，原审批失效".to_owned());
            }
        }
        let approved_park = approved.is_some() && eval.outcome == PolicyOutcome::ParkNeedsYou;
        if eval.outcome != PolicyOutcome::Allow && !approved_park {
            let audit = snapshot.to_audit_event(
                None,
                InitiatorKind::Routine,
                Some(format!("routine:{}", routine.id.0)),
                &action,
                &eval,
            );
            if let Err(err) = service.storage().append_bot_audit_event(audit).await {
                warn!(
                    bot_id = %bot.id.0,
                    routine_id = %routine.id.0,
                    error = %err,
                    "failed to persist precheck policy-denial audit event"
                );
            }
            let message = match eval.outcome {
                PolicyOutcome::ParkNeedsYou => {
                    let request = PolicyApprovalRequest {
                        kind: "precheck",
                        subject_id: routine.id.0.clone(),
                        key: format!("precheck:{}", ledger_id.0),
                        fingerprint,
                        title: format!("确认例程预检 · {}", routine.name),
                        action: format!("允许执行一次例程预检？\n{precheck_cmd}"),
                        handoff_cap: None,
                    };
                    return match service
                        .park_policy_action(bot, bot.home_thread_id.clone(), request)
                        .await
                    {
                        Ok(_) => PrecheckOutcome::AwaitingApproval,
                        Err(err) => PrecheckOutcome::Failed(err.to_string()),
                    };
                }
                PolicyOutcome::AskInteractive => {
                    format!("预检被 Bot 安全策略拦截（需要交互审批）：{}", eval.reason)
                }
                PolicyOutcome::Deny => format!("预检被 Bot 安全策略拒绝：{}", eval.reason),
                PolicyOutcome::Allow => unreachable!("Allow checked above"),
            };
            return PrecheckOutcome::Failed(message);
        }

        let mut shutdown_rx = self.inner.shutdown_tx.subscribe();
        if *shutdown_rx.borrow() {
            return PrecheckOutcome::ShutdownCancelled;
        }
        if service.estop().status().engaged {
            return PrecheckOutcome::Skipped("全局急停已启用".to_owned());
        }

        let mut cmd = build_shell_command(precheck_cmd);
        configure_isolated_command(&mut cmd);
        // Strip Host process secrets by using an explicit minimal environment allowlist instead
        // of inheriting `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `AWS_*`, `GITHUB_TOKEN`, etc.
        cmd.env_clear();
        for (k, v) in std::env::vars_os() {
            let key_str = k.to_string_lossy();
            let key_upper = key_str.to_ascii_uppercase();
            let allowed = matches!(
                key_upper.as_str(),
                "PATH"
                    | "HOME"
                    | "USERPROFILE"
                    | "LANG"
                    | "TMPDIR"
                    | "TMP"
                    | "TEMP"
                    | "TERM"
                    | "TZ"
                    | "USER"
                    | "LOGNAME"
                    | "SHELL"
                    | "SYSTEMROOT"
                    | "SYSTEMDRIVE"
                    | "WINDIR"
                    | "COMSPEC"
                    | "PATHEXT"
            ) || key_upper.starts_with("LC_");
            if allowed && key_upper != ENV_CREDENTIAL_KEY {
                cmd.env(k, v);
            }
        }
        cmd.current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                return PrecheckOutcome::Failed(format!("启动预检命令失败：{err}"));
            }
        };

        let child_pid = child.id();
        let mut stderr_task = child.stderr.take().map(|stderr| {
            tokio::spawn(async move {
                drain_stream_bounded(stderr, MAX_PRECHECK_STDERR_CAPTURE_BYTES).await
            })
        });

        let timeout_dur = self.inner.config.precheck_timeout;

        let wait_outcome = tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    terminate_precheck_child(&mut child, child_pid, stderr_task.as_ref()).await;
                    return PrecheckOutcome::ShutdownCancelled;
                }
                tokio::time::timeout(timeout_dur, child.wait()).await
            }
            res = tokio::time::timeout(timeout_dur, child.wait()) => res,
        };

        let status = match wait_outcome {
            Ok(Ok(status)) => {
                // Reap any backgrounded grandchild processes spawned in the isolated process group.
                if let Some(pid) = child_pid {
                    kill_process_group(pid);
                }
                status
            }
            Ok(Err(err)) => {
                terminate_precheck_child(&mut child, child_pid, stderr_task.as_ref()).await;
                return PrecheckOutcome::Failed(format!("等待预检进程结束失败：{err}"));
            }
            Err(_) => {
                terminate_precheck_child(&mut child, child_pid, stderr_task.as_ref()).await;
                return PrecheckOutcome::Failed(format!(
                    "预检命令执行超时（超过 {} 秒）",
                    timeout_dur.as_secs()
                ));
            }
        };

        let stderr_snippet = if let Some(ref mut task) = stderr_task {
            match tokio::time::timeout(Duration::from_millis(200), task).await {
                Ok(Ok(bytes)) => String::from_utf8_lossy(&bytes).trim().to_owned(),
                Ok(Err(_)) => String::new(),
                Err(_) => {
                    if let Some(handle) = stderr_task.as_ref() {
                        handle.abort();
                    }
                    String::new()
                }
            }
        } else {
            String::new()
        };

        if status.success() {
            PrecheckOutcome::Passed
        } else {
            let code_label = match status.code() {
                Some(code) => format!("退出码 {code}"),
                None => "被信号终止".to_owned(),
            };
            let detail = if stderr_snippet.is_empty() {
                format!("预检未通过，已跳过（{code_label}）")
            } else {
                format!("预检未通过，已跳过（{code_label}）：{stderr_snippet}")
            };
            PrecheckOutcome::Skipped(detail)
        }
    }

    /// Strictly resolves `precheck_cmd` working directory:
    /// - When `target_project_id` is `Some(pid)`, reuses full project validation (exists, NOT
    ///   hidden `is_bot_home`, NOT archived, linked for `Workspace` bots, non-empty `root_path`)
    ///   and NEVER silently falls back to `BotHome`.
    /// - Only when `target_project_id` is `None` does it use the verified `BotHome` root.
    async fn resolve_precheck_cwd(
        &self,
        bot: &BotRecord,
        target_project_id: Option<&ProjectId>,
    ) -> Result<PathBuf, String> {
        if let Some(pid) = target_project_id {
            let (_pid, maybe_project) = self.resolve_routine_target_project(bot, Some(pid)).await?;
            let project = maybe_project
                .ok_or_else(|| format!("routine target project `{}` not found", pid.0))?;
            let root = project
                .root_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!(
                        "routine target project `{}` has no root_path configured",
                        pid.0
                    )
                })?;
            return Ok(PathBuf::from(root));
        }

        let profile_dir = self.inner.service.profile_dir().to_path_buf();
        let bot_id = bot.id.clone();
        let slug = bot.slug.clone();
        tokio::task::spawn_blocking(move || {
            let home = BotHome::open_verified(&profile_dir, &bot_id, &slug)?;
            Ok::<PathBuf, BotError>(home.root().to_path_buf())
        })
        .await
        .map_err(|err| format!("bot home verification join error: {err}"))?
        .map_err(|err| err.to_string())
    }

    fn select_model_candidate(
        &self,
        bot: &BotRecord,
        routine: &BotRoutineRecord,
        now: DateTime<Utc>,
    ) -> Result<ModelCandidate, String> {
        let routine_agent = routine
            .agent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let routine_instance = routine
            .instance_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let routine_model = routine
            .model_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let routine_effort = routine
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
            .map(str::to_owned);

        let overrides_agent_or_instance = routine_agent.is_some() || routine_instance.is_some();
        let overrides_target = overrides_agent_or_instance || routine_model.is_some();
        let has_routine_override = overrides_target || routine_effort.is_some();

        let mut candidates = Vec::with_capacity(2 + bot.backup_models.len());
        if has_routine_override {
            candidates.push(ModelCandidate {
                agent_id: routine_agent.unwrap_or_else(|| bot.default_agent_id.clone()),
                instance_id: if overrides_agent_or_instance {
                    routine_instance
                } else {
                    bot.default_instance_id.clone()
                },
                model_id: if overrides_target {
                    routine_model
                } else {
                    bot.default_model_id.clone()
                },
                effort: routine_effort.or_else(|| {
                    (!overrides_target)
                        .then(|| bot.default_effort.clone())
                        .flatten()
                }),
            });
        }
        let bot_default = ModelCandidate {
            agent_id: bot.default_agent_id.clone(),
            instance_id: bot.default_instance_id.clone(),
            model_id: bot.default_model_id.clone(),
            effort: bot.default_effort.clone(),
        };
        if !candidates.contains(&bot_default) {
            candidates.push(bot_default);
        }
        for backup in &bot.backup_models {
            let trimmed_agent = backup.agent_id.trim();
            if trimmed_agent.is_empty() {
                continue;
            }
            let next = ModelCandidate {
                agent_id: trimmed_agent.to_owned(),
                instance_id: backup.instance_id.clone(),
                model_id: backup.model_id.clone(),
                effort: backup.effort.clone(),
            };
            if !candidates.contains(&next) {
                candidates.push(next);
            }
        }

        let Some(usage_mgr) = self.inner.service.scheduler().agent_usage() else {
            return Ok(candidates.remove(0));
        };

        let now_ms = now.timestamp_millis();
        // Multi-window quota hold math: each exhausted candidate unlocks only when ALL of its
        // exhausted windows have reset (`max(resets_at_ms)` per candidate), and the routine can
        // resume as soon as the EARLIEST candidate unlocks (`min` across candidates).
        let mut earliest_candidate_unlock_ms: Option<i64> = None;

        for candidate in candidates {
            let lookup_key = candidate
                .instance_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(candidate.agent_id.as_str());

            let Some(limits) = usage_mgr.get_cached_limits(lookup_key, None) else {
                return Ok(candidate);
            };

            let exhausted_windows: Vec<&AgentUsageWindow> = limits
                .windows
                .iter()
                .filter(|w| w.used_percent >= 100.0 && w.resets_at_ms.is_none_or(|ms| ms > now_ms))
                .collect();

            if exhausted_windows.is_empty() {
                return Ok(candidate);
            }

            let mut candidate_unlock_ms: Option<i64> = None;
            let mut all_windows_known = true;
            for w in exhausted_windows {
                match w.resets_at_ms {
                    Some(reset_ms) if reset_ms > now_ms => {
                        candidate_unlock_ms =
                            Some(candidate_unlock_ms.map_or(reset_ms, |cur| cur.max(reset_ms)));
                    }
                    _ => {
                        all_windows_known = false;
                        break;
                    }
                }
            }

            if all_windows_known && let Some(unlock_ms) = candidate_unlock_ms {
                earliest_candidate_unlock_ms =
                    Some(earliest_candidate_unlock_ms.map_or(unlock_ms, |cur| cur.min(unlock_ms)));
            }
        }

        let hold_until_dt = earliest_candidate_unlock_ms
            .and_then(DateTime::from_timestamp_millis)
            .and_then(|dt| {
                ChronoDuration::from_std(self.inner.config.quota_hold_buffer)
                    .ok()
                    .and_then(|buf| dt.checked_add_signed(buf))
            })
            .unwrap_or_else(|| {
                let fallback =
                    ChronoDuration::from_std(self.inner.config.default_quota_hold_fallback)
                        .unwrap_or_else(|_| ChronoDuration::seconds(300));
                now + fallback
            });

        Err(hold_until_dt.to_rfc3339_opts(SecondsFormat::Millis, true))
    }

    async fn resolve_or_create_routine_thread(
        &self,
        bot: &BotRecord,
        routine: &BotRoutineRecord,
        candidate: &ModelCandidate,
        admission_guard: &mut Option<super::service::AdmissionSlotGuard>,
    ) -> Result<ResolvedRoutineThread, String> {
        let service = &self.inner.service;
        let storage = service.storage();

        match routine.session_mode {
            BotRoutineSessionMode::BotHome => {
                let home_tid = bot
                    .home_thread_id
                    .clone()
                    .ok_or_else(|| format!("bot `{}` has no home thread", bot.id.0))?;
                Ok(ResolvedRoutineThread {
                    thread_id: home_tid,
                    enable_checkpoints: Some(false),
                    created_new_thread: false,
                    previous_reuse_thread: None,
                    worktree_rollback: None,
                })
            }
            BotRoutineSessionMode::ReuseSideThread => {
                // Caller (`execute_claimed_routine`) already holds `reuse_thread_lock(&routine.id)`
                // across creation, `start_bot_run`, and failure rollback.
                let latest_routine_thread_id = storage
                    .get_bot_routine(&routine.id)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|r| r.routine_thread_id)
                    .or_else(|| routine.routine_thread_id.clone());

                // Always validate the routine's current target project BEFORE considering reuse!
                let (resolved_project_id, maybe_project) = self
                    .resolve_routine_target_project(bot, routine.target_project_id.as_ref())
                    .await?;

                if let Some(ref existing_tid) = latest_routine_thread_id
                    && let Ok(Some(task)) = storage.get_bot_task(existing_tid).await
                    && task.bot_id == bot.id
                    && task.state != BotTaskState::Archived
                    && task.archived_at.is_none()
                    && task.project_id == resolved_project_id
                    && let Ok(Some(thread)) = storage.get_thread(existing_tid.clone()).await
                    && !thread.is_archived()
                    && thread.project_id == resolved_project_id
                {
                    if task.silent_unread
                        && let Err(err) = service
                            .set_side_thread_silent_unread(existing_tid, false, false)
                            .await
                    {
                        warn!(
                            thread_id = %existing_tid.0,
                            error = %err,
                            "failed to clear stale silent_unread on reused routine side thread"
                        );
                    }
                    let enable_checkpoints = if task.worktree_id.is_some() {
                        Some(true)
                    } else if task.is_bot_home_project {
                        Some(false)
                    } else {
                        None
                    };
                    return Ok(ResolvedRoutineThread {
                        thread_id: existing_tid.clone(),
                        enable_checkpoints,
                        created_new_thread: false,
                        previous_reuse_thread: None,
                        worktree_rollback: None,
                    });
                }

                let enable_checkpoints = if maybe_project.is_none() {
                    Some(false)
                } else {
                    None
                };

                let task = {
                    let lock = service.side_task_lock(&bot.id);
                    let _slot_swap = lock.lock().await;
                    let created = storage
                        .create_bot_side_thread(NewBotSideThread {
                            id: None,
                            bot_id: bot.id.clone(),
                            project_id: resolved_project_id,
                            parent_thread_id: bot.home_thread_id.clone(),
                            worktree_id: None,
                            title: routine.name.clone(),
                            default_agent_id: candidate.agent_id.clone(),
                            default_instance_id: candidate.instance_id.clone(),
                            permission_mode: permission_level_to_thread_mode(bot.permission_level),
                            thread_kind: BotThreadKind::BotRoutine,
                            task_state: BotTaskState::Running,
                            hold_reason: None,
                            routine_id: Some(routine.id.clone()),
                            silent_unread: false,
                            created_at: None,
                        })
                        .await
                        .map_err(|err| format!("创建可复用例程会话失败: {err}"))?;
                    if let Some(guard) = admission_guard.take() {
                        guard.release();
                    }
                    created
                };

                let previous_link = latest_routine_thread_id;
                if let Err(err) = storage
                    .set_bot_routine_thread(&routine.id, Some(task.thread_id.clone()))
                    .await
                {
                    let _del = storage.delete_thread(task.thread_id.clone()).await;
                    service.remove_thread_state_lock(&task.thread_id);
                    return Err(format!(
                        "failed to bind reusable routine thread on routine: {err}"
                    ));
                }

                Ok(ResolvedRoutineThread {
                    thread_id: task.thread_id,
                    enable_checkpoints,
                    created_new_thread: true,
                    previous_reuse_thread: Some(previous_link),
                    worktree_rollback: None,
                })
            }
            BotRoutineSessionMode::Isolated => {
                let (project_id, maybe_project) = self
                    .resolve_routine_target_project(bot, routine.target_project_id.as_ref())
                    .await?;

                let (worktree_id, worktree_rollback, enable_checkpoints) = match maybe_project {
                    Some(project) => {
                        if bot.code_task_worktree_mode == BotCodeWorktreeMode::Auto {
                            self.maybe_allocate_routine_worktree(bot, &project).await?
                        } else {
                            (None, None, None)
                        }
                    }
                    None => (None, None, Some(false)),
                };

                let task = {
                    let lock = service.side_task_lock(&bot.id);
                    let _slot_swap = lock.lock().await;
                    match storage
                        .create_bot_side_thread(NewBotSideThread {
                            id: None,
                            bot_id: bot.id.clone(),
                            project_id,
                            parent_thread_id: bot.home_thread_id.clone(),
                            worktree_id: worktree_id.clone(),
                            title: routine.name.clone(),
                            default_agent_id: candidate.agent_id.clone(),
                            default_instance_id: candidate.instance_id.clone(),
                            permission_mode: permission_level_to_thread_mode(bot.permission_level),
                            thread_kind: BotThreadKind::BotRoutine,
                            task_state: BotTaskState::Running,
                            hold_reason: None,
                            routine_id: Some(routine.id.clone()),
                            silent_unread: false,
                            created_at: None,
                        })
                        .await
                    {
                        Ok(task) => {
                            if let Some(guard) = admission_guard.take() {
                                guard.release();
                            }
                            task
                        }
                        Err(err) => {
                            drop(_slot_swap);
                            if let Some(rollback) = worktree_rollback {
                                service.rollback_registered_worktree(rollback).await;
                            }
                            return Err(format!("创建独立例程会话失败: {err}"));
                        }
                    }
                };

                if let Some(ref wt_id) = worktree_id
                    && let Err(err) = storage
                        .set_worktree_origin_thread(wt_id.clone(), Some(task.thread_id.clone()))
                        .await
                {
                    warn!(
                        worktree_id = %wt_id.0,
                        thread_id = %task.thread_id.0,
                        error = %err,
                        "failed to link worktree origin thread_id for isolated routine"
                    );
                }

                Ok(ResolvedRoutineThread {
                    thread_id: task.thread_id,
                    enable_checkpoints,
                    created_new_thread: true,
                    previous_reuse_thread: None,
                    worktree_rollback,
                })
            }
        }
    }

    async fn resolve_routine_target_project(
        &self,
        bot: &BotRecord,
        target_project_id: Option<&ProjectId>,
    ) -> Result<(ProjectId, Option<ProjectSummary>), String> {
        let storage = self.inner.service.storage();
        match target_project_id {
            Some(pid) => {
                match storage.is_project_bot_home(pid).await {
                    Ok(Some(false)) => {}
                    Ok(Some(true)) => {
                        return Err(format!(
                            "routine target_project_id `{}` is an internal bot-home project",
                            pid.0
                        ));
                    }
                    Ok(None) => {
                        return Err(format!("routine target project `{}` not found", pid.0));
                    }
                    Err(err) => {
                        return Err(format!("failed to inspect routine target project: {err}"));
                    }
                }
                let project = storage
                    .get_project(pid.clone())
                    .await
                    .map_err(|err| format!("failed to load routine target project: {err}"))?
                    .ok_or_else(|| format!("routine target project `{}` not found", pid.0))?;
                if project.archived_at.is_some() {
                    return Err(format!("routine target project `{}` is archived", pid.0));
                }
                if bot.permission_level == BotPermissionLevel::Workspace
                    && !bot.linked_project_ids.contains(pid)
                {
                    return Err(format!(
                        "bot `{}` in workspace mode is not linked to routine target project `{}`",
                        bot.id.0, pid.0
                    ));
                }
                Ok((pid.clone(), Some(project)))
            }
            None => {
                let home_pid = bot
                    .home_project_id
                    .clone()
                    .ok_or_else(|| format!("bot `{}` has no home project", bot.id.0))?;
                Ok((home_pid, None))
            }
        }
    }

    async fn maybe_allocate_routine_worktree(
        &self,
        bot: &BotRecord,
        project: &ProjectSummary,
    ) -> Result<
        (
            Option<pigcode_protocol::WorktreeId>,
            Option<WorktreeRollback>,
            Option<bool>,
        ),
        String,
    > {
        let Some(root) = project
            .root_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
        else {
            return Ok((None, None, Some(false)));
        };

        let git_cli = self.inner.service.git_cli();
        match resolve_repo_layout(git_cli, &root).await {
            Ok(_layout) => {
                let (wt_id, rollback) = self
                    .inner
                    .service
                    .allocate_bot_worktree(bot, &project.id, &root, Some("rtn"))
                    .await
                    .map_err(|err| format!("failed to allocate routine git worktree: {err}"))?;
                Ok((Some(wt_id), Some(rollback), Some(true)))
            }
            Err(GitError::NotAGitRepository { .. }) => Ok((None, None, Some(false))),
            Err(git_err) => Err(format!(
                "failed to inspect git repository for routine worktree: {git_err}"
            )),
        }
    }

    fn reuse_thread_lock(&self, routine_id: &BotRoutineId) -> Arc<AsyncMutex<()>> {
        let mut guard = self
            .inner
            .reuse_thread_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|_, lock| Arc::strong_count(lock) > 1);
        Arc::clone(
            guard
                .entry(routine_id.clone())
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    async fn cleanup_failed_routine_thread_locked(
        &self,
        routine: &BotRoutineRecord,
        resolved: ResolvedRoutineThread,
    ) {
        let service = &self.inner.service;
        let storage = service.storage();

        let mut safe_to_delete_thread = resolved.created_new_thread;
        if let Some(previous_tid) = resolved.previous_reuse_thread {
            let still_linked = storage
                .get_bot_routine(&routine.id)
                .await
                .ok()
                .flatten()
                .is_some_and(|r| r.routine_thread_id.as_ref() == Some(&resolved.thread_id));
            let busy_now = service.scheduler().is_thread_busy(&resolved.thread_id);
            let has_persisted_events = storage
                .query_events(crate::storage::ThreadEventsQuery {
                    thread_id: resolved.thread_id.clone(),
                    before_seq: None,
                    after_seq: None,
                    limit: Some(1),
                })
                .await
                .map(|page| !page.events.is_empty())
                .unwrap_or(true);
            if !still_linked || busy_now || has_persisted_events {
                safe_to_delete_thread = false;
            } else if let Err(err) = storage
                .set_bot_routine_thread(&routine.id, previous_tid)
                .await
            {
                safe_to_delete_thread = false;
                warn!(
                    routine_id = %routine.id.0,
                    error = %err,
                    "failed to restore routine_thread_id while rolling back failed routine start"
                );
            }
        } else if safe_to_delete_thread {
            let has_persisted_events = storage
                .query_events(crate::storage::ThreadEventsQuery {
                    thread_id: resolved.thread_id.clone(),
                    before_seq: None,
                    after_seq: None,
                    limit: Some(1),
                })
                .await
                .map(|page| !page.events.is_empty())
                .unwrap_or(true);
            if has_persisted_events || service.scheduler().is_thread_busy(&resolved.thread_id) {
                safe_to_delete_thread = false;
            }
        }

        if let Some(ref rollback) = resolved.worktree_rollback
            && let Err(err) = storage
                .set_worktree_origin_thread(rollback.worktree_id.clone(), None)
                .await
        {
            warn!(
                worktree_id = %rollback.worktree_id.0,
                error = %err,
                "failed to clear worktree origin_thread_id while rolling back failed routine"
            );
        }

        if safe_to_delete_thread {
            match storage.delete_thread(resolved.thread_id.clone()).await {
                Ok(_) => {
                    service.remove_thread_state_lock(&resolved.thread_id);
                }
                Err(err) => {
                    warn!(
                        thread_id = %resolved.thread_id.0,
                        error = %err,
                        "failed to delete brand-new routine thread during rollback"
                    );
                }
            }
        }

        if let Some(rollback) = resolved.worktree_rollback {
            service.rollback_registered_worktree(rollback).await;
        }
    }
}

fn precheck_fingerprint(routine: &BotRoutineRecord, cwd: &Path) -> String {
    approval_fingerprint(serde_json::json!({
        "routineId": routine.id,
        "botId": routine.bot_id,
        "enabled": routine.enabled,
        "triggerKind": routine.trigger_kind,
        "schedule": routine.schedule_spec,
        "timezone": routine.timezone,
        "command": routine.precheck_cmd,
        "cwd": hex::encode(cwd.as_os_str().as_encoded_bytes()),
        "project": routine.target_project_id,
        "sessionMode": routine.session_mode,
        "prompt": routine.prompt,
        "skills": routine.skill_refs,
        "unattendedOverride": routine.unattended_override,
    }))
}

async fn monitor_routine_run(
    inner: Arc<RoutineSchedulerInner>,
    bot: BotRecord,
    routine: BotRoutineRecord,
    routine_run_id: BotRoutineRunId,
    thread_id: ThreadId,
    run_id: RunId,
) {
    let service = &inner.service;
    let storage = service.storage();
    let mut shutdown_rx = inner.shutdown_tx.subscribe();

    let report = {
        let wait_fut = service.scheduler().wait_for_run(&run_id);
        tokio::pin!(wait_fut);

        if *shutdown_rx.borrow() {
            match tokio::time::timeout(SHUTDOWN_MONITOR_GRACE, &mut wait_fut).await {
                Ok(report) => report,
                Err(_) => {
                    settle_shutdown_monitor(service, &bot.id, &routine_run_id, &run_id).await;
                    return;
                }
            }
        } else {
            tokio::select! {
                biased;
                report = &mut wait_fut => report,
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        match tokio::time::timeout(SHUTDOWN_MONITOR_GRACE, &mut wait_fut).await {
                            Ok(report) => report,
                            Err(_) => {
                                settle_shutdown_monitor(service, &bot.id, &routine_run_id, &run_id).await;
                                return;
                            }
                        }
                    } else {
                        wait_fut.await
                    }
                }
            }
        }
    };

    if matches!(
        storage.run_parked_for_tool_approval(&run_id).await,
        Ok(true)
    ) {
        match storage
            .finish_routine_run(
                &routine_run_id,
                BotRoutineRunStatus::Notified,
                Some(run_id),
                Some("工具操作等待人工确认".to_owned()),
                DEFAULT_FATIGUE_FAILURE_THRESHOLD,
            )
            .await
        {
            Ok((finished, _)) => service.emit_routine_changed(&bot.id, &finished.into_summary()),
            Err(err) => warn!(error = %err, "failed to record parked routine turn"),
        }
        return;
    }

    match report {
        Some(ref rep) if rep.status == RunStatus::Completed => {
            let quiet_tool = service.peek_run_quiet(&run_id);
            let final_assistant_text =
                load_final_run_assistant_text(storage, &thread_id, &run_id).await;
            let quiet_via_sentinel = final_assistant_text
                .as_deref()
                .is_some_and(is_no_update_assistant_text);
            let is_quiet = quiet_tool.is_some() || quiet_via_sentinel;

            let (terminal_status, summary_text) = if is_quiet {
                if bot.home_thread_id.as_ref() != Some(&thread_id)
                    && let Err(err) = service
                        .set_side_thread_silent_unread(&thread_id, true, true)
                        .await
                {
                    warn!(
                        thread_id = %thread_id.0,
                        error = %err,
                        "failed to set silent_unread on quiet routine thread"
                    );
                }
                let quiet_summary = quiet_tool
                    .flatten()
                    .or_else(|| quiet_via_sentinel.then(|| NO_UPDATE_SENTINEL.to_owned()))
                    .or_else(|| Some("静默完成".to_owned()));
                (BotRoutineRunStatus::QuietOk, quiet_summary)
            } else {
                let preview = final_assistant_text
                    .as_deref()
                    .map(collapse_single_line)
                    .filter(|s| !s.is_empty())
                    .map(|s| truncate_summary(&s));
                (BotRoutineRunStatus::Notified, preview)
            };

            if let Err(err) = storage.set_routine_quota_hold(&routine.id, None).await {
                warn!(
                    routine_id = %routine.id.0,
                    error = %err,
                    "failed to clear quota_hold_until after successful routine run"
                );
            }

            match storage
                .finish_routine_run(
                    &routine_run_id,
                    terminal_status,
                    Some(run_id.clone()),
                    summary_text.map(|s| truncate_summary(&s)),
                    DEFAULT_FATIGUE_FAILURE_THRESHOLD,
                )
                .await
            {
                Ok((finished, _)) => {
                    service.emit_routine_changed(&bot.id, &finished.into_summary());
                    service.emit_bot_changed(&bot.id).await;
                }
                Err(err) => {
                    warn!(
                        routine_run_id = %routine_run_id.0,
                        error = %err,
                        "failed to finalize completed routine run ledger"
                    );
                }
            }
        }
        Some(ref rep) if rep.status == RunStatus::Interrupted => {
            // Manual/ESTOP interruption is NOT an autonomous failure and must not trip Fatigue Rule.
            match storage
                .finish_routine_run(
                    &routine_run_id,
                    BotRoutineRunStatus::SkippedEstop,
                    Some(run_id),
                    Some("例程运行已被手动中断或急停取消".to_owned()),
                    DEFAULT_FATIGUE_FAILURE_THRESHOLD,
                )
                .await
            {
                Ok((finished, _)) => {
                    service.emit_routine_changed(&bot.id, &finished.into_summary())
                }
                Err(err) => warn!(error = %err, "failed to record interrupted routine run ledger"),
            }
        }
        Some(rep) => {
            let error_summary = rep
                .error_message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| {
                    let status_zh = match rep.status {
                        RunStatus::Queued => "排队中",
                        RunStatus::Running => "运行中",
                        RunStatus::WaitingApproval => "等待审批",
                        RunStatus::WaitingInput => "等待输入",
                        RunStatus::Completed => "已完成",
                        RunStatus::Failed => "失败",
                        RunStatus::Interrupted => "已中断",
                    };
                    format!("例程运行已结束（状态：{status_zh}）")
                });
            let lower_err = error_summary.to_ascii_lowercase();
            let is_rate_limit = lower_err.contains("429")
                || lower_err.contains("rate limit")
                || lower_err.contains("rate_limit")
                || lower_err.contains("too many requests")
                || lower_err.contains("quota exceeded");
            if is_rate_limit {
                let hold_until = (Utc::now() + ChronoDuration::minutes(5))
                    .to_rfc3339_opts(SecondsFormat::Secs, true);
                if let Err(err) = storage
                    .set_routine_quota_hold(&routine.id, Some(hold_until.as_str()))
                    .await
                {
                    warn!(routine_id = %routine.id.0, error = %err, "failed to set 429 quota_hold_until");
                }
                match storage
                    .finish_routine_run(
                        &routine_run_id,
                        BotRoutineRunStatus::SkippedQuota,
                        Some(run_id),
                        Some(format!(
                            "命中速率限制 (429)，已自动挂起至 {hold_until}：{}",
                            truncate_summary(&error_summary)
                        )),
                        DEFAULT_FATIGUE_FAILURE_THRESHOLD,
                    )
                    .await
                {
                    Ok((finished, _)) => {
                        service.emit_routine_changed(&bot.id, &finished.into_summary());
                        service.emit_bot_changed(&bot.id).await;
                    }
                    Err(err) => {
                        warn!(error = %err, "failed to record 429 quota hold routine ledger")
                    }
                }
            } else if let Err(err) = finalize_failed_routine_run(
                service,
                &bot,
                &routine,
                &routine_run_id,
                Some(run_id),
                error_summary,
                Some(thread_id),
            )
            .await
            {
                warn!(
                    routine_run_id = %routine_run_id.0,
                    error = %err,
                    "failed to finalize failed routine run ledger"
                );
            }
        }
        None => {
            if let Err(err) = finalize_failed_routine_run(
                service,
                &bot,
                &routine,
                &routine_run_id,
                Some(run_id),
                "例程运行结束但未收到完成报告".to_owned(),
                Some(thread_id),
            )
            .await
            {
                warn!(
                    routine_run_id = %routine_run_id.0,
                    error = %err,
                    "failed to finalize missing-report routine run ledger"
                );
            }
        }
    }
}

async fn settle_shutdown_monitor(
    service: &BotService,
    bot_id: &BotId,
    routine_run_id: &BotRoutineRunId,
    run_id: &RunId,
) {
    debug!(
        routine_run_id = %routine_run_id.0,
        run_id = %run_id.0,
        "settling routine ledger as interrupted due to scheduler shutdown"
    );
    match service
        .storage()
        .settle_interrupted_routine_run(
            routine_run_id,
            Some(run_id.clone()),
            Some("因主机关闭而中断".to_owned()),
        )
        .await
    {
        Ok(Some(record)) => {
            service.emit_routine_changed(bot_id, &record.into_summary());
        }
        Ok(None) => {}
        Err(err) => {
            warn!(
                routine_run_id = %routine_run_id.0,
                error = %err,
                "failed to settle routine run during shutdown"
            );
        }
    }
}

/// Idempotently migrates legacy Desktop `<profile_dir>/schedules.json` tasks into persistent Bot
/// Routines on startup using deterministic routine IDs, writing an atomic
/// `<profile_dir>/schedules.json.migrated` marker without deleting the original `schedules.json`.
pub async fn migrate_legacy_desktop_schedules(
    profile_dir: &Path,
    service: &BotService,
) -> Result<LegacyScheduleMigrationReport, BotError> {
    let profile_dir_owned = profile_dir.to_path_buf();
    let marker_path = profile_dir.join(LEGACY_SCHEDULES_MIGRATED_FILE_NAME);
    let schedules_path = profile_dir.join(LEGACY_SCHEDULES_FILE_NAME);

    let read_outcome =
        tokio::task::spawn_blocking(move || read_legacy_schedules_blocking(&profile_dir_owned))
            .await
            .map_err(|err| BotError::Io {
                path: schedules_path.clone(),
                source: io::Error::other(err),
            })??;

    let raw_bytes = match read_outcome {
        LegacyReadOutcome::AlreadyMigrated => {
            return Ok(LegacyScheduleMigrationReport {
                imported: 0,
                skipped: 0,
                already_migrated: true,
                bot_id: None,
            });
        }
        LegacyReadOutcome::NotPresent => {
            return Ok(LegacyScheduleMigrationReport {
                imported: 0,
                skipped: 0,
                already_migrated: false,
                bot_id: None,
            });
        }
        LegacyReadOutcome::Bytes(bytes) => bytes,
    };

    let legacy_tasks: Vec<LegacyScheduledTask> =
        serde_json::from_slice(&raw_bytes).map_err(|err| {
            BotError::InvalidInput(format!("failed to parse legacy schedules.json: {err}"))
        })?;

    let storage = service.storage();
    let mut valid_entries: Vec<(usize, LegacyScheduledTask, Option<ProjectId>)> = Vec::new();
    let mut valid_project_ids: Vec<ProjectId> = Vec::new();
    let mut seen_projects: HashSet<ProjectId> = HashSet::new();
    let mut skipped = 0usize;

    for (index, task) in legacy_tasks.into_iter().enumerate() {
        if task.name.trim().is_empty() || task.prompt.trim().is_empty() {
            skipped += 1;
            continue;
        }
        let trimmed_pid = task.project_id.trim();
        let target_project_id = if !trimmed_pid.is_empty() {
            let pid = ProjectId(trimmed_pid.to_owned());
            let is_valid_user_project =
                matches!(storage.is_project_bot_home(&pid).await?, Some(false))
                    && storage
                        .get_project(pid.clone())
                        .await?
                        .is_some_and(|proj| proj.archived_at.is_none());
            if is_valid_user_project {
                if seen_projects.insert(pid.clone()) {
                    valid_project_ids.push(pid.clone());
                }
                Some(pid)
            } else {
                None
            }
        } else {
            None
        };
        valid_entries.push((index, task, target_project_id));
    }

    if valid_entries.is_empty() {
        write_migration_marker_async(marker_path, None, 0, skipped).await?;
        return Ok(LegacyScheduleMigrationReport {
            imported: 0,
            skipped,
            already_migrated: false,
            bot_id: None,
        });
    }

    // Reuse ONLY an existing non-archived `scheduled-assistant` Bot (never mutating an arbitrary
    // user-created Bot's `linked_project_ids`), or provision the dedicated `"定时助手"` Bot.
    let target_bot_id = if let Some(existing) = storage
        .get_bot_by_slug("scheduled-assistant")
        .await?
        .filter(|b| b.archived_at.is_none())
    {
        if !valid_project_ids.is_empty() {
            let mut merged_links = existing.linked_project_ids.clone();
            let mut changed = false;
            for pid in &valid_project_ids {
                if !merged_links.contains(pid) {
                    merged_links.push(pid.clone());
                    changed = true;
                }
            }
            if changed {
                let _updated = service
                    .update_bot(BotUpdateParams {
                        bot_id: existing.id.clone(),
                        name: None,
                        title: None,
                        description: None,
                        avatar: None,
                        default_agent_id: None,
                        default_instance_id: None,
                        default_model_id: None,
                        default_effort: None,
                        backup_models: None,
                        linked_project_ids: Some(merged_links),
                        excluded_folders: None,
                        permission_level: None,
                        external_action_policy: None,
                        unattended_policy: None,
                        code_task_worktree_mode: None,
                        max_concurrent_tasks: None,
                        memory_mode: None,
                        tool_grants: None,
                        notify_policy: None,
                        paused: None,
                    })
                    .await?;
            }
        }
        existing.id
    } else {
        let base_params = BotCreateParams {
            request_id: None,
            name: "定时助手".to_owned(),
            slug: Some("scheduled-assistant".to_owned()),
            title: "定时例程助手".to_owned(),
            description: "从旧版定时任务自动迁移的助手".to_owned(),
            avatar: BotAvatarConfig::default(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            default_model_id: None,
            default_effort: None,
            permission_level: BotPermissionLevel::Workspace,
            linked_project_ids: valid_project_ids,
        };
        let created = match service.create_bot(base_params.clone()).await {
            Ok(detail) => detail,
            Err(BotError::Conflict(_)) => {
                let mut fallback = base_params;
                fallback.slug = None;
                service.create_bot(fallback).await?
            }
            Err(err) => return Err(err),
        };
        created.summary.id
    };

    let now = Utc::now();
    let mut imported = 0usize;
    let mut enabled_count = storage
        .count_enabled_bot_routines(&target_bot_id)
        .await
        .unwrap_or(0);
    for (index, task, target_project_id) in valid_entries {
        let routine_id = deterministic_legacy_routine_id(&task, index);
        let interval_secs = u64::from(task.interval_mins)
            .saturating_mul(60)
            .clamp(MIN_OWNER_ROUTINE_INTERVAL_SECS, MAX_ROUTINE_INTERVAL_SECS);
        let spec = interval_secs.to_string();

        let effective_enabled =
            if task.enabled && enabled_count < super::cron::MAX_ENABLED_ROUTINES_PER_BOT {
                enabled_count += 1;
                true
            } else {
                false
            };

        let next_run_at = if effective_enabled {
            let from_epoch = task
                .next_run_epoch_secs
                .and_then(|secs| DateTime::from_timestamp(secs, 0))
                .filter(|dt| *dt > now);
            let next_dt = match from_epoch {
                Some(dt) => Some(dt),
                None => compute_next_run(
                    BotRoutineTriggerKind::Interval,
                    Some(spec.as_str()),
                    "UTC",
                    now,
                )?,
            };
            next_dt.map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true))
        } else {
            None
        };

        let _saved = storage
            .upsert_bot_routine(UpsertBotRoutine {
                id: Some(routine_id),
                bot_id: target_bot_id.clone(),
                name: task.name.trim().to_owned(),
                enabled: effective_enabled,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some(spec),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: task.prompt.trim().to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at,
            })
            .await?;
        imported += 1;
    }

    service.emit_bot_changed(&target_bot_id).await;
    write_migration_marker_async(marker_path, Some(target_bot_id.clone()), imported, skipped)
        .await?;

    Ok(LegacyScheduleMigrationReport {
        imported,
        skipped,
        already_migrated: false,
        bot_id: Some(target_bot_id),
    })
}

/// Returns `true` iff `text` indicates a quiet run via the `[[no-update]]` sentinel (either the
/// entire trimmed message equals `[[no-update]]` or a standalone line equals `[[no-update]]`).
#[must_use]
pub(crate) fn is_no_update_assistant_text(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed == NO_UPDATE_SENTINEL || text.lines().any(|line| line.trim() == NO_UPDATE_SENTINEL)
}

/// Returns `true` when wall-clock elapsed time exceeds monotonic elapsed time by strictly more
/// than `threshold` (indicating host sleep/wake suspension).
#[must_use]
pub(crate) fn detect_wake_jump(
    wall_elapsed: ChronoDuration,
    mono_elapsed: Duration,
    threshold: Duration,
) -> bool {
    let wall_ms = wall_elapsed.num_milliseconds();
    let mono_ms = i64::try_from(mono_elapsed.as_millis()).unwrap_or(i64::MAX);
    let threshold_ms = i64::try_from(threshold.as_millis()).unwrap_or(i64::MAX);
    wall_ms.saturating_sub(mono_ms) > threshold_ms
}

/// Host power state evaluated before dispatching background scheduled routines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostPowerState {
    Awake,
    DarkWake,
}

/// Parses `ioreg -n IOPMrootDomain -r -d 1` / `pmset -g ps` output to detect macOS Dark Wake
/// (Power Nap / lid-closed maintenance wake) so background routines defer instead of draining
/// battery while the user's Mac is asleep.
#[cfg(any(target_os = "macos", test))]
#[must_use]
pub(crate) fn parse_macos_power_state(pmset_out: &str, ioreg_out: Option<&str>) -> HostPowerState {
    if let Some(ioreg) = ioreg_out {
        // Real macOS `ioreg -n IOPMrootDomain -r -d 1` keeps historical `"Wake Type"` fields
        // after transitioning from DarkWake to FullWake; inspect authoritative `"CurrentPowerState"`
        // across all lines FIRST (`2` == DarkWake, `>= 3` / `4` == Awake).
        let mut saw_darkwake_wake_type = false;
        for line in ioreg.lines() {
            let trimmed = line.trim();
            if let Some(pos) = trimmed.find("\"CurrentPowerState\"") {
                let after = &trimmed[pos + "\"CurrentPowerState\"".len()..];
                let after = after.trim_start();
                if let Some(rhs) = after.strip_prefix('=') {
                    let digits: String = rhs
                        .trim_start()
                        .chars()
                        .take_while(char::is_ascii_digit)
                        .collect();
                    if let Ok(state_num) = digits.parse::<u32>() {
                        if state_num == 2 {
                            return HostPowerState::DarkWake;
                        }
                        if state_num >= 3 {
                            return HostPowerState::Awake;
                        }
                    }
                }
            }
            if trimmed.contains("\"Wake Type\"")
                && trimmed.to_ascii_lowercase().contains("darkwake")
            {
                saw_darkwake_wake_type = true;
            }
        }
        if saw_darkwake_wake_type {
            return HostPowerState::DarkWake;
        }
    }
    let lower = pmset_out.to_ascii_lowercase();
    if lower.contains("darkwake") || lower.contains("maintenance sleep") {
        return HostPowerState::DarkWake;
    }
    HostPowerState::Awake
}

/// Best-effort, bounded-latency check for macOS Dark Wake state (fail-open to [`HostPowerState::Awake`]
/// on non-macOS platforms or if system tools are unavailable / exceed 500ms).
async fn detect_host_power_state() -> HostPowerState {
    #[cfg(target_os = "macos")]
    {
        let probe = tokio::time::timeout(Duration::from_millis(500), async {
            let ioreg = tokio::process::Command::new("/usr/sbin/ioreg")
                .args(["-n", "IOPMrootDomain", "-r", "-d", "1"])
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output()
                .await
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
            let pmset = tokio::process::Command::new("/usr/bin/pmset")
                .args(["-g", "ps"])
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output()
                .await
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            parse_macos_power_state(&pmset, ioreg.as_deref())
        })
        .await;
        probe.unwrap_or(HostPowerState::Awake)
    }
    #[cfg(not(target_os = "macos"))]
    {
        HostPowerState::Awake
    }
}

// ---------------------------------------------------------------------------
// Internal Helpers
// ---------------------------------------------------------------------------

enum LegacyReadOutcome {
    AlreadyMigrated,
    NotPresent,
    Bytes(Vec<u8>),
}

fn read_legacy_schedules_blocking(profile_dir: &Path) -> Result<LegacyReadOutcome, BotError> {
    let marker_path = profile_dir.join(LEGACY_SCHEDULES_MIGRATED_FILE_NAME);
    match fs::symlink_metadata(&marker_path) {
        Ok(_) => return Ok(LegacyReadOutcome::AlreadyMigrated),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(BotError::Io {
                path: marker_path,
                source,
            });
        }
    }

    let schedules_path = profile_dir.join(LEGACY_SCHEDULES_FILE_NAME);
    let lstat_meta = match fs::symlink_metadata(&schedules_path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(LegacyReadOutcome::NotPresent);
        }
        Err(source) => {
            return Err(BotError::Io {
                path: schedules_path,
                source,
            });
        }
        Ok(meta) => meta,
    };

    if lstat_meta.file_type().is_symlink() || !lstat_meta.is_file() {
        return Err(BotError::Forbidden(format!(
            "legacy schedules file `{}` must be a regular non-symlink file",
            schedules_path.display()
        )));
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    if let Some(nofollow_flag) = unix_o_nofollow_flag() {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(nofollow_flag);
    }

    let file = opts.open(&schedules_path).map_err(|source| {
        #[cfg(unix)]
        if source.raw_os_error() == unix_eloop_errno() {
            return BotError::Forbidden(format!(
                "legacy schedules file `{}` must not be a symlink",
                schedules_path.display()
            ));
        }
        BotError::Io {
            path: schedules_path.clone(),
            source,
        }
    })?;

    let file_meta = file.metadata().map_err(|source| BotError::Io {
        path: schedules_path.clone(),
        source,
    })?;
    if !file_meta.is_file() {
        return Err(BotError::Forbidden(format!(
            "legacy schedules file `{}` is not a regular file after open",
            schedules_path.display()
        )));
    }
    #[cfg(unix)]
    if !same_unix_file_identity(&file_meta, &lstat_meta) {
        return Err(BotError::Forbidden(format!(
            "legacy schedules file `{}` changed identity while opening",
            schedules_path.display()
        )));
    }

    let mut buf = Vec::new();
    let cap = (MAX_LEGACY_SCHEDULES_BYTES as u64).saturating_add(1);
    file.take(cap)
        .read_to_end(&mut buf)
        .map_err(|source| BotError::Io {
            path: schedules_path,
            source,
        })?;
    if buf.len() > MAX_LEGACY_SCHEDULES_BYTES {
        return Err(BotError::InvalidInput(format!(
            "legacy schedules.json exceeds maximum {MAX_LEGACY_SCHEDULES_BYTES} bytes"
        )));
    }
    Ok(LegacyReadOutcome::Bytes(buf))
}

#[cfg(unix)]
pub(crate) const fn unix_o_nofollow_flag() -> Option<i32> {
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
pub(crate) const fn unix_eloop_errno() -> Option<i32> {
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
pub(crate) const fn unix_o_directory_flag() -> Option<i32> {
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
pub(crate) const fn unix_o_nonblock_flag() -> Option<i32> {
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

fn deterministic_legacy_routine_id(task: &LegacyScheduledTask, index: usize) -> BotRoutineId {
    let mut hasher = Sha256::new();
    let trimmed_id = task.id.trim();
    if !trimmed_id.is_empty() {
        hasher.update(b"legacy-id:");
        hasher.update(trimmed_id.as_bytes());
    } else {
        hasher.update(b"legacy-fallback:");
        hasher.update(index.to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(task.name.trim().as_bytes());
        hasher.update(b"\0");
        hasher.update(task.prompt.trim().as_bytes());
    }
    let hex_digest = hex::encode(hasher.finalize());
    BotRoutineId(format!("rtn_legacy_{}", &hex_digest[..16]))
}

fn compute_next_future_iso(
    routine: &BotRoutineRecord,
    now: DateTime<Utc>,
) -> Result<Option<String>, BotError> {
    match routine.trigger_kind {
        BotRoutineTriggerKind::Once | BotRoutineTriggerKind::Event => Ok(None),
        BotRoutineTriggerKind::Cron | BotRoutineTriggerKind::Interval => {
            let next = compute_next_run(
                routine.trigger_kind,
                routine.schedule_spec.as_deref(),
                &routine.timezone,
                now,
            )?;
            Ok(next.map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true)))
        }
    }
}

fn build_shell_command(precheck_cmd: &str) -> Command {
    #[cfg(unix)]
    {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(precheck_cmd);
        cmd
    }
    #[cfg(windows)]
    {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", precheck_cmd]);
        cmd
    }
}

async fn terminate_precheck_child(
    child: &mut tokio::process::Child,
    child_pid: Option<u32>,
    stderr_task: Option<&JoinHandle<Vec<u8>>>,
) {
    if let Some(pid) = child_pid {
        kill_process_group(pid);
    }
    let _killed = child.kill().await;
    if let Some(task) = stderr_task {
        task.abort();
    }
    let _reaped = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
}

async fn drain_stream_bounded<R: AsyncRead + Unpin>(mut reader: R, capture_cap: usize) -> Vec<u8> {
    let mut captured = Vec::with_capacity(capture_cap.min(512));
    let mut chunk = [0u8; 2048];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if captured.len() < capture_cap {
                    let take = (capture_cap - captured.len()).min(n);
                    captured.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
    captured
}

async fn load_final_run_assistant_text(
    storage: &crate::storage::StorageHandle,
    thread_id: &ThreadId,
    run_id: &RunId,
) -> Option<String> {
    let items = match storage.list_thread_items(thread_id.clone()).await {
        Ok(items) => items,
        Err(err) => {
            warn!(
                thread_id = %thread_id.0,
                run_id = %run_id.0,
                error = %err,
                "failed to query thread_items while inspecting routine run output"
            );
            return None;
        }
    };
    items
        .into_iter()
        .rfind(|item| {
            item.run_id.as_ref() == Some(run_id) && item.kind == ThreadItemKind::AssistantMessage
        })
        .map(|item| item.text)
}

async fn finalize_failed_routine_run(
    service: &BotService,
    bot: &BotRecord,
    routine: &BotRoutineRecord,
    routine_run_id: &BotRoutineRunId,
    run_id: Option<RunId>,
    error_summary: String,
    alert_thread_id: Option<ThreadId>,
) -> Result<BotRoutineRunSummary, BotError> {
    let capped_summary = truncate_summary(&error_summary);
    let (finished, updated_routine, just_auto_paused) = service
        .storage()
        .finish_routine_run_detailed(
            routine_run_id,
            BotRoutineRunStatus::Failed,
            run_id,
            Some(capped_summary.clone()),
            DEFAULT_FATIGUE_FAILURE_THRESHOLD,
        )
        .await?;

    // Fatigue Rule: emit exactly one NeedsYou alert Work Item when this failure atomically
    // transitioned `enabled: true -> false` inside SQLite.
    if just_auto_paused && let Some(ref updated) = updated_routine {
        let resolved_thread_id = match alert_thread_id {
            Some(tid) => match service.storage().get_thread(tid.clone()).await {
                Ok(Some(_)) => Some(tid),
                _ => bot.home_thread_id.clone(),
            },
            None => bot.home_thread_id.clone(),
        };

        let ask_params = BotItemAskParams {
            bot_id: bot.id.clone(),
            item_id: None,
            title: Some(format!("例程「{}」已自动暂停", routine.name)),
            description: Some(format!(
                "例程「{}」连续失败 {} 次，已自动暂停。最近错误：{}",
                routine.name, updated.consecutive_failures, capped_summary
            )),
            thread_id: resolved_thread_id,
            question: BotItemQuestion {
                prompt: format!(
                    "例程「{}」连续失败 {} 次后已自动暂停，是否恢复运行？",
                    routine.name, updated.consecutive_failures
                ),
                options: vec!["恢复例程".to_owned(), "保持暂停".to_owned()],
                recommended_index: Some(1),
                allow_free_text: true,
            },
            source: Some("routine-fatigue".to_owned()),
            expected_version: None,
        };
        match service.ask_item(ask_params).await {
            Ok(created_item) => {
                // R9-P2-2: Link the exact `routine.id` on `wait_reason` so answering this
                // Host-owned `routine-fatigue` card deterministically resumes or keeps paused
                // natively inside Host outbox dispatch without waking a helpless LLM turn.
                if let Err(err) = service
                    .update_item(
                        &created_item.id,
                        Some(&bot.id),
                        crate::storage::BotItemPatch {
                            wait_reason: Some(Some(format!("routine-fatigue:{}", routine.id.0))),
                            ..crate::storage::BotItemPatch::default()
                        },
                    )
                    .await
                {
                    warn!(
                        bot_id = %bot.id.0,
                        routine_id = %routine.id.0,
                        item_id = %created_item.id.0,
                        error = %err,
                        "failed to tag routine-fatigue wait_reason link on alert work item"
                    );
                }
            }
            Err(err) => {
                warn!(
                    bot_id = %bot.id.0,
                    routine_id = %routine.id.0,
                    error = %err,
                    "failed to create NeedsYou fatigue alert work item after routine auto-pause"
                );
            }
        }
    }

    let summary = finished.into_summary();
    service.emit_routine_changed(&bot.id, &summary);
    service.emit_bot_changed(&bot.id).await;
    Ok(summary)
}

async fn write_migration_marker_async(
    marker_path: PathBuf,
    bot_id: Option<BotId>,
    imported: usize,
    skipped: usize,
) -> Result<(), BotError> {
    let err_path = marker_path.clone();
    tokio::task::spawn_blocking(move || {
        let marker = LegacyMigrationMarker {
            migrated_at: now_utc_iso8601(),
            bot_id: bot_id.map(|id| id.0),
            imported,
            skipped,
        };
        let mut bytes = serde_json::to_vec_pretty(&marker).map_err(|err| {
            BotError::InvalidInput(format!(
                "failed to serialize legacy schedule migration marker: {err}"
            ))
        })?;
        bytes.push(b'\n');
        write_private_file_atomic(&marker_path, &bytes).map_err(|source| BotError::Io {
            path: marker_path,
            source,
        })
    })
    .await
    .map_err(|err| BotError::Io {
        path: err_path,
        source: io::Error::other(err),
    })?
}

fn collapse_single_line(raw: &str) -> String {
    raw.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn truncate_summary(text: &str) -> String {
    let collapsed = collapse_single_line(text);
    let mut chars = collapsed.chars();
    let truncated: String = chars.by_ref().take(MAX_ROUTINE_SUMMARY_CHARS).collect();
    if chars.next().is_some() {
        format!("{truncated}…")
    } else {
        truncated
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Mutex;

    use pigcode_protocol::{
        AgentModelOption, AgentUsageWindowKind, BotBackupModel, BotItemListParams, BotItemStatus,
        HostId,
    };
    use serde_json::json;
    use tempfile::{TempDir, tempdir};

    use crate::agents::adapter::{
        AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentEvent, AgentFeatures,
        AgentLaunchConfig, AgentRegistry, AgentSlashCommand, BoxFuture, CreateSessionRequest,
        RunEventSink, SendTurnRequest, TurnOutcome,
    };
    use crate::agents::mcp_bridge::McpBridge;
    use crate::agents::process_tree::ProcessTreeRegistry;
    use crate::agents::scheduler::{RunScheduler, SchedulerConfig};
    use crate::bots::register_builtin_bot_tools;
    use crate::capabilities::AgentUsageManager;
    use crate::git::{CheckpointEngine, GitCli};
    use crate::storage::{NewProject, StorageHandle};

    #[derive(Debug, Clone)]
    struct CapturedTurn {
        agent_id: String,
        model_id: Option<String>,
        thread_id: ThreadId,
    }

    type SendFn = Arc<
        dyn Fn(
                SendTurnRequest,
                Arc<dyn RunEventSink>,
            ) -> BoxFuture<'static, Result<TurnOutcome, AgentError>>
            + Send
            + Sync,
    >;

    struct MockAdapter {
        id: String,
        send_fn: SendFn,
    }

    impl MockAdapter {
        fn new(id: impl Into<String>, send_fn: SendFn) -> Self {
            Self {
                id: id.into(),
                send_fn,
            }
        }

        fn responding(
            id: impl Into<String>,
            reply_text: impl Into<String>,
            recorded: Arc<Mutex<Vec<CapturedTurn>>>,
        ) -> Self {
            let adapter_id = id.into();
            let reply = reply_text.into();
            let adapter_id_for_cb = adapter_id.clone();
            Self::new(
                adapter_id,
                Arc::new(move |req, sink| {
                    let recorded = Arc::clone(&recorded);
                    let reply = reply.clone();
                    let agent_id = adapter_id_for_cb.clone();
                    Box::pin(async move {
                        recorded
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push(CapturedTurn {
                                agent_id,
                                model_id: req.policy.model_id.clone(),
                                thread_id: req.thread_id.clone(),
                            });
                        sink.emit(AgentEvent::MessageAssistant {
                            text: reply,
                            parent_tool_use_id: None,
                        })
                        .await?;
                        Ok(TurnOutcome {
                            native_session_id: Some(format!("native_{}", Uuid::new_v4().simple())),
                            final_text: None,
                            stop_reason: Some("end_turn".to_owned()),
                            dispose_after_turn: false,
                            usage: None,
                        })
                    })
                }),
            )
        }

        fn failing(
            id: impl Into<String>,
            error_msg: impl Into<String>,
            recorded: Arc<Mutex<Vec<CapturedTurn>>>,
        ) -> Self {
            let adapter_id = id.into();
            let msg = error_msg.into();
            let adapter_id_for_cb = adapter_id.clone();
            Self::new(
                adapter_id,
                Arc::new(move |req, _sink| {
                    let recorded = Arc::clone(&recorded);
                    let msg = msg.clone();
                    let agent_id = adapter_id_for_cb.clone();
                    Box::pin(async move {
                        recorded
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push(CapturedTurn {
                                agent_id,
                                model_id: req.policy.model_id.clone(),
                                thread_id: req.thread_id.clone(),
                            });
                        Err(AgentError::Process { message: msg })
                    })
                }),
            )
        }
    }

    impl AgentAdapter for MockAdapter {
        fn id(&self) -> &str {
            &self.id
        }

        fn display_name(&self) -> &str {
            &self.id
        }

        fn features(&self) -> AgentFeatures {
            AgentFeatures {
                streaming_text: true,
                session_resume: true,
                mcp_http: true,
                ..AgentFeatures::default()
            }
        }

        fn detect<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
            Box::pin(async {
                Ok(AgentDetection {
                    available: true,
                    version: Some("1.0.0".to_owned()),
                    binary_path: None,
                    auth: None,
                    reason: None,
                })
            })
        }

        fn list_models<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn list_commands<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn create_session<'a>(
            &'a self,
            request: CreateSessionRequest,
        ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
            Box::pin(async move {
                Ok(AdapterSessionHandle {
                    session_id: format!("sess_{}", Uuid::new_v4().simple()),
                    native_session_id: request
                        .resume_native_session_id
                        .or_else(|| Some(format!("native_{}", Uuid::new_v4().simple()))),
                    live_only: false,
                })
            })
        }

        fn send<'a>(
            &'a self,
            request: SendTurnRequest,
            sink: Arc<dyn RunEventSink>,
        ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
            (self.send_fn)(request, sink)
        }

        fn interrupt<'a>(
            &'a self,
            _session_id: &'a str,
            _run_id: &'a RunId,
        ) -> BoxFuture<'a, Result<(), AgentError>> {
            Box::pin(async { Ok(()) })
        }

        fn dispose<'a>(&'a self, _session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
            Box::pin(async { Ok(()) })
        }
    }

    struct RoutineTestEnv {
        profile_dir: TempDir,
        service: BotService,
        routine_scheduler: BotRoutineScheduler,
        usage_manager: AgentUsageManager,
        mcp_bridge: McpBridge,
        recorded: Arc<Mutex<Vec<CapturedTurn>>>,
    }

    impl RoutineTestEnv {
        async fn with_adapters(
            adapters: Vec<Arc<dyn AgentAdapter>>,
            recorded: Arc<Mutex<Vec<CapturedTurn>>>,
        ) -> Self {
            let profile_dir = tempdir().expect("profile tempdir");
            let db_path = profile_dir.path().join("host.db");
            let storage = StorageHandle::open(&db_path).expect("open storage");
            let git_cli = GitCli::new();
            let checkpoints = CheckpointEngine::new(git_cli.clone());
            let registry = AgentRegistry::new();
            for adapter in adapters {
                registry.register(adapter);
            }
            let mcp_bridge = McpBridge::start().await.expect("start mcp bridge");
            let process_tree = ProcessTreeRegistry::new(profile_dir.path());
            let usage_manager = AgentUsageManager::new(None, process_tree.clone());

            let scheduler = RunScheduler::with_runtime_integrations(
                storage.clone(),
                checkpoints,
                registry,
                SchedulerConfig {
                    host_id: HostId("host-test".to_owned()),
                    ..SchedulerConfig::default()
                },
                Some(mcp_bridge.endpoint()),
                Some(process_tree),
            );
            scheduler.set_agent_usage(Some(usage_manager.clone()));

            let service = BotService::new(
                HostId("host-test".to_owned()),
                profile_dir.path().to_path_buf(),
                storage,
                scheduler,
                mcp_bridge.handle(),
                git_cli,
            );
            register_builtin_bot_tools(&mcp_bridge.handle(), service.clone());

            let routine_scheduler = BotRoutineScheduler::start(
                service.clone(),
                RoutineSchedulerConfig {
                    enable_background_loop: false,
                    ..RoutineSchedulerConfig::default()
                },
            );

            Self {
                profile_dir,
                service,
                routine_scheduler,
                usage_manager,
                mcp_bridge,
                recorded,
            }
        }

        async fn new_with_reply(reply_text: &str) -> Self {
            let recorded = Arc::new(Mutex::new(Vec::new()));
            let primary = Arc::new(MockAdapter::responding(
                "mock",
                reply_text,
                Arc::clone(&recorded),
            ));
            let backup = Arc::new(MockAdapter::responding(
                "backup",
                reply_text,
                Arc::clone(&recorded),
            ));
            Self::with_adapters(vec![primary, backup], recorded).await
        }

        async fn create_default_bot(&self, name: &str) -> BotId {
            self.service
                .create_bot(BotCreateParams {
                    request_id: None,
                    name: name.to_owned(),
                    slug: None,
                    title: "Routine Bot".to_owned(),
                    description: "Test bot".to_owned(),
                    avatar: BotAvatarConfig::default(),
                    default_agent_id: "mock".to_owned(),
                    default_instance_id: Some("mock-primary".to_owned()),
                    default_model_id: Some("mock-v1".to_owned()),
                    default_effort: None,
                    permission_level: BotPermissionLevel::Workspace,
                    linked_project_ids: Vec::new(),
                })
                .await
                .expect("create bot")
                .summary
                .id
        }

        async fn shutdown(self) {
            self.routine_scheduler.shutdown().await;
            self.service.scheduler().shutdown().await;
            self.mcp_bridge.shutdown().await;
            self.service
                .storage()
                .shutdown()
                .await
                .expect("shutdown storage");
        }
    }

    fn due_iso_seconds_ago(secs: i64) -> String {
        (Utc::now() - ChronoDuration::seconds(secs)).to_rfc3339_opts(SecondsFormat::Millis, true)
    }

    #[test]
    fn wake_jump_detection_and_no_update_sentinel_helpers() {
        assert!(!detect_wake_jump(
            ChronoDuration::seconds(15),
            Duration::from_secs(15),
            Duration::from_secs(120),
        ));
        assert!(!detect_wake_jump(
            ChronoDuration::seconds(135),
            Duration::from_secs(15),
            Duration::from_secs(120),
        ));
        assert!(detect_wake_jump(
            ChronoDuration::seconds(136),
            Duration::from_secs(15),
            Duration::from_secs(120),
        ));

        assert!(is_no_update_assistant_text("[[no-update]]"));
        assert!(is_no_update_assistant_text("  [[no-update]] \n"));
        assert!(is_no_update_assistant_text(
            "Checked everything.\n[[no-update]]\n"
        ));
        assert!(!is_no_update_assistant_text(
            "Do not print [[no-update]] when alerts fire."
        ));
        assert!(!is_no_update_assistant_text("All systems nominal."));
    }

    #[tokio::test]
    async fn unattended_precheck_waits_for_owner_and_resumes_once() {
        use pigcode_protocol::bots::{
            BotItemAnswerParams, BotItemListParams, BotRoutineUpsertParams,
        };

        let env = RoutineTestEnv::new_with_reply("All good!").await;
        let bot = env
            .service
            .create_bot(BotCreateParams {
                request_id: None,
                name: "Reviewable precheck".to_owned(),
                slug: None,
                title: String::new(),
                description: String::new(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "mock".to_owned(),
                default_instance_id: Some("mock-primary".to_owned()),
                default_model_id: Some("mock-v1".to_owned()),
                default_effort: None,
                permission_level: BotPermissionLevel::Ask,
                linked_project_ids: Vec::new(),
            })
            .await
            .expect("create Bot with Ask policy");
        let bot_id = bot.summary.id;
        let routine = env
            .service
            .upsert_owner_routine(BotRoutineUpsertParams {
                id: None,
                bot_id: bot_id.clone(),
                name: "Review then run".to_owned(),
                enabled: true,
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("3600".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: Some("exit 0".to_owned()),
                session_mode: BotRoutineSessionMode::BotHome,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Synthetic routine body".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
            })
            .await
            .expect("save routine");

        env.routine_scheduler
            .trigger_routine_now(&routine.id)
            .await
            .expect("request routine");
        assert!(env.recorded.lock().unwrap().is_empty());
        let pending = env
            .service
            .list_items(BotItemListParams {
                bot_id: Some(bot_id.clone()),
                only_needs_you: true,
                include_closed: false,
            })
            .await
            .expect("list decisions");
        assert_eq!(
            pending.items.len(),
            1,
            "the precheck must create a decision"
        );
        let item = &pending.items[0];
        let question = item.question.as_ref().expect("structured decision");
        assert!(question.prompt.contains("exit 0"));
        assert!(!question.allow_free_text);
        let answer = BotItemAnswerParams {
            item_id: item.id.clone(),
            expected_version: Some(item.version),
            selected_option_index: Some(0),
            text: None,
        };
        env.service
            .answer_item(answer.clone())
            .await
            .expect("approve");
        assert!(env.service.answer_item(answer).await.is_err());
        for _ in 0..2 {
            env.routine_scheduler.tick_once().await.expect("tick");
            env.routine_scheduler.wait_for_active_dispatches().await;
        }
        assert_eq!(
            env.recorded.lock().unwrap().len(),
            1,
            "only the approved precheck may proceed",
        );
        let ledger = env
            .service
            .list_routines(&bot_id, 10)
            .await
            .expect("routine history");
        assert!(
            ledger.recent_runs.iter().any(|entry| {
                entry.routine_id == routine.id
                    && entry.status == BotRoutineRunStatus::Notified
                    && entry.run_id.is_some()
            }),
            "approval must resume routine execution, including its ledger"
        );

        env.routine_scheduler
            .trigger_routine_now(&routine.id)
            .await
            .expect("park again");
        let pending = env
            .service
            .list_items(BotItemListParams {
                bot_id: Some(bot_id.clone()),
                only_needs_you: true,
                include_closed: false,
            })
            .await
            .expect("list second decision");
        assert_eq!(pending.items.len(), 1);
        let item_id = pending.items[0].id.clone();
        env.service
            .toggle_routine(&routine.id, false)
            .await
            .expect("pause routine on Host");
        let result = env
            .service
            .answer_item(BotItemAnswerParams {
                item_id,
                expected_version: Some(pending.items[0].version),
                selected_option_index: Some(0),
                text: None,
            })
            .await;
        assert!(
            result.is_err(),
            "a paused routine's previous approval must no longer be answerable"
        );
        env.routine_scheduler
            .tick_once()
            .await
            .expect("process the stale decision");
        env.routine_scheduler.wait_for_active_dispatches().await;
        assert_eq!(
            env.recorded.lock().unwrap().len(),
            1,
            "pausing the routine must invalidate its grant"
        );
        let pending = env
            .service
            .list_items(BotItemListParams {
                bot_id: Some(bot_id),
                only_needs_you: true,
                include_closed: false,
            })
            .await
            .expect("list prechecks after pausing");
        assert!(pending.items.is_empty());
        env.shutdown().await;
    }

    #[tokio::test]
    async fn precheck_cmd_nonzero_skips_with_zero_runs_and_exit_zero_fires() {
        let env = RoutineTestEnv::new_with_reply("All good!").await;
        let bot_id = env.create_default_bot("Watcher").await;

        let skip_routine = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_id.clone(),
                name: "Skip Precheck".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("300".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: Some("exit 1".to_owned()),
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Report findings".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some(due_iso_seconds_ago(5)),
            })
            .await
            .expect("upsert skip routine");

        assert_eq!(
            env.routine_scheduler.tick_once().await.expect("tick skip"),
            1
        );
        env.routine_scheduler.wait_for_active_dispatches().await;

        assert!(
            env.recorded
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_empty(),
            "non-zero precheck MUST start zero LLM runs"
        );
        let listed = env
            .service
            .list_routines(&bot_id, 10)
            .await
            .expect("list routines");
        assert_eq!(listed.recent_runs.len(), 1);
        assert_eq!(listed.recent_runs[0].routine_id, skip_routine.id);
        assert_eq!(
            listed.recent_runs[0].status,
            BotRoutineRunStatus::SkippedPrecheck
        );
        assert_eq!(listed.recent_runs[0].run_id, None);
        let refreshed_skip = env
            .service
            .storage()
            .get_bot_routine(&skip_routine.id)
            .await
            .expect("get routine")
            .expect("exists");
        assert_eq!(refreshed_skip.consecutive_failures, 0);

        let pass_routine = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_id.clone(),
                name: "Pass Precheck".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("300".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: Some("exit 0".to_owned()),
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Report findings".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some(due_iso_seconds_ago(5)),
            })
            .await
            .expect("upsert pass routine");

        assert_eq!(
            env.routine_scheduler.tick_once().await.expect("tick pass"),
            1
        );
        env.routine_scheduler.wait_for_active_dispatches().await;

        assert_eq!(
            env.recorded.lock().unwrap_or_else(|p| p.into_inner()).len(),
            1
        );
        let listed2 = env
            .service
            .list_routines(&bot_id, 10)
            .await
            .expect("list routines 2");
        let pass_run = listed2
            .recent_runs
            .iter()
            .find(|r| r.routine_id == pass_routine.id)
            .expect("pass routine run");
        assert_eq!(pass_run.status, BotRoutineRunStatus::Notified);
        assert!(pass_run.run_id.is_some());

        env.shutdown().await;
    }

    #[tokio::test]
    async fn precheck_rejects_archived_unlinked_and_bot_home_target_project_without_fallback() {
        let env = RoutineTestEnv::new_with_reply("should not run").await;
        let bot_id = env.create_default_bot("Strict Precheck Bot").await;
        let bot_rec = env
            .service
            .storage()
            .get_bot(&bot_id)
            .await
            .expect("get bot")
            .expect("exists");
        let bot_home_pid = bot_rec.home_project_id.clone().expect("home pid");

        let proj_dir = env.profile_dir.path().join("proj-a");
        fs::create_dir_all(&proj_dir).expect("mkdir proj-a");
        let unlinked_proj = env
            .service
            .storage()
            .create_project(NewProject {
                id: None,
                name: "Unlinked".to_owned(),
                root_path: proj_dir.to_string_lossy().into_owned(),
                created_at: None,
            })
            .await
            .expect("create unlinked project");

        let archived_dir = env.profile_dir.path().join("proj-archived");
        fs::create_dir_all(&archived_dir).expect("mkdir archived");
        let archived_proj = env
            .service
            .storage()
            .create_project(NewProject {
                id: None,
                name: "Archived".to_owned(),
                root_path: archived_dir.to_string_lossy().into_owned(),
                created_at: None,
            })
            .await
            .expect("create archived project");
        env.service
            .update_bot(BotUpdateParams {
                bot_id: bot_id.clone(),
                name: None,
                title: None,
                description: None,
                avatar: None,
                default_agent_id: None,
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                backup_models: None,
                linked_project_ids: Some(vec![archived_proj.id.clone()]),
                excluded_folders: None,
                permission_level: None,
                external_action_policy: None,
                unattended_policy: None,
                code_task_worktree_mode: None,
                max_concurrent_tasks: None,
                memory_mode: None,
                tool_grants: None,
                notify_policy: None,
                paused: None,
            })
            .await
            .expect("link archived proj before archiving");
        let _archived = env
            .service
            .storage()
            .archive_project(archived_proj.id.clone(), true)
            .await
            .expect("archive project");

        let marker = env.profile_dir.path().join("must_not_run.marker");
        let bad_targets = [
            ("Unlinked Precheck", unlinked_proj.id.clone()),
            ("Archived Precheck", archived_proj.id.clone()),
            ("BotHome Precheck", bot_home_pid),
        ];

        for (name, pid) in bad_targets {
            let rtn = env
                .service
                .storage()
                .upsert_bot_routine(UpsertBotRoutine {
                    id: None,
                    bot_id: bot_id.clone(),
                    name: name.to_owned(),
                    enabled: true,
                    created_by: "owner".to_owned(),
                    trigger_kind: BotRoutineTriggerKind::Interval,
                    schedule_spec: Some("300".to_owned()),
                    timezone: "UTC".to_owned(),
                    precheck_cmd: Some(format!("echo ran > \"{}\"", marker.display())),
                    session_mode: BotRoutineSessionMode::BotHome,
                    target_project_id: Some(pid),
                    unattended_override: None,
                    agent_id: None,
                    instance_id: None,
                    model_id: None,
                    effort: None,
                    prompt: "Never execute".to_owned(),
                    skill_refs: Vec::new(),
                    missed_run_policy: BotRoutineMissedPolicy::Skip,
                    next_run_at: Some(due_iso_seconds_ago(5)),
                })
                .await
                .expect("upsert bad target routine");

            let run = env
                .routine_scheduler
                .trigger_routine_now(&rtn.id)
                .await
                .expect("trigger_routine_now");
            assert_eq!(
                run.status,
                BotRoutineRunStatus::Failed,
                "{name} MUST fail without falling back to BotHome"
            );
        }

        assert!(
            !marker.exists(),
            "precheck_cmd MUST NOT execute in BotHome when target_project_id is invalid"
        );
        assert!(
            env.recorded
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_empty()
        );

        env.shutdown().await;
    }

    #[tokio::test]
    async fn reuse_side_thread_revalidates_project_on_retarget_and_unlink() {
        let env = RoutineTestEnv::new_with_reply("ok").await;
        let dir_a = env.profile_dir.path().join("repo-a");
        let dir_b = env.profile_dir.path().join("repo-b");
        fs::create_dir_all(&dir_a).expect("mkdir a");
        fs::create_dir_all(&dir_b).expect("mkdir b");

        let proj_a = env
            .service
            .storage()
            .create_project(NewProject {
                id: None,
                name: "RepoA".to_owned(),
                root_path: dir_a.to_string_lossy().into_owned(),
                created_at: None,
            })
            .await
            .expect("create proj a");
        let proj_b = env
            .service
            .storage()
            .create_project(NewProject {
                id: None,
                name: "RepoB".to_owned(),
                root_path: dir_b.to_string_lossy().into_owned(),
                created_at: None,
            })
            .await
            .expect("create proj b");

        let bot_id = env.create_default_bot("Reuse Guard Bot").await;
        env.service
            .update_bot(BotUpdateParams {
                bot_id: bot_id.clone(),
                name: None,
                title: None,
                description: None,
                avatar: None,
                default_agent_id: None,
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                backup_models: None,
                linked_project_ids: Some(vec![proj_a.id.clone(), proj_b.id.clone()]),
                excluded_folders: None,
                permission_level: None,
                external_action_policy: None,
                unattended_policy: None,
                code_task_worktree_mode: None,
                max_concurrent_tasks: None,
                memory_mode: None,
                tool_grants: None,
                notify_policy: None,
                paused: None,
            })
            .await
            .expect("link both projects");

        let rtn = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_id.clone(),
                name: "Reusable".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("300".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::ReuseSideThread,
                target_project_id: Some(proj_a.id.clone()),
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Check repo".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some(
                    (Utc::now() + ChronoDuration::hours(1))
                        .to_rfc3339_opts(SecondsFormat::Millis, true),
                ),
            })
            .await
            .expect("upsert reuse routine");

        // 1. First run binds reusable side thread to proj_a.
        let r1 = env
            .routine_scheduler
            .trigger_routine_now(&rtn.id)
            .await
            .expect("run 1");
        assert_eq!(r1.status, BotRoutineRunStatus::Running);
        env.routine_scheduler.wait_for_active_dispatches().await;

        let tid_a = env
            .service
            .storage()
            .get_bot_routine(&rtn.id)
            .await
            .expect("get routine")
            .expect("exists")
            .routine_thread_id
            .expect("bound thread a");

        // 2. Retarget routine to proj_b -> MUST allocate a fresh side thread for proj_b!
        let _retargeted = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: Some(rtn.id.clone()),
                bot_id: bot_id.clone(),
                name: "Reusable".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("300".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::ReuseSideThread,
                target_project_id: Some(proj_b.id.clone()),
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Check repo B".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some(
                    (Utc::now() + ChronoDuration::hours(1))
                        .to_rfc3339_opts(SecondsFormat::Millis, true),
                ),
            })
            .await
            .expect("retarget to proj_b");

        let r2 = env
            .routine_scheduler
            .trigger_routine_now(&rtn.id)
            .await
            .expect("run 2");
        assert_eq!(r2.status, BotRoutineRunStatus::Running);
        env.routine_scheduler.wait_for_active_dispatches().await;

        let tid_b = env
            .service
            .storage()
            .get_bot_routine(&rtn.id)
            .await
            .expect("get routine 2")
            .expect("exists")
            .routine_thread_id
            .expect("bound thread b");
        assert_ne!(
            tid_a, tid_b,
            "retargeting ReuseSideThread to a different project MUST create a new thread"
        );
        let task_b = env
            .service
            .storage()
            .get_bot_task(&tid_b)
            .await
            .expect("get task b")
            .expect("exists");
        assert_eq!(task_b.project_id, proj_b.id);

        // 3. Unlink proj_b from the Workspace Bot -> ReuseSideThread MUST reject and NOT reuse!
        env.service
            .update_bot(BotUpdateParams {
                bot_id: bot_id.clone(),
                name: None,
                title: None,
                description: None,
                avatar: None,
                default_agent_id: None,
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                backup_models: None,
                linked_project_ids: Some(vec![proj_a.id.clone()]),
                excluded_folders: None,
                permission_level: None,
                external_action_policy: None,
                unattended_policy: None,
                code_task_worktree_mode: None,
                max_concurrent_tasks: None,
                memory_mode: None,
                tool_grants: None,
                notify_policy: None,
                paused: None,
            })
            .await
            .expect("unlink proj_b");

        let r3 = env
            .routine_scheduler
            .trigger_routine_now(&rtn.id)
            .await
            .expect("run 3");
        assert_eq!(
            r3.status,
            BotRoutineRunStatus::Failed,
            "unlinked target_project_id MUST reject ReuseSideThread even when thread_id exists"
        );
        assert_eq!(
            env.recorded.lock().unwrap_or_else(|p| p.into_inner()).len(),
            2
        );

        env.shutdown().await;
    }

    #[tokio::test]
    async fn estop_engaged_records_skipped_estop_advances_next_run_and_keeps_zero_failures() {
        let env = RoutineTestEnv::new_with_reply("Should never run").await;
        let bot_id = env.create_default_bot("Guarded Bot").await;

        let due_before = due_iso_seconds_ago(5);
        let routine = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_id.clone(),
                name: "Estop Check".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("300".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::BotHome,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Do work".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some(due_before),
            })
            .await
            .expect("upsert routine");

        env.service
            .set_estop(true, Some("incident drill".to_owned()))
            .expect("engage estop");

        assert_eq!(
            env.routine_scheduler.tick_once().await.expect("tick estop"),
            1
        );
        env.routine_scheduler.wait_for_active_dispatches().await;

        assert!(
            env.recorded
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_empty(),
            "ESTOP MUST block all routine LLM runs"
        );
        let listed = env
            .service
            .list_routines(&bot_id, 10)
            .await
            .expect("list routines");
        assert_eq!(listed.recent_runs.len(), 1);
        assert_eq!(
            listed.recent_runs[0].status,
            BotRoutineRunStatus::SkippedEstop
        );
        assert_eq!(listed.recent_runs[0].run_id, None);

        let refreshed = env
            .service
            .storage()
            .get_bot_routine(&routine.id)
            .await
            .expect("get routine")
            .expect("exists");
        assert_eq!(refreshed.consecutive_failures, 0);
        assert!(refreshed.enabled);
        let next_dt =
            DateTime::parse_from_rfc3339(refreshed.next_run_at.as_deref().expect("next_run_at"))
                .expect("parse next_run_at")
                .with_timezone(&Utc);
        assert!(
            next_dt > Utc::now(),
            "next_run_at must advance into the future even when skipped by ESTOP"
        );

        env.shutdown().await;
    }

    #[tokio::test]
    async fn quota_fallback_uses_backup_model_and_holds_with_multi_window_max_min_math() {
        let env = RoutineTestEnv::new_with_reply("Quota handled").await;
        let bot_id = env.create_default_bot("Quota Bot").await;

        env.service
            .update_bot(BotUpdateParams {
                bot_id: bot_id.clone(),
                name: None,
                title: None,
                description: None,
                avatar: None,
                default_agent_id: None,
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                backup_models: Some(vec![BotBackupModel {
                    agent_id: "backup".to_owned(),
                    instance_id: Some("backup-1".to_owned()),
                    model_id: Some("backup-mini".to_owned()),
                    effort: None,
                }]),
                linked_project_ids: None,
                excluded_folders: None,
                permission_level: None,
                external_action_policy: None,
                unattended_policy: None,
                code_task_worktree_mode: None,
                max_concurrent_tasks: None,
                memory_mode: None,
                tool_grants: None,
                notify_policy: None,
                paused: None,
            })
            .await
            .expect("configure backup model");

        // Primary has TWO exhausted windows: 5h resets in 10m, weekly resets in 60m -> unlocks at 60m.
        let primary_5h_reset_ms = (Utc::now() + ChronoDuration::minutes(10)).timestamp_millis();
        let primary_weekly_reset_ms = (Utc::now() + ChronoDuration::minutes(60)).timestamp_millis();
        env.usage_manager.ingest_live_rate_limit(
            "mock-primary",
            AgentUsageWindow {
                id: "5h".to_owned(),
                kind: AgentUsageWindowKind::Session,
                label: "5h".to_owned(),
                used_percent: 100.0,
                resets_at_ms: Some(primary_5h_reset_ms),
                window_duration_mins: Some(300),
            },
            None,
        );
        env.usage_manager.ingest_live_rate_limit(
            "mock-primary",
            AgentUsageWindow {
                id: "weekly".to_owned(),
                kind: AgentUsageWindowKind::Weekly,
                label: "weekly".to_owned(),
                used_percent: 100.0,
                resets_at_ms: Some(primary_weekly_reset_ms),
                window_duration_mins: Some(10_080),
            },
            None,
        );

        let routine = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_id.clone(),
                name: "Quota Aware".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("300".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::BotHome,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Check quota fallback".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some(due_iso_seconds_ago(5)),
            })
            .await
            .expect("upsert quota routine");

        // 1. Primary exhausted -> falls back to `backup` adapter (`backup-mini`).
        assert_eq!(env.routine_scheduler.tick_once().await.expect("tick 1"), 1);
        env.routine_scheduler.wait_for_active_dispatches().await;

        {
            let turns = env.recorded.lock().unwrap_or_else(|p| p.into_inner());
            assert_eq!(turns.len(), 1);
            assert_eq!(turns[0].agent_id, "backup");
            assert_eq!(turns[0].model_id.as_deref(), Some("backup-mini"));
            assert!(!turns[0].thread_id.0.is_empty());
        }

        // 2. Exhaust backup with 2 windows: 5m and 25m -> backup unlocks at max(5m, 25m) = 25m;
        //    primary unlocks at max(10m, 60m) = 60m -> earliest candidate unlock is min(60m, 25m) = 25m!
        let backup_short_ms = (Utc::now() + ChronoDuration::minutes(5)).timestamp_millis();
        let backup_long_ms = (Utc::now() + ChronoDuration::minutes(25)).timestamp_millis();
        env.usage_manager.ingest_live_rate_limit(
            "backup-1",
            AgentUsageWindow {
                id: "5h".to_owned(),
                kind: AgentUsageWindowKind::Session,
                label: "5h".to_owned(),
                used_percent: 100.0,
                resets_at_ms: Some(backup_short_ms),
                window_duration_mins: Some(300),
            },
            None,
        );
        env.usage_manager.ingest_live_rate_limit(
            "backup-1",
            AgentUsageWindow {
                id: "weekly".to_owned(),
                kind: AgentUsageWindowKind::Weekly,
                label: "weekly".to_owned(),
                used_percent: 100.0,
                resets_at_ms: Some(backup_long_ms),
                window_duration_mins: Some(10_080),
            },
            None,
        );

        let _ = env
            .service
            .storage()
            .toggle_bot_routine(&routine.id, true, Some(due_iso_seconds_ago(3)))
            .await
            .expect("re-arm due");

        assert_eq!(env.routine_scheduler.tick_once().await.expect("tick 2"), 1);
        env.routine_scheduler.wait_for_active_dispatches().await;

        assert_eq!(
            env.recorded.lock().unwrap_or_else(|p| p.into_inner()).len(),
            1,
            "all candidates exhausted MUST start zero additional runs"
        );

        let refreshed = env
            .service
            .storage()
            .get_bot_routine(&routine.id)
            .await
            .expect("get routine")
            .expect("exists");
        let hold_str = refreshed
            .quota_hold_until
            .as_deref()
            .expect("quota_hold_until must be set");
        let hold_dt = DateTime::parse_from_rfc3339(hold_str)
            .expect("parse hold_until")
            .with_timezone(&Utc);
        let expected_unlock = DateTime::from_timestamp_millis(backup_long_ms).expect("ts")
            + ChronoDuration::seconds(60);
        assert!(
            (hold_dt - expected_unlock).num_seconds().abs() <= 2,
            "hold_until {hold_dt} should equal min_candidate(max_window) + 60s ({expected_unlock})"
        );

        let listed = env
            .service
            .list_routines(&bot_id, 10)
            .await
            .expect("list routines");
        assert_eq!(
            listed.recent_runs[0].status,
            BotRoutineRunStatus::SkippedQuota
        );

        // 3. Manual trigger_routine_now also honors persisted quota_hold_until even if cache cleared.
        env.usage_manager.invalidate_instance("mock-primary");
        env.usage_manager.invalidate_instance("backup-1");
        let manual_during_hold = env
            .routine_scheduler
            .trigger_routine_now(&routine.id)
            .await
            .expect("trigger_routine_now under active quota hold");
        assert_eq!(manual_during_hold.status, BotRoutineRunStatus::SkippedQuota);
        assert_eq!(
            env.recorded.lock().unwrap_or_else(|p| p.into_inner()).len(),
            1
        );

        env.shutdown().await;
    }

    #[tokio::test]
    async fn quiet_run_via_no_update_sentinel_and_mcp_tool_sets_quiet_ok_and_silent_unread() {
        // Case A: `[[no-update]]` assistant message text.
        {
            let env = RoutineTestEnv::new_with_reply("Checked repo.\n[[no-update]]").await;
            let bot_id = env.create_default_bot("Quiet Sentinel Bot").await;

            let routine = env
                .service
                .storage()
                .upsert_bot_routine(UpsertBotRoutine {
                    id: None,
                    bot_id: bot_id.clone(),
                    name: "Sentinel Quiet".to_owned(),
                    enabled: true,
                    created_by: "owner".to_owned(),
                    trigger_kind: BotRoutineTriggerKind::Interval,
                    schedule_spec: Some("300".to_owned()),
                    timezone: "UTC".to_owned(),
                    precheck_cmd: None,
                    session_mode: BotRoutineSessionMode::ReuseSideThread,
                    target_project_id: None,
                    unattended_override: None,
                    agent_id: None,
                    instance_id: None,
                    model_id: None,
                    effort: None,
                    prompt: "Poll status".to_owned(),
                    skill_refs: Vec::new(),
                    missed_run_policy: BotRoutineMissedPolicy::Skip,
                    next_run_at: Some(due_iso_seconds_ago(4)),
                })
                .await
                .expect("upsert routine");

            assert_eq!(env.routine_scheduler.tick_once().await.expect("tick"), 1);
            env.routine_scheduler.wait_for_active_dispatches().await;

            let listed = env
                .service
                .list_routines(&bot_id, 10)
                .await
                .expect("list routines");
            assert_eq!(listed.recent_runs[0].status, BotRoutineRunStatus::QuietOk);

            let updated_routine = env
                .service
                .storage()
                .get_bot_routine(&routine.id)
                .await
                .expect("get routine")
                .expect("exists");
            let routine_tid = updated_routine
                .routine_thread_id
                .expect("reuse thread bound");
            let task = env
                .service
                .storage()
                .get_bot_task(&routine_tid)
                .await
                .expect("get task")
                .expect("task exists");
            assert!(
                task.silent_unread,
                "quiet routine thread MUST have silent_unread = true"
            );

            env.shutdown().await;
        }

        // Case B: `bot_quiet_finish` MCP tool marker called during the run (also verifies
        // `service.is_run_quiet(&run_id)` stays readable for APNs suppression!).
        {
            let recorded = Arc::new(Mutex::new(Vec::new()));
            let recorded_cb = Arc::clone(&recorded);
            let tool_adapter = Arc::new(MockAdapter::new(
                "mock",
                Arc::new(move |req, sink| {
                    let recorded_cb = Arc::clone(&recorded_cb);
                    Box::pin(async move {
                        recorded_cb
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push(CapturedTurn {
                                agent_id: "mock".to_owned(),
                                model_id: req.policy.model_id.clone(),
                                thread_id: req.thread_id.clone(),
                            });

                        let endpoint = req.mcp_endpoint.clone().expect("session mcp endpoint");
                        let url = url::Url::parse(&endpoint.url).expect("parse mcp url");
                        let host = url.host_str().expect("host");
                        let port = url.port().expect("port");
                        let path = url.path();
                        let body = json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "method": "tools/call",
                            "params": {
                                "name": "bot_quiet_finish",
                                "arguments": { "summary": "no new PRs" }
                            }
                        })
                        .to_string();
                        let raw_http = format!(
                            "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nOrigin: http://{host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let mut stream = tokio::net::TcpStream::connect((host, port))
                            .await
                            .expect("connect mcp");
                        tokio::io::AsyncWriteExt::write_all(&mut stream, raw_http.as_bytes())
                            .await
                            .expect("write mcp");
                        let mut resp_buf = Vec::new();
                        let _n = tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut resp_buf)
                            .await
                            .expect("read mcp");
                        let resp_str = String::from_utf8_lossy(&resp_buf);
                        let (head, body_part) =
                            resp_str.split_once("\r\n\r\n").expect("split http");
                        let parsed: serde_json::Value =
                            serde_json::from_str(body_part).expect("parse mcp json");
                        let tool_text = parsed["result"]["content"][0]["text"]
                            .as_str()
                            .unwrap_or_default();
                        let tool_json: serde_json::Value = serde_json::from_str(tool_text)
                            .expect("parse bot_quiet_finish payload");
                        assert!(
                            head.contains("200 OK") && tool_json["quiet"] == json!(true),
                            "bot_quiet_finish MCP call must succeed: {resp_str}"
                        );

                        sink.emit(AgentEvent::MessageAssistant {
                            text: "Checked PRs; nothing to report.".to_owned(),
                            parent_tool_use_id: None,
                        })
                        .await?;
                        Ok(TurnOutcome {
                            native_session_id: Some("native_quiet_tool".to_owned()),
                            final_text: None,
                            stop_reason: Some("end_turn".to_owned()),
                            dispose_after_turn: false,
                            usage: None,
                        })
                    })
                }),
            ));

            let env = RoutineTestEnv::with_adapters(vec![tool_adapter], recorded).await;
            let bot_id = env.create_default_bot("Quiet Tool Bot").await;

            let _routine = env
                .service
                .storage()
                .upsert_bot_routine(UpsertBotRoutine {
                    id: None,
                    bot_id: bot_id.clone(),
                    name: "Tool Quiet".to_owned(),
                    enabled: true,
                    created_by: "owner".to_owned(),
                    trigger_kind: BotRoutineTriggerKind::Interval,
                    schedule_spec: Some("300".to_owned()),
                    timezone: "UTC".to_owned(),
                    precheck_cmd: None,
                    session_mode: BotRoutineSessionMode::Isolated,
                    target_project_id: None,
                    unattended_override: None,
                    agent_id: None,
                    instance_id: None,
                    model_id: None,
                    effort: None,
                    prompt: "Check PRs".to_owned(),
                    skill_refs: Vec::new(),
                    missed_run_policy: BotRoutineMissedPolicy::Skip,
                    next_run_at: Some(due_iso_seconds_ago(4)),
                })
                .await
                .expect("upsert routine");

            assert_eq!(env.routine_scheduler.tick_once().await.expect("tick"), 1);
            env.routine_scheduler.wait_for_active_dispatches().await;

            let listed = env
                .service
                .list_routines(&bot_id, 10)
                .await
                .expect("list routines");
            assert_eq!(listed.recent_runs[0].status, BotRoutineRunStatus::QuietOk);
            assert_eq!(listed.recent_runs[0].summary.as_deref(), Some("no new PRs"));
            let run_id = listed.recent_runs[0].run_id.as_ref().expect("run_id");
            assert!(
                env.service.is_run_quiet(run_id),
                "is_run_quiet MUST remain true for concurrent push listeners"
            );

            let tasks = env
                .service
                .storage()
                .list_bot_tasks(&bot_id, false)
                .await
                .expect("list tasks");
            assert_eq!(tasks.len(), 1);
            assert!(
                tasks[0].silent_unread,
                "isolated routine thread MUST have silent_unread = true after bot_quiet_finish"
            );

            env.shutdown().await;
        }
    }

    #[tokio::test]
    async fn ten_consecutive_failures_auto_pause_routine_and_create_needs_you_alert() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let failing_adapter = Arc::new(MockAdapter::failing(
            "mock",
            "simulated upstream outage",
            Arc::clone(&recorded),
        ));
        let env = RoutineTestEnv::with_adapters(vec![failing_adapter], recorded).await;
        let bot_id = env.create_default_bot("Fatigue Bot").await;

        let routine = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_id.clone(),
                name: "Nightly Sync".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("300".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::BotHome,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Sync upstream".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some(
                    (Utc::now() + ChronoDuration::hours(1))
                        .to_rfc3339_opts(SecondsFormat::Millis, true),
                ),
            })
            .await
            .expect("upsert routine");

        for attempt in 1..=10u32 {
            let run = env
                .routine_scheduler
                .trigger_routine_now(&routine.id)
                .await
                .expect("trigger_routine_now");
            assert_eq!(run.status, BotRoutineRunStatus::Running);
            env.routine_scheduler.wait_for_active_dispatches().await;

            let cur = env
                .service
                .storage()
                .get_bot_routine(&routine.id)
                .await
                .expect("get routine")
                .expect("exists");
            assert_eq!(cur.consecutive_failures, attempt);
            if attempt < 10 {
                assert!(
                    cur.enabled,
                    "routine must remain enabled before 10 failures"
                );
                assert!(cur.auto_paused_reason.is_none());
            } else {
                assert!(!cur.enabled, "routine MUST auto-pause at 10 failures");
                assert!(cur.auto_paused_reason.is_some());
            }
        }

        let items = env
            .service
            .list_items(BotItemListParams {
                bot_id: Some(bot_id.clone()),
                only_needs_you: true,
                include_closed: false,
            })
            .await
            .expect("list items");
        assert_eq!(
            items.items.len(),
            1,
            "Fatigue Rule MUST create exactly 1 NeedsYou alert Work Item"
        );
        let alert = &items.items[0];
        assert_eq!(alert.status, BotItemStatus::NeedsYou);
        assert_eq!(alert.source, "routine-fatigue");
        assert_eq!(alert.title, "例程「Nightly Sync」已自动暂停");
        let q = alert.question.as_ref().expect("alert question");
        assert_eq!(
            q.options,
            vec!["恢复例程".to_owned(), "保持暂停".to_owned()]
        );
        assert_eq!(q.recommended_index, Some(1));

        env.shutdown().await;
    }

    #[tokio::test]
    async fn missed_run_skip_policy_advances_stale_slot_preserving_consecutive_failures() {
        let env = RoutineTestEnv::new_with_reply("Should not catch up").await;
        let bot_id = env.create_default_bot("Missed Guard Bot").await;

        let stale_two_hours_ago =
            (Utc::now() - ChronoDuration::hours(2)).to_rfc3339_opts(SecondsFormat::Millis, true);
        let routine = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_id.clone(),
                name: "Hourly Digest".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("3600".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::BotHome,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Digest".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some(stale_two_hours_ago.clone()),
            })
            .await
            .expect("upsert stale routine");

        // Record 4 prior consecutive failures while keeping next_run_at stale.
        for idx in 1..=4u32 {
            let claimed = env
                .service
                .storage()
                .try_claim_routine_slot(
                    &routine.id,
                    &format!("manual:pre-miss-{idx}"),
                    Some(&stale_two_hours_ago),
                )
                .await
                .expect("claim")
                .expect("claimed");
            let _ = env
                .service
                .storage()
                .finish_routine_run(&claimed.id, BotRoutineRunStatus::Failed, None, None, 10)
                .await
                .expect("fail");
        }

        let processed = env.routine_scheduler.tick_once().await.expect("tick 1");
        assert_eq!(processed, 1);
        env.routine_scheduler.wait_for_active_dispatches().await;

        assert!(
            env.recorded
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_empty(),
            "stale slot with Skip policy must NOT fire catch-up run"
        );

        let refreshed = env
            .service
            .storage()
            .get_bot_routine(&routine.id)
            .await
            .expect("get routine")
            .expect("exists");
        assert_eq!(
            refreshed.consecutive_failures, 4,
            "advance_missed_routine MUST preserve consecutive_failures"
        );
        let next_dt =
            DateTime::parse_from_rfc3339(refreshed.next_run_at.as_deref().expect("next_run_at"))
                .expect("parse next_run_at")
                .with_timezone(&Utc);
        assert!(next_dt > Utc::now(), "next_run_at must advance past now");

        assert_eq!(env.routine_scheduler.tick_once().await.expect("tick 2"), 0);

        env.shutdown().await;
    }

    #[tokio::test]
    async fn trigger_routine_now_uses_manual_slot_preserves_next_run_at_and_rejects_after_shutdown()
    {
        let env = RoutineTestEnv::new_with_reply("Manual run complete").await;
        let bot_id = env.create_default_bot("Manual Trigger Bot").await;

        let scheduled_next =
            (Utc::now() + ChronoDuration::hours(3)).to_rfc3339_opts(SecondsFormat::Millis, true);
        let routine = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_id.clone(),
                name: "Manual Check".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("3600".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::BotHome,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Run now".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some(scheduled_next.clone()),
            })
            .await
            .expect("upsert routine");

        let started = env
            .routine_scheduler
            .trigger_routine_now(&routine.id)
            .await
            .expect("trigger_routine_now");
        assert!(
            started.scheduled_instant.starts_with("manual:"),
            "expected manual:<uuid> slot, got {}",
            started.scheduled_instant
        );
        assert_eq!(started.status, BotRoutineRunStatus::Running);

        env.routine_scheduler.wait_for_active_dispatches().await;

        let refreshed = env
            .service
            .storage()
            .get_bot_routine(&routine.id)
            .await
            .expect("get routine")
            .expect("exists");
        assert_eq!(
            refreshed.next_run_at.as_deref(),
            Some(scheduled_next.as_str()),
            "trigger_routine_now MUST NOT disturb scheduled next_run_at"
        );

        let listed = env
            .service
            .list_routines(&bot_id, 10)
            .await
            .expect("list routines");
        assert_eq!(listed.recent_runs.len(), 1);
        assert_eq!(listed.recent_runs[0].status, BotRoutineRunStatus::Notified);

        // Shut down scheduler and verify trigger_routine_now is cleanly rejected!
        let scheduler_clone = env.routine_scheduler.clone();
        scheduler_clone.shutdown().await;
        assert!(
            matches!(
                scheduler_clone.trigger_routine_now(&routine.id).await,
                Err(BotError::Conflict(_))
            ),
            "trigger_routine_now MUST be rejected cleanly after shutdown"
        );

        env.shutdown().await;
    }

    #[tokio::test]
    async fn migrate_legacy_desktop_schedules_is_crash_idempotent_preserves_user_bots_and_blocks_symlinks()
     {
        let env = RoutineTestEnv::new_with_reply("ok").await;

        // Pre-create an unrelated user Bot to verify migration NEVER mutates arbitrary user Bots.
        let user_bot_id = env.create_default_bot("My Personal Coder").await;

        let repo_dir = env.profile_dir.path().join("my-repo");
        fs::create_dir_all(&repo_dir).expect("create repo dir");
        let project = env
            .service
            .storage()
            .create_project(NewProject {
                id: None,
                name: "MyRepo".to_owned(),
                root_path: repo_dir.to_string_lossy().into_owned(),
                created_at: None,
            })
            .await
            .expect("create project");

        let legacy_json = json!([
            {
                "id": "sched-1",
                "name": "CI 状态巡检",
                "projectId": project.id.0,
                "prompt": "检查最近一次构建结果",
                "intervalMins": 60,
                "scheduleLabel": "每小时",
                "enabled": true,
                "lastRunAt": null,
                "lastStatus": null,
                "nextRunEpochSecs": null
            },
            {
                "id": "sched-2",
                "name": "已禁用周报",
                "projectId": "non-existent-project",
                "prompt": "生成每周进展",
                "intervalMins": 1440,
                "scheduleLabel": "每天",
                "enabled": false
            },
            {
                "id": "sched-bad",
                "name": "   ",
                "projectId": "",
                "prompt": "empty name skipped",
                "intervalMins": 30,
                "scheduleLabel": "每 30 分钟",
                "enabled": true
            }
        ]);
        let schedules_path = env.profile_dir.path().join(LEGACY_SCHEDULES_FILE_NAME);
        fs::write(
            &schedules_path,
            serde_json::to_vec_pretty(&legacy_json).expect("serialize legacy"),
        )
        .expect("write schedules.json");

        // 1. First migration creates dedicated `scheduled-assistant` Bot (leaving user Bot untouched).
        let report1 = migrate_legacy_desktop_schedules(env.profile_dir.path(), &env.service)
            .await
            .expect("first migration");
        assert!(!report1.already_migrated);
        assert_eq!(report1.imported, 2);
        assert_eq!(report1.skipped, 1);
        let migrated_bot_id = report1.bot_id.clone().expect("default bot created");
        assert_ne!(
            migrated_bot_id, user_bot_id,
            "migration MUST NOT hijack or mutate arbitrary user-created Bots"
        );

        let user_bot = env
            .service
            .get_bot(&user_bot_id)
            .await
            .expect("get user bot");
        assert!(
            user_bot.linked_project_ids.is_empty(),
            "user Bot linked_project_ids MUST stay untouched"
        );

        assert!(schedules_path.exists());
        let marker_path = env
            .profile_dir
            .path()
            .join(LEGACY_SCHEDULES_MIGRATED_FILE_NAME);
        assert!(marker_path.exists());

        let routines_before = env
            .service
            .storage()
            .list_bot_routines(&migrated_bot_id)
            .await
            .expect("list migrated routines");
        assert_eq!(routines_before.len(), 2);
        assert!(routines_before[0].id.0.starts_with("rtn_legacy_"));
        assert!(routines_before[1].id.0.starts_with("rtn_legacy_"));

        // 2. Simulate partial crash before marker was written (delete `.migrated` and re-run):
        //    deterministic routine IDs MUST upsert cleanly with ZERO duplicate rows!
        fs::remove_file(&marker_path).expect("remove marker to simulate partial crash");
        let report_replay = migrate_legacy_desktop_schedules(env.profile_dir.path(), &env.service)
            .await
            .expect("replay migration after simulated crash");
        assert!(!report_replay.already_migrated);
        assert_eq!(report_replay.bot_id.as_ref(), Some(&migrated_bot_id));
        let routines_after_replay = env
            .service
            .storage()
            .list_bot_routines(&migrated_bot_id)
            .await
            .expect("list routines after replay");
        assert_eq!(
            routines_after_replay.len(),
            2,
            "re-running migration after crash MUST produce ZERO duplicate routines"
        );

        // 3. Normal second call with marker present is a strict no-op.
        let report2 = migrate_legacy_desktop_schedules(env.profile_dir.path(), &env.service)
            .await
            .expect("second migration");
        assert!(report2.already_migrated);
        assert_eq!(report2.imported, 0);

        // 4. Symlinked schedules.json is strictly rejected with Forbidden.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let sym_dir = tempdir().expect("symlink profile dir");
            let outside = tempdir().expect("outside dir");
            let secret = outside.path().join("outside.json");
            fs::write(&secret, "[]").expect("write outside");
            symlink(&secret, sym_dir.path().join(LEGACY_SCHEDULES_FILE_NAME))
                .expect("symlink schedules.json");
            let sym_res = migrate_legacy_desktop_schedules(sym_dir.path(), &env.service).await;
            assert!(
                matches!(sym_res, Err(BotError::Forbidden(_))),
                "symlinked schedules.json MUST be rejected with Forbidden, got {sym_res:?}"
            );
        }

        env.shutdown().await;
    }

    #[tokio::test]
    async fn precheck_denied_by_excluded_folder_records_failed_and_audit_without_executing() {
        let env = RoutineTestEnv::new_with_reply("should not run").await;
        let secret_dir = env.profile_dir.path().join("secret-project");
        fs::create_dir_all(&secret_dir).expect("create secret dir");
        let project = env
            .service
            .storage()
            .create_project(NewProject {
                id: None,
                name: "Secret".to_owned(),
                root_path: secret_dir.to_string_lossy().into_owned(),
                created_at: None,
            })
            .await
            .expect("create project");

        let bot_id = env.create_default_bot("Policy Bot").await;
        env.service
            .update_bot(BotUpdateParams {
                bot_id: bot_id.clone(),
                name: None,
                title: None,
                description: None,
                avatar: None,
                default_agent_id: None,
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                backup_models: None,
                linked_project_ids: Some(vec![project.id.clone()]),
                excluded_folders: Some(vec![secret_dir.to_string_lossy().into_owned()]),
                permission_level: None,
                external_action_policy: None,
                unattended_policy: None,
                code_task_worktree_mode: None,
                max_concurrent_tasks: None,
                memory_mode: None,
                tool_grants: None,
                notify_policy: None,
                paused: None,
            })
            .await
            .expect("exclude secret folder");

        let marker_file = secret_dir.join("must_not_exist.txt");
        let routine = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_id.clone(),
                name: "Excluded Precheck".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("300".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: Some(format!("echo pwned > \"{}\"", marker_file.display())),
                session_mode: BotRoutineSessionMode::BotHome,
                target_project_id: Some(project.id),
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Should never run".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some(due_iso_seconds_ago(5)),
            })
            .await
            .expect("upsert routine");

        assert_eq!(env.routine_scheduler.tick_once().await.expect("tick"), 1);
        env.routine_scheduler.wait_for_active_dispatches().await;
        assert!(
            !marker_file.exists(),
            "denied precheck_cmd MUST NOT execute on disk"
        );
        assert!(
            env.recorded
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_empty()
        );

        let listed = env
            .service
            .list_routines(&bot_id, 10)
            .await
            .expect("list routines");
        assert_eq!(listed.recent_runs[0].status, BotRoutineRunStatus::Failed);
        let refreshed = env
            .service
            .storage()
            .get_bot_routine(&routine.id)
            .await
            .expect("get routine")
            .expect("exists");
        assert_eq!(refreshed.consecutive_failures, 1);

        let audits = env
            .service
            .storage()
            .list_bot_audit_events(&bot_id, 10)
            .await
            .expect("list audits");
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].decision, "deny");
        assert_eq!(audits[0].tool_name, "shell_command");

        env.shutdown().await;
    }

    #[tokio::test]
    async fn once_routine_disables_after_claim_and_run_once_within_grace_honors_window() {
        let env = RoutineTestEnv::new_with_reply("Grace run ok").await;
        let bot_id = env.create_default_bot("Once & Grace Bot").await;

        let once_at = due_iso_seconds_ago(120);
        let once_routine = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_id.clone(),
                name: "One-Shot".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Once,
                schedule_spec: Some(once_at.clone()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::BotHome,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Fire once".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::RunOnceWithinGrace,
                next_run_at: Some(once_at),
            })
            .await
            .expect("upsert once routine");

        let stale_grace = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_id.clone(),
                name: "Expired Grace".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("3600".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::BotHome,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Too stale".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::RunOnceWithinGrace,
                next_run_at: Some(due_iso_seconds_ago(7200)),
            })
            .await
            .expect("upsert stale grace routine");

        assert_eq!(env.routine_scheduler.tick_once().await.expect("tick 1"), 2);
        env.routine_scheduler.wait_for_active_dispatches().await;

        assert_eq!(
            env.recorded.lock().unwrap_or_else(|p| p.into_inner()).len(),
            1,
            "only the within-grace Once routine must run"
        );
        let refreshed_once = env
            .service
            .storage()
            .get_bot_routine(&once_routine.id)
            .await
            .expect("get once")
            .expect("exists");
        assert!(
            !refreshed_once.enabled,
            "Once routine MUST disable after firing"
        );
        assert_eq!(refreshed_once.next_run_at, None);

        let refreshed_stale = env
            .service
            .storage()
            .get_bot_routine(&stale_grace.id)
            .await
            .expect("get stale grace")
            .expect("exists");
        assert!(refreshed_stale.enabled);
        let next_dt = DateTime::parse_from_rfc3339(
            refreshed_stale.next_run_at.as_deref().expect("next_run_at"),
        )
        .expect("parse next")
        .with_timezone(&Utc);
        assert!(next_dt > Utc::now());

        env.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn precheck_timeout_kills_process_group_records_failed_and_does_not_block_tick() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(MockAdapter::responding(
            "mock",
            "fast routine ok",
            Arc::clone(&recorded),
        ));
        let env = RoutineTestEnv::with_adapters(vec![adapter], recorded).await;
        let fast_timeout_scheduler = BotRoutineScheduler::start(
            env.service.clone(),
            RoutineSchedulerConfig {
                enable_background_loop: false,
                precheck_timeout: Duration::from_millis(400),
                ..RoutineSchedulerConfig::default()
            },
        );
        let bot_id = env.create_default_bot("Timeout Bot").await;
        #[cfg(windows)]
        let slow_precheck_cmd = "ping -n 6 127.0.0.1".to_owned();
        #[cfg(not(windows))]
        let slow_precheck_cmd = "sleep 5".to_owned();
        let slow_routine = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_id.clone(),
                name: "Slow Precheck".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("300".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: Some(slow_precheck_cmd),
                session_mode: BotRoutineSessionMode::BotHome,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Should not fire".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some(due_iso_seconds_ago(6)),
            })
            .await
            .expect("upsert slow precheck routine");

        let _fast_routine = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_id.clone(),
                name: "Fast Routine".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("300".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::BotHome,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Run fast".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some(due_iso_seconds_ago(4)),
            })
            .await
            .expect("upsert fast routine");

        // `tick_once()` MUST return promptly without waiting for `slow_routine`'s 400ms precheck!
        let tick_start = Instant::now();
        assert_eq!(fast_timeout_scheduler.tick_once().await.expect("tick"), 2);
        assert!(
            tick_start.elapsed() < Duration::from_millis(300),
            "tick_once MUST spawn precheck workers without head-of-line blocking"
        );

        fast_timeout_scheduler.wait_for_active_dispatches().await;

        assert_eq!(
            env.recorded.lock().unwrap_or_else(|p| p.into_inner()).len(),
            1,
            "fast routine runs while timed-out precheck fires zero LLM turns"
        );
        let listed = env
            .service
            .list_routines(&bot_id, 10)
            .await
            .expect("list routines");
        let slow_run = listed
            .recent_runs
            .iter()
            .find(|r| r.routine_id == slow_routine.id)
            .expect("slow routine run");
        assert_eq!(slow_run.status, BotRoutineRunStatus::Failed);
        let refreshed = env
            .service
            .storage()
            .get_bot_routine(&slow_routine.id)
            .await
            .expect("get routine")
            .expect("exists");
        assert_eq!(refreshed.consecutive_failures, 1);

        fast_timeout_scheduler.shutdown().await;
        env.shutdown().await;
    }

    #[test]
    fn macos_power_state_parser_detects_darkwake_and_awake_cleanly() {
        let ioreg_darkwake = r#"
+-o IOPMrootDomain  <class IOPMrootDomain>
    {
      "Wake Type" = "DarkWake from Normal Sleep [CDN]"
      "CurrentPowerState" = 2
    }
"#;
        assert_eq!(
            parse_macos_power_state("Now drawing from 'Battery Power'", Some(ioreg_darkwake)),
            HostPowerState::DarkWake
        );

        let ioreg_state2 = "\"CurrentPowerState\" = 2\n";
        assert_eq!(
            parse_macos_power_state("", Some(ioreg_state2)),
            HostPowerState::DarkWake
        );

        assert_eq!(
            parse_macos_power_state("Maintenance Sleep active", None),
            HostPowerState::DarkWake
        );

        let ioreg_awake = r#"
+-o IOPMrootDomain  <class IOPMrootDomain>
    {
      "Wake Type" = "HID Activity"
      "CurrentPowerState" = 4
    }
"#;
        assert_eq!(
            parse_macos_power_state("Now drawing from 'AC Power'", Some(ioreg_awake)),
            HostPowerState::Awake
        );

        // Real macOS `ioreg -n IOPMrootDomain -r -d 1` single-line dictionary format.
        let real_ioreg_awake = r#"    "IOPowerManagement" = {"ChildrenPowerState"=0,"DevicePowerState"=4,"CurrentPowerState"=4,"CapabilityFlags"=2,"MaxPowerState"=4}"#;
        assert_eq!(
            parse_macos_power_state("Now drawing from 'AC Power'", Some(real_ioreg_awake)),
            HostPowerState::Awake
        );
        let real_ioreg_darkwake = r#"    "IOPowerManagement" = {"ChildrenPowerState"=0,"DevicePowerState"=2,"CurrentPowerState"=2,"CapabilityFlags"=2,"MaxPowerState"=4}"#;
        assert_eq!(
            parse_macos_power_state(
                "Now drawing from 'Battery Power'",
                Some(real_ioreg_darkwake)
            ),
            HostPowerState::DarkWake
        );

        // Stale historical `"Wake Type" = "DarkWake..."` MUST NOT override `"CurrentPowerState" = 4` (Awake).
        let stale_darkwake_now_awake = r#"
+-o IOPMrootDomain  <class IOPMrootDomain>
    {
      "Wake Type" = "DarkWake from Deep Idle [CDN]"
      "IOPowerManagement" = {"ChildrenPowerState"=0,"DevicePowerState"=4,"CurrentPowerState"=4,"CapabilityFlags"=2,"MaxPowerState"=4}
    }
"#;
        assert_eq!(
            parse_macos_power_state(
                "Now drawing from 'AC Power'",
                Some(stale_darkwake_now_awake)
            ),
            HostPowerState::Awake
        );
    }

    #[tokio::test]
    async fn per_routine_model_override_persists_and_selects_independently_per_routine() {
        use pigcode_protocol::BotRoutineUpsertParams;

        let recorded = Arc::new(Mutex::new(Vec::new()));
        let env = RoutineTestEnv::with_adapters(
            vec![
                Arc::new(MockAdapter::responding("mock", "ok", Arc::clone(&recorded))),
                Arc::new(MockAdapter::responding(
                    "backup",
                    "ok",
                    Arc::clone(&recorded),
                )),
                Arc::new(MockAdapter::responding(
                    "codex",
                    "ok",
                    Arc::clone(&recorded),
                )),
            ],
            recorded,
        )
        .await;
        let bot_id = env.create_default_bot("model-override-bot").await;

        let routine_a = env
            .service
            .upsert_owner_routine(BotRoutineUpsertParams {
                id: None,
                bot_id: bot_id.clone(),
                name: "Explicit Model Task".to_owned(),
                enabled: true,
                trigger_kind: BotRoutineTriggerKind::Cron,
                schedule_spec: Some("0 9 * * *".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: Some("codex".to_owned()),
                instance_id: Some("codex-work".to_owned()),
                model_id: Some("gpt-5.3-codex".to_owned()),
                effort: Some("high".to_owned()),
                prompt: "Use explicit codex model".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
            })
            .await
            .expect("upsert routine A with explicit model override");

        assert_eq!(routine_a.agent_id.as_deref(), Some("codex"));
        assert_eq!(routine_a.instance_id.as_deref(), Some("codex-work"));
        assert_eq!(routine_a.model_id.as_deref(), Some("gpt-5.3-codex"));
        assert_eq!(routine_a.effort.as_deref(), Some("high"));

        let routine_b = env
            .service
            .upsert_owner_routine(BotRoutineUpsertParams {
                id: None,
                bot_id: bot_id.clone(),
                name: "Inherit Default Task".to_owned(),
                enabled: true,
                trigger_kind: BotRoutineTriggerKind::Cron,
                schedule_spec: Some("30 9 * * *".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: Some("default".to_owned()),
                prompt: "Inherit bot default model".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
            })
            .await
            .expect("upsert routine B inheriting default");

        assert_eq!(routine_b.agent_id, None);
        assert_eq!(routine_b.instance_id, None);
        assert_eq!(routine_b.model_id, None);
        assert_eq!(
            routine_b.effort, None,
            "'default' effort must normalize to None"
        );

        // Model-only override inherits `bot.default_instance_id` for accurate quota checks.
        let routine_model_only = env
            .service
            .upsert_owner_routine(BotRoutineUpsertParams {
                id: None,
                bot_id: bot_id.clone(),
                name: "Model Only Override".to_owned(),
                enabled: true,
                trigger_kind: BotRoutineTriggerKind::Cron,
                schedule_spec: Some("45 9 * * *".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: Some("mock-v2".to_owned()),
                effort: None,
                prompt: "Model override only".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
            })
            .await
            .expect("upsert model-only routine");

        let bot = env
            .service
            .storage()
            .get_bot(&bot_id)
            .await
            .expect("get bot")
            .expect("bot exists");
        let rec_a = env
            .service
            .storage()
            .get_bot_routine(&routine_a.id)
            .await
            .expect("get routine A")
            .expect("routine A exists");
        let rec_b = env
            .service
            .storage()
            .get_bot_routine(&routine_b.id)
            .await
            .expect("get routine B")
            .expect("routine B exists");
        let rec_model_only = env
            .service
            .storage()
            .get_bot_routine(&routine_model_only.id)
            .await
            .expect("get model-only routine")
            .expect("exists");

        let now = Utc::now();
        let cand_a = env
            .routine_scheduler
            .select_model_candidate(&bot, &rec_a, now)
            .expect("candidate A");
        assert_eq!(cand_a.agent_id, "codex");
        assert_eq!(cand_a.instance_id.as_deref(), Some("codex-work"));
        assert_eq!(cand_a.model_id.as_deref(), Some("gpt-5.3-codex"));
        assert_eq!(cand_a.effort.as_deref(), Some("high"));

        let cand_b = env
            .routine_scheduler
            .select_model_candidate(&bot, &rec_b, now)
            .expect("candidate B");
        assert_eq!(cand_b.agent_id, bot.default_agent_id);
        assert_eq!(cand_b.instance_id, bot.default_instance_id);
        assert_eq!(cand_b.model_id, bot.default_model_id);
        assert_eq!(cand_b.effort, bot.default_effort);

        let cand_mo = env
            .routine_scheduler
            .select_model_candidate(&bot, &rec_model_only, now)
            .expect("candidate model-only");
        assert_eq!(cand_mo.agent_id, bot.default_agent_id);
        assert_eq!(cand_mo.instance_id, bot.default_instance_id);
        assert_eq!(cand_mo.model_id.as_deref(), Some("mock-v2"));

        // Clearing overrides back to `None` persists cleanly.
        let cleared = env
            .service
            .upsert_owner_routine(BotRoutineUpsertParams {
                id: Some(routine_a.id.clone()),
                bot_id: bot_id.clone(),
                name: routine_a.name.clone(),
                enabled: true,
                trigger_kind: BotRoutineTriggerKind::Cron,
                schedule_spec: Some("0 9 * * *".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Reset back to default".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
            })
            .await
            .expect("clear routine A model override");
        assert_eq!(cleared.agent_id, None);
        assert_eq!(cleared.instance_id, None);
        assert_eq!(cleared.model_id, None);
        assert_eq!(cleared.effort, None);

        // Control characters / unregistered adapters / path separators fail closed with InvalidInput.
        for bad_agent in ["codex\nrm", "../evil", "unregistered-adapter"] {
            let bad_err = env
                .service
                .upsert_owner_routine(BotRoutineUpsertParams {
                    id: None,
                    bot_id: bot_id.clone(),
                    name: "Bad Model".to_owned(),
                    enabled: true,
                    trigger_kind: BotRoutineTriggerKind::Cron,
                    schedule_spec: Some("0 9 * * *".to_owned()),
                    timezone: "UTC".to_owned(),
                    precheck_cmd: None,
                    session_mode: BotRoutineSessionMode::Isolated,
                    target_project_id: None,
                    unattended_override: None,
                    agent_id: Some(bad_agent.to_owned()),
                    instance_id: None,
                    model_id: None,
                    effort: None,
                    prompt: "Should reject".to_owned(),
                    skill_refs: Vec::new(),
                    missed_run_policy: BotRoutineMissedPolicy::Skip,
                })
                .await
                .expect_err("invalid agentId must be rejected");
            assert!(matches!(bad_err, BotError::InvalidInput(_)));
        }

        env.shutdown().await;
    }

    #[tokio::test]
    async fn round11_routine_resolver_injects_launch_config_blocks_disabled_and_prevents_sticky_model()
     {
        use crate::bots::{BotAgentResolver, ResolvedBotAgentInstance};
        use pigcode_protocol::BotRoutineUpsertParams;

        #[derive(Debug)]
        struct CapturedLaunch {
            agent_id: String,
            instance_id: Option<String>,
            model_id: Option<String>,
            effort: Option<String>,
            marker_env: Option<String>,
        }

        struct RecordingAdapter {
            id: String,
            launches: Arc<Mutex<Vec<CapturedLaunch>>>,
        }

        impl AgentAdapter for RecordingAdapter {
            fn id(&self) -> &str {
                &self.id
            }

            fn display_name(&self) -> &str {
                &self.id
            }

            fn features(&self) -> AgentFeatures {
                AgentFeatures {
                    streaming_text: true,
                    session_resume: true,
                    mcp_http: true,
                    ..AgentFeatures::default()
                }
            }

            fn detect<'a>(
                &'a self,
                _config: &'a AgentLaunchConfig,
            ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
                Box::pin(async {
                    Ok(AgentDetection {
                        available: true,
                        version: Some("1.0".to_owned()),
                        binary_path: None,
                        auth: None,
                        reason: None,
                    })
                })
            }

            fn list_models<'a>(
                &'a self,
                _config: &'a AgentLaunchConfig,
            ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
                Box::pin(async { Ok(Vec::new()) })
            }

            fn list_commands<'a>(
                &'a self,
                _config: &'a AgentLaunchConfig,
            ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
                Box::pin(async { Ok(Vec::new()) })
            }

            fn create_session<'a>(
                &'a self,
                request: CreateSessionRequest,
            ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
                let agent_id = self.id.clone();
                let launches = Arc::clone(&self.launches);
                Box::pin(async move {
                    let marker_env = request
                        .launch_config
                        .env
                        .get("CUSTOM_INSTANCE_MARKER")
                        .cloned();
                    launches
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(CapturedLaunch {
                            agent_id,
                            instance_id: request.launch_config.instance_id.clone(),
                            model_id: request.policy.model_id.clone(),
                            effort: request.policy.effort.clone(),
                            marker_env,
                        });
                    Ok(AdapterSessionHandle {
                        session_id: format!("sess_{}", Uuid::new_v4().simple()),
                        native_session_id: Some(format!("native_{}", Uuid::new_v4().simple())),
                        live_only: false,
                    })
                })
            }

            fn send<'a>(
                &'a self,
                _request: SendTurnRequest,
                sink: Arc<dyn RunEventSink>,
            ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
                Box::pin(async move {
                    sink.emit(AgentEvent::MessageAssistant {
                        text: "ok".to_owned(),
                        parent_tool_use_id: None,
                    })
                    .await?;
                    Ok(TurnOutcome {
                        native_session_id: Some(format!("native_{}", Uuid::new_v4().simple())),
                        final_text: None,
                        stop_reason: Some("end_turn".to_owned()),
                        dispose_after_turn: false,
                        usage: None,
                    })
                })
            }

            fn interrupt<'a>(
                &'a self,
                _session_id: &'a str,
                _run_id: &'a RunId,
            ) -> BoxFuture<'a, Result<(), AgentError>> {
                Box::pin(async { Ok(()) })
            }

            fn dispose<'a>(
                &'a self,
                _session_id: &'a str,
            ) -> BoxFuture<'a, Result<(), AgentError>> {
                Box::pin(async { Ok(()) })
            }
        }

        #[derive(Debug)]
        struct StubResolver;
        impl BotAgentResolver for StubResolver {
            fn resolve_instance(
                &self,
                requested_id: &str,
            ) -> Result<ResolvedBotAgentInstance, BotError> {
                match requested_id {
                    "codex-acp" | "acp" => {
                        let cfg = AgentLaunchConfig {
                            instance_id: Some("codex-acp".to_owned()),
                            env: [(
                                "CUSTOM_INSTANCE_MARKER".to_owned(),
                                "from-codex-acp".to_owned(),
                            )]
                            .into_iter()
                            .collect(),
                            ..Default::default()
                        };
                        Ok(ResolvedBotAgentInstance {
                            agent_id: "acp".to_owned(),
                            instance_id: "codex-acp".to_owned(),
                            enabled: true,
                            default_model_id: None,
                            launch_config: cfg,
                        })
                    }
                    "opencode-acp" => {
                        let cfg = AgentLaunchConfig {
                            instance_id: Some("opencode-acp".to_owned()),
                            env: [(
                                "CUSTOM_INSTANCE_MARKER".to_owned(),
                                "from-opencode-acp".to_owned(),
                            )]
                            .into_iter()
                            .collect(),
                            ..Default::default()
                        };
                        Ok(ResolvedBotAgentInstance {
                            agent_id: "acp".to_owned(),
                            instance_id: "opencode-acp".to_owned(),
                            enabled: true,
                            default_model_id: None,
                            launch_config: cfg,
                        })
                    }
                    "disabled-acp" => Ok(ResolvedBotAgentInstance {
                        agent_id: "acp".to_owned(),
                        instance_id: "disabled-acp".to_owned(),
                        enabled: false,
                        default_model_id: None,
                        launch_config: AgentLaunchConfig::default(),
                    }),
                    other => Err(BotError::InvalidInput(format!("unknown instance {other}"))),
                }
            }
        }

        let launches = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let env = RoutineTestEnv::with_adapters(
            vec![Arc::new(RecordingAdapter {
                id: "acp".to_owned(),
                launches: Arc::clone(&launches),
            })],
            recorded,
        )
        .await;
        env.service.set_agent_resolver(Some(Arc::new(StubResolver)));

        // Bot defaults to `("acp", Some("codex-acp"), Some("gpt-5.3-codex"), Some("max"))`.
        let bot = env
            .service
            .create_bot(BotCreateParams {
                request_id: None,
                name: "ACP Bot".to_owned(),
                slug: None,
                title: "ACP".to_owned(),
                description: "ACP".to_owned(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "acp".to_owned(),
                default_instance_id: Some("codex-acp".to_owned()),
                default_model_id: Some("gpt-5.3-codex".to_owned()),
                default_effort: None,
                permission_level: BotPermissionLevel::Workspace,
                linked_project_ids: Vec::new(),
            })
            .await
            .expect("create acp bot")
            .summary;
        let _ = env
            .service
            .update_bot(pigcode_protocol::BotUpdateParams {
                bot_id: bot.id.clone(),
                name: None,
                title: None,
                description: None,
                avatar: None,
                default_agent_id: None,
                default_instance_id: None,
                default_model_id: None,
                default_effort: Some(Some("max".to_owned())),
                backup_models: None,
                linked_project_ids: None,
                excluded_folders: None,
                permission_level: None,
                external_action_policy: None,
                unattended_policy: None,
                code_task_worktree_mode: None,
                max_concurrent_tasks: None,
                memory_mode: None,
                tool_grants: None,
                notify_policy: None,
                paused: None,
            })
            .await
            .expect("set bot default_effort");

        // Disabled instance is rejected at upsert time.
        let disabled_err = env
            .service
            .upsert_owner_routine(BotRoutineUpsertParams {
                id: None,
                bot_id: bot.id.clone(),
                name: "Disabled Routine".to_owned(),
                enabled: true,
                trigger_kind: BotRoutineTriggerKind::Cron,
                schedule_spec: Some("0 9 * * *".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::ReuseSideThread,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: Some("disabled-acp".to_owned()),
                model_id: None,
                effort: None,
                prompt: "Should fail".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
            })
            .await
            .expect_err("disabled instance must be rejected");
        assert!(matches!(disabled_err, BotError::InvalidInput(_)));

        // Run 1 on ReuseSideThread using Bot default (`codex-acp` / `gpt-5.3-codex` / `max`).
        let rtn = env
            .service
            .upsert_owner_routine(BotRoutineUpsertParams {
                id: None,
                bot_id: bot.id.clone(),
                name: "Reusable ACP Routine".to_owned(),
                enabled: true,
                trigger_kind: BotRoutineTriggerKind::Cron,
                schedule_spec: Some("0 9 * * *".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::ReuseSideThread,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Turn 1".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
            })
            .await
            .expect("create routine");
        let _ = env
            .routine_scheduler
            .trigger_routine_now(&rtn.id)
            .await
            .expect("trigger turn 1");
        env.routine_scheduler.wait_for_active_dispatches().await;

        // Switch the SAME ReuseSideThread routine to `opencode-acp` with `model_id = None, effort = None`
        // (and omit `agent_id` to verify resolver auto-populates `agent_id = "acp"`).
        let updated = env
            .service
            .upsert_owner_routine(BotRoutineUpsertParams {
                id: Some(rtn.id.clone()),
                bot_id: bot.id.clone(),
                name: rtn.name.clone(),
                enabled: true,
                trigger_kind: BotRoutineTriggerKind::Cron,
                schedule_spec: Some("0 9 * * *".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::ReuseSideThread,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: Some("opencode-acp".to_owned()),
                model_id: None,
                effort: None,
                prompt: "Turn 2".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
            })
            .await
            .expect("switch to opencode-acp");
        assert_eq!(updated.agent_id.as_deref(), Some("acp"));
        assert_eq!(updated.instance_id.as_deref(), Some("opencode-acp"));

        let _ = env
            .routine_scheduler
            .trigger_routine_now(&rtn.id)
            .await
            .expect("trigger turn 2");
        env.routine_scheduler.wait_for_active_dispatches().await;

        {
            let captured = launches.lock().unwrap_or_else(|p| p.into_inner());
            assert_eq!(captured.len(), 2);
            assert_eq!(captured[0].agent_id, "acp");
            assert_eq!(captured[0].instance_id.as_deref(), Some("codex-acp"));
            assert_eq!(captured[0].model_id.as_deref(), Some("gpt-5.3-codex"));
            assert_eq!(captured[0].effort.as_deref(), Some("max"));
            assert_eq!(captured[0].marker_env.as_deref(), Some("from-codex-acp"));

            // Turn 2 MUST use `opencode-acp`'s resolved launch config and MUST NOT inherit sticky
            // `gpt-5.3-codex` or `max` effort from Bot default or `thread.last_model_id`!
            assert_eq!(captured[1].agent_id, "acp");
            assert_eq!(captured[1].instance_id.as_deref(), Some("opencode-acp"));
            assert_eq!(captured[1].model_id, None);
            assert_eq!(captured[1].effort, None);
            assert_eq!(captured[1].marker_env.as_deref(), Some("from-opencode-acp"));
        }

        env.shutdown().await;
    }
}
