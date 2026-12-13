//! Incremental read-only local session usage scanners for Claude Code (`.jsonl`),
//! OpenCode (`opencode.db` v1 `message` + v2 `session_message` + `-wal` + legacy JSON),
//! Codex (`sessions/**/*.{jsonl,jsonl.zst}` + `archived_sessions/**`), and Antigravity
//! (`~/.gemini/{antigravity,antigravity-cli,antigravity-acp,antigravity-ide,antigravity-backup}/conversations/*.db`),
//! persisted into Host SQLite (`external_usage_records` + `usage_sync_state`) for fast
//! `usage.summary` queries aligned with `cc-switch` and T3 Code.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::capabilities::InstanceProviderKind;
use crate::storage::{ExternalUsageRecord, StorageHandle, UsageSyncWatermark};

/// Sentinel key in `usage_sync_state` recording the scanner/pricing schema version.
/// When bumped, stale external usage rows and watermarks are atomically cleared and rebuilt once.
const USAGE_SYNC_VERSION_KEY: &str = "__usage_sync_version__";
const USAGE_SYNC_SCHEMA_VERSION: i64 = 3;

/// Minimum interval between automatic disk rescans unless `force_sync == true`.
const DEFAULT_SYNC_THROTTLE: Duration = Duration::from_secs(15);

/// Maximum Antigravity conversation SQLite files scanned per `conversations/` directory in one pass.
const MAX_ANTIGRAVITY_DBS: usize = 2_000;

/// Maximum depth when walking session subdirectories.
const MAX_WALK_DEPTH: usize = 6;

/// Codex `.jsonl.zst` files modified within the last 35 days are ALWAYS scanned synchronously so
/// `Today`, `Last7Days`, and `Last30Days` are 100% complete on the very first sync.
const CODEX_RECENT_ZST_WINDOW_MS: i64 = 35 * 24 * 60 * 60 * 1000;

/// Compressed byte budget for older (`> 35d`) Codex `.jsonl.zst` files during a synchronous pass.
/// Set to `0` so interactive `usage.summary` calls finish in seconds with 100% 35-day coverage
/// while historical (`> 35d`) `.jsonl.zst` archives backfill non-blockingly in the background.
const CODEX_SYNC_BACKFILL_ZST_BUDGET_BYTES: u64 = 0;

/// Compressed byte budget per background backfill chunk for historical (`> 35d`) Codex `.jsonl.zst`.
const CODEX_BG_BACKFILL_CHUNK_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum worker threads used during multi-file JSONL / `.jsonl.zst` scan passes.
const SCAN_WORKER_THREADS: usize = 4;

/// Burst gap (ms) for suppressing copied parent history in forked Codex session files.
const CODEX_FORK_COPY_MAX_GAP_MS: i64 = 1_000;

/// Target instance metadata passed to [`sync_external_usage_sources`].
#[derive(Debug, Clone, Hash)]
pub struct UsageSyncTarget {
    pub instance_id: String,
    pub provider: InstanceProviderKind,
    pub config_dir: Option<PathBuf>,
    pub shadow_home: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub is_default_slot: bool,
}

/// Optional directory overrides for offline deterministic unit tests.
#[derive(Debug, Clone, Default, Hash)]
pub struct UsageSyncRoots {
    pub claude_native_dir: Option<PathBuf>,
    pub codex_native_dir: Option<PathBuf>,
    pub opencode_native_data_dir: Option<PathBuf>,
    pub gemini_native_dir: Option<PathBuf>,
}

impl UsageSyncRoots {
    #[must_use]
    pub fn from_environment() -> Self {
        let home = default_home_dir();
        let xdg_data = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".local").join("share")));
        let gemini_native_dir = std::env::var_os("GEMINI_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".gemini")));
        Self {
            claude_native_dir: home.as_ref().map(|h| h.join(".claude")),
            codex_native_dir: home.as_ref().map(|h| h.join(".codex")),
            opencode_native_data_dir: xdg_data.map(|d| d.join("opencode")),
            gemini_native_dir,
        }
    }
}

/// Shared throttle and background-backfill coordination state so rapid filter changes on the
/// desktop Usage page serve straight from SQLite without repeatedly hitting the filesystem.
#[derive(Debug, Default)]
pub struct UsageSyncThrottle {
    // Cover the full read/scan/commit cycle. The key invalidates the TTL
    // when an instance or one of its data directories changes.
    scan_scope: tokio::sync::Mutex<Option<u64>>,
    last_synced: Mutex<Option<(Instant, i64)>>,
    backfill_running: Arc<AtomicBool>,
}

struct BackfillGuard {
    flag: Arc<AtomicBool>,
}

impl Drop for BackfillGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

impl UsageSyncThrottle {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns cached `synced_at_ms` if a recent sync ran within [`DEFAULT_SYNC_THROTTLE`].
    #[must_use]
    pub fn recent_sync_ms(&self) -> Option<i64> {
        let guard = self
            .last_synced
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.and_then(|(inst, ts)| (inst.elapsed() < DEFAULT_SYNC_THROTTLE).then_some(ts))
    }

    pub fn mark_synced(&self, synced_at_ms: i64) {
        let mut guard = self
            .last_synced
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some((Instant::now(), synced_at_ms));
    }

    fn try_claim_backfill(&self) -> Option<BackfillGuard> {
        self.backfill_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| BackfillGuard {
                flag: Arc::clone(&self.backfill_running),
            })
    }
}

/// Incrementally scans all eligible external CLI usage stores for `targets` and persists
/// newly discovered records & watermarks into `storage`. Returns `synced_at_ms`,
/// or zero if the sync failed and callers must use the previous SQLite cache.
pub async fn sync_external_usage_sources(
    targets: &[UsageSyncTarget],
    roots: &UsageSyncRoots,
    storage: &StorageHandle,
    throttle: Option<&UsageSyncThrottle>,
    force_sync: bool,
) -> i64 {
    // Recheck freshness *after* waiting for any in-flight pass. Only retain a
    // fingerprint of the inputs, never a second copy of launch environments.
    let _scan_guard = if let Some(t) = throttle {
        let mut key = DefaultHasher::new();
        (storage.db_path(), roots, targets).hash(&mut key);
        let fingerprint = key.finish();
        let mut scope = t.scan_scope.lock().await;
        if !force_sync
            && *scope == Some(fingerprint)
            && let Some(ts) = t.recent_sync_ms()
        {
            return ts;
        }
        *t.last_synced
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *scope = Some(fingerprint);
        Some(scope)
    } else {
        None
    };
    let progress = match scan_and_commit(targets, roots, storage).await {
        Ok(progress) => progress,
        Err(err) => {
            tracing::warn!(error=%err, "usage synchronization failed; keeping the previous cache");
            return 0;
        }
    };

    // Drain remaining historical (`> 35d`) Codex `.jsonl.zst` archives in the background without
    // blocking the interactive RPC response.
    if progress.more_archives
        && let Some(t) = throttle
        && let Some(guard) = t.try_claim_backfill()
    {
        let bg_targets = targets.to_vec();
        let bg_roots = roots.clone();
        let bg_storage = storage.clone();
        drop(tokio::spawn(async move {
            let _guard = guard;
            run_codex_historical_backfill(bg_targets, bg_roots, bg_storage).await;
        }));
    }

    if progress.incomplete {
        tracing::warn!("some usage sources could not be read; retrying on the next sync");
        return 0;
    }
    let synced_at_ms = Utc::now().timestamp_millis();
    if let Some(t) = throttle {
        t.mark_synced(synced_at_ms);
    }
    synced_at_ms
}

#[derive(Default)]
struct ScanProgress {
    more_archives: bool,
    incomplete: bool,
}

async fn scan_and_commit(
    targets: &[UsageSyncTarget],
    roots: &UsageSyncRoots,
    storage: &StorageHandle,
) -> Result<ScanProgress, crate::storage::StorageError> {
    // An unreadable watermark is not an empty database: rebuilding on that
    // assumption would delete the previous cache on a transient read error.
    let mut watermarks = storage.load_usage_sync_states().await?;
    let needs_reset =
        watermarks.get(USAGE_SYNC_VERSION_KEY).map(|(_, v)| *v) != Some(USAGE_SYNC_SCHEMA_VERSION);
    // An existing ledger must survive a failed upgrade. Read old compressed
    // archives now only on upgrades, retaining background backfill on first use.
    let upgrading = needs_reset
        && (!watermarks.is_empty()
            || storage
                .run(|conn| {
                    Ok(conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM external_usage_records)",
                        [],
                        |row| row.get::<_, bool>(0),
                    )?)
                })
                .await?);
    if needs_reset {
        watermarks.clear();
    }

    let targets_owned = targets.to_vec();
    let roots_owned = roots.clone();
    let now_ms = Utc::now().timestamp_millis();

    let (records, mut next_watermarks, progress) = tokio::task::spawn_blocking(move || {
        scan_all_targets_blocking(
            &targets_owned,
            &roots_owned,
            &watermarks,
            now_ms,
            if upgrading {
                u64::MAX
            } else {
                CODEX_SYNC_BACKFILL_ZST_BUDGET_BYTES
            },
        )
    })
    .await
    .map_err(std::io::Error::other)?;

    if upgrading && progress.incomplete {
        // No version marker or partial data may replace the previous generation.
        return Ok(progress);
    }
    if needs_reset {
        next_watermarks.push(UsageSyncWatermark {
            sync_key: USAGE_SYNC_VERSION_KEY.to_owned(),
            last_mtime_ns: 0,
            last_offset: USAGE_SYNC_SCHEMA_VERSION,
            updated_at_ms: now_ms,
        });
        storage
            .replace_external_usage_cache(records, next_watermarks)
            .await?;
    } else if !records.is_empty() || !next_watermarks.is_empty() {
        storage
            .apply_external_usage_batch(records, next_watermarks)
            .await?;
    }
    Ok(progress)
}

async fn run_codex_historical_backfill(
    targets: Vec<UsageSyncTarget>,
    roots: UsageSyncRoots,
    storage: StorageHandle,
) {
    let targets: Vec<_> = targets
        .into_iter()
        .filter(|t| t.provider == InstanceProviderKind::Codex)
        .collect();
    for _ in 0..64 {
        let watermarks = match storage.load_usage_sync_states().await {
            Ok(w) => w,
            Err(_) => break,
        };
        let t_clone = targets.clone();
        let r_clone = roots.clone();
        let now_ms = Utc::now().timestamp_millis();

        let Ok((records, next_watermarks, progress)) = tokio::task::spawn_blocking(move || {
            scan_all_targets_blocking(
                &t_clone,
                &r_clone,
                &watermarks,
                now_ms,
                CODEX_BG_BACKFILL_CHUNK_BYTES,
            )
        })
        .await
        else {
            break;
        };

        let progressed = !records.is_empty() || !next_watermarks.is_empty();
        if progressed
            && let Err(error) = storage
                .apply_external_usage_batch(records, next_watermarks)
                .await
        {
            tracing::warn!(%error, "stopping usage backfill after a failed commit");
            break;
        }
        if !progress.more_archives || !progressed {
            break;
        }
        tokio::task::yield_now().await;
    }
}

fn canonical_or_self(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn scan_all_targets_blocking(
    targets: &[UsageSyncTarget],
    roots: &UsageSyncRoots,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
    older_zst_budget_bytes: u64,
) -> (
    Vec<ExternalUsageRecord>,
    Vec<UsageSyncWatermark>,
    ScanProgress,
) {
    // Prioritize default slots first so when multiple instances share the same native CLI data
    // directory, external session logs are attributed deterministically to the default slot once.
    let mut ordered: Vec<&UsageSyncTarget> = targets.iter().collect();
    ordered.sort_by_key(|t| (!t.is_default_slot, t.instance_id.as_str()));

    let native_gemini_canon = roots.gemini_native_dir.as_deref().map(canonical_or_self);
    let has_unisolated_antigravity = ordered.iter().any(|t| {
        if t.provider != InstanceProviderKind::Antigravity {
            return false;
        }
        let custom_gemini = t
            .env
            .get("GEMINI_HOME")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let points_to_native = custom_gemini
            .as_deref()
            .zip(native_gemini_canon.as_deref())
            .is_some_and(|(custom, native)| canonical_or_self(custom) == native);
        (t.config_dir.is_none() && custom_gemini.is_none()) || points_to_native
    });

    let mut claimed_dirs: HashSet<(InstanceProviderKind, PathBuf)> = HashSet::new();
    let mut all_records = Vec::new();
    let mut all_watermarks = Vec::new();
    let mut progress = ScanProgress::default();

    for target in ordered {
        if target.provider == InstanceProviderKind::Antigravity {
            for conv_dir in
                resolve_antigravity_conversation_dirs(target, roots, has_unisolated_antigravity)
            {
                let canonical = canonical_or_self(&conv_dir);
                if !claimed_dirs.insert((InstanceProviderKind::Antigravity, canonical)) {
                    continue;
                }
                progress.incomplete |= !scan_antigravity_files(
                    &target.instance_id,
                    &conv_dir,
                    watermarks,
                    now_ms,
                    &mut all_records,
                    &mut all_watermarks,
                );
            }
            continue;
        }

        let Some(dir) = resolve_target_data_dir(target, roots) else {
            continue;
        };
        let canonical = canonical_or_self(&dir);
        if !claimed_dirs.insert((target.provider, canonical)) {
            continue;
        }

        match target.provider {
            InstanceProviderKind::Claude => {
                progress.incomplete |= !scan_claude_files(
                    &target.instance_id,
                    &dir,
                    watermarks,
                    now_ms,
                    &mut all_records,
                    &mut all_watermarks,
                );
            }
            InstanceProviderKind::OpenCode => {
                let db_override = target
                    .env
                    .get("OPENCODE_DB")
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty());
                if db_override != Some(":memory:") {
                    progress.incomplete |= !scan_opencode_data_dir_incremental(
                        &target.instance_id,
                        &dir,
                        db_override,
                        watermarks,
                        now_ms,
                        &mut all_records,
                        &mut all_watermarks,
                    );
                }
            }
            InstanceProviderKind::Codex => {
                let scan = scan_codex_dir_with_budget(
                    &target.instance_id,
                    &dir,
                    watermarks,
                    now_ms,
                    older_zst_budget_bytes,
                    &mut all_records,
                    &mut all_watermarks,
                );
                progress.incomplete |= scan.incomplete;
                progress.more_archives |= scan.more_archives;
            }
            InstanceProviderKind::Antigravity
            | InstanceProviderKind::GrokBuild
            | InstanceProviderKind::Other => {}
        }
    }

    (all_records, all_watermarks, progress)
}

fn resolve_target_data_dir(target: &UsageSyncTarget, roots: &UsageSyncRoots) -> Option<PathBuf> {
    match target.provider {
        InstanceProviderKind::Claude => target
            .env
            .get("CLAUDE_CONFIG_DIR")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| target.config_dir.clone())
            .or_else(|| roots.claude_native_dir.clone()),
        InstanceProviderKind::Codex => target
            .env
            .get("CODEX_HOME")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| target.shadow_home.clone())
            .or_else(|| target.config_dir.clone())
            .or_else(|| roots.codex_native_dir.clone()),
        InstanceProviderKind::OpenCode => {
            if let Some(data_dir) = target
                .env
                .get("OPENCODE_DATA_DIR")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                return Some(PathBuf::from(data_dir));
            }
            if let Some(xdg) = target
                .env
                .get("XDG_DATA_HOME")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                return Some(PathBuf::from(xdg).join("opencode"));
            }
            if let Some(home) = target
                .env
                .get("HOME")
                .or_else(|| target.env.get("USERPROFILE"))
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                return Some(
                    PathBuf::from(home)
                        .join(".local")
                        .join("share")
                        .join("opencode"),
                );
            }
            if let Some(cfg) = target.config_dir.as_deref()
                && cfg.join("opencode.db").is_file()
            {
                return Some(cfg.to_path_buf());
            }
            roots.opencode_native_data_dir.clone()
        }
        InstanceProviderKind::Antigravity
        | InstanceProviderKind::GrokBuild
        | InstanceProviderKind::Other => None,
    }
}

/// Scans `<claude_dir>/projects/**/*.jsonl` incrementally by file `mtime_ns`, pre-filtering raw
/// lines with SIMD `memchr::memmem` before JSON decoding and deduplicating streaming snapshots by
/// `message.id:requestId`.
pub fn scan_claude_dir_incremental(
    instance_id: &str,
    claude_dir: &Path,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
    out_records: &mut Vec<ExternalUsageRecord>,
    out_watermarks: &mut Vec<UsageSyncWatermark>,
) {
    scan_claude_files(
        instance_id,
        claude_dir,
        watermarks,
        now_ms,
        out_records,
        out_watermarks,
    );
}

fn scan_claude_files(
    instance_id: &str,
    claude_dir: &Path,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
    out_records: &mut Vec<ExternalUsageRecord>,
    out_watermarks: &mut Vec<UsageSyncWatermark>,
) -> bool {
    let projects_dir = claude_dir.join("projects");
    let mut files = Vec::new();
    let listed = collect_jsonl_files(&projects_dir, 0, false, &mut files);
    files.sort_by_key(|b| std::cmp::Reverse(b.0));

    let pending: Vec<(i64, PathBuf, String)> = files
        .into_iter()
        .filter_map(|(mtime, path)| {
            let mtime_ns = system_time_to_nanos(mtime);
            let sync_key = format!("claude:{instance_id}:{}", path.display());
            if let Some((prev_mtime, _)) = watermarks.get(&sync_key)
                && mtime_ns <= *prev_mtime
            {
                return None;
            }
            Some((mtime_ns, path, sync_key))
        })
        .collect();
    if pending.is_empty() {
        return listed;
    }

    let expected = out_watermarks.len() + pending.len();
    let worker_count = pending.len().clamp(1, SCAN_WORKER_THREADS);
    let cursor = AtomicUsize::new(0);
    let results: Vec<(Vec<ExternalUsageRecord>, Vec<UsageSyncWatermark>)> =
        std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(worker_count);
            for _ in 0..worker_count {
                handles.push(s.spawn(|| {
                    let usage_finder = memchr::memmem::Finder::new(b"\"usage\"");
                    let user_finder = memchr::memmem::Finder::new(b"\"type\":\"user\"");
                    let user_finder_sp = memchr::memmem::Finder::new(b"\"type\": \"user\"");
                    let ts_finder = memchr::memmem::Finder::new(b"\"timestamp\"");
                    let mut line_buf: Vec<u8> = Vec::with_capacity(64 * 1024);
                    let mut local_records = Vec::new();
                    let mut local_watermarks = Vec::new();
                    loop {
                        let idx = cursor.fetch_add(1, Ordering::Relaxed);
                        let Some((mtime_ns, path, sync_key)) = pending.get(idx) else {
                            break;
                        };
                        scan_single_claude_file(
                            instance_id,
                            path,
                            *mtime_ns,
                            sync_key,
                            now_ms,
                            &usage_finder,
                            &user_finder,
                            &user_finder_sp,
                            &ts_finder,
                            &mut line_buf,
                            &mut local_records,
                            &mut local_watermarks,
                        );
                    }
                    (local_records, local_watermarks)
                }));
            }
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });

    for (recs, wms) in results {
        out_records.extend(recs);
        out_watermarks.extend(wms);
    }
    // Every complete source, including an empty log, produces one watermark.
    listed && out_watermarks.len() == expected
}

#[allow(clippy::too_many_arguments)]
fn scan_single_claude_file(
    instance_id: &str,
    path: &Path,
    mtime_ns: i64,
    sync_key: &str,
    now_ms: i64,
    usage_finder: &memchr::memmem::Finder<'_>,
    user_finder: &memchr::memmem::Finder<'_>,
    user_finder_sp: &memchr::memmem::Finder<'_>,
    ts_finder: &memchr::memmem::Finder<'_>,
    line_buf: &mut Vec<u8>,
    out_records: &mut Vec<ExternalUsageRecord>,
    out_watermarks: &mut Vec<UsageSyncWatermark>,
) {
    let Ok(file) = File::open(path) else {
        return;
    };
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let file_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("session");

    struct ClaudeDedupRow {
        model_id: String,
        fresh_in: u64,
        output: u64,
        cache_read: u64,
        cache_create: u64,
        raw_cost: Option<f64>,
        ts_ms: i64,
        first_chunk_ts: i64,
        last_chunk_ts: i64,
        trigger_ts: Option<i64>,
        session_id: String,
    }

    let mut deduped: HashMap<String, ClaudeDedupRow> = HashMap::new();
    let mut last_user_ts: Option<i64> = None;
    let mut line_idx = 0usize;

    loop {
        line_buf.clear();
        let Ok(read_n) = reader.read_until(b'\n', line_buf) else {
            // Do not commit partial messages or mark the source complete.
            return;
        };
        if read_n == 0 {
            break;
        }
        line_idx += 1;

        // SIMD pre-filter: >95% of JSONL lines have no `"usage"` key.
        // Still extract `"timestamp"` cheaply on `"type":"user"` lines so TTFT / latency can be measured.
        if usage_finder.find(line_buf).is_none() {
            if (user_finder.find(line_buf).is_some() || user_finder_sp.find(line_buf).is_some())
                && let Some(ts) = extract_json_timestamp_ms_fast(line_buf, ts_finder)
            {
                last_user_ts = Some(ts);
            }
            continue;
        }
        let Ok(line_str) = std::str::from_utf8(line_buf) else {
            continue;
        };
        let trimmed = line_str.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if val.get("type").and_then(Value::as_str) == Some("user") {
            if let Some(ts) = val.get("timestamp").and_then(parse_timestamp_ms_value) {
                last_user_ts = Some(ts);
            }
            continue;
        }
        let Some(msg) = val.get("message").and_then(Value::as_object) else {
            continue;
        };
        let Some(usage) = msg.get("usage").and_then(Value::as_object) else {
            continue;
        };

        let fresh_in = usage
            .get("input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output = usage
            .get("output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_read = usage
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_create = usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if fresh_in == 0 && output == 0 && cache_read == 0 && cache_create == 0 {
            continue;
        }

        let model_id = msg
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "<synthetic>")
            .unwrap_or("unknown")
            .to_owned();

        let ts_ms = val
            .get("timestamp")
            .and_then(parse_timestamp_ms_value)
            .unwrap_or(now_ms);
        let raw_cost = val
            .get("costUSD")
            .or_else(|| val.get("cost_usd"))
            .and_then(Value::as_f64)
            .filter(|c| c.is_finite() && *c > 0.0);
        let session_id = val
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(file_stem)
            .to_owned();

        let msg_id = msg.get("id").and_then(Value::as_str).unwrap_or("");
        let req_id = val.get("requestId").and_then(Value::as_str).unwrap_or("");
        let dedup_key = if !msg_id.is_empty() || !req_id.is_empty() {
            format!("{msg_id}:{req_id}")
        } else {
            format!("{file_stem}:{line_idx}")
        };

        let total = fresh_in
            .saturating_add(output)
            .saturating_add(cache_read)
            .saturating_add(cache_create);
        match deduped.get_mut(&dedup_key) {
            None => {
                deduped.insert(
                    dedup_key,
                    ClaudeDedupRow {
                        model_id,
                        fresh_in,
                        output,
                        cache_read,
                        cache_create,
                        raw_cost,
                        ts_ms,
                        first_chunk_ts: ts_ms,
                        last_chunk_ts: ts_ms,
                        trigger_ts: last_user_ts,
                        session_id,
                    },
                );
            }
            Some(prev) => {
                prev.first_chunk_ts = prev.first_chunk_ts.min(ts_ms);
                prev.last_chunk_ts = prev.last_chunk_ts.max(ts_ms);
                let prev_total = prev
                    .fresh_in
                    .saturating_add(prev.output)
                    .saturating_add(prev.cache_read)
                    .saturating_add(prev.cache_create);
                if total >= prev_total {
                    prev.model_id = model_id;
                    prev.fresh_in = fresh_in;
                    prev.output = output;
                    prev.cache_read = cache_read;
                    prev.cache_create = cache_create;
                    prev.raw_cost = raw_cost.or(prev.raw_cost);
                    prev.ts_ms = ts_ms;
                    prev.session_id = session_id;
                }
            }
        }
    }

    for (dk, row) in deduped {
        let mut first_token_ms = row.trigger_ts.and_then(|t0| {
            let d = row.first_chunk_ts.saturating_sub(t0);
            (d > 0 && d < 300_000).then_some(d as u64)
        });
        let latency_ms = row
            .trigger_ts
            .and_then(|t0| {
                let d = row.last_chunk_ts.saturating_sub(t0);
                (d > 0 && d < 600_000).then_some(d as u64)
            })
            .or_else(|| {
                let d = row.last_chunk_ts.saturating_sub(row.first_chunk_ts);
                (d > 0 && d < 600_000).then_some(d as u64)
            });
        if let (Some(ft), Some(lat)) = (first_token_ms, latency_ms)
            && ft > lat
        {
            first_token_ms = Some(lat);
        }
        let decode_ms = latency_ms
            .zip(first_token_ms)
            .and_then(|(l, ft)| l.checked_sub(ft));
        let output_tps = compute_output_tps(row.output, latency_ms, decode_ms);

        let costs = resolve_cost_channels(
            row.raw_cost,
            false,
            &row.model_id,
            row.fresh_in,
            row.output,
            row.cache_read,
            row.cache_create,
        );

        out_records.push(ExternalUsageRecord {
            record_key: format!("claude:{instance_id}:{dk}"),
            instance_id: instance_id.to_owned(),
            provider_kind: "claude".to_owned(),
            model_id: row.model_id,
            input_tokens: row.fresh_in,
            output_tokens: row.output,
            cached_input_tokens: row.cache_read,
            cache_creation_tokens: row.cache_create,
            reasoning_tokens: 0,
            cost_usd: costs.total,
            input_cost_usd: costs.input,
            output_cost_usd: costs.output,
            cache_read_cost_usd: costs.cache_read,
            cache_creation_cost_usd: costs.cache_creation,
            latency_ms,
            first_token_ms,
            output_tps,
            session_id: Some(row.session_id),
            data_source: Some("claude_jsonl".to_owned()),
            created_at_ms: row.ts_ms,
        });
    }

    out_watermarks.push(UsageSyncWatermark {
        sync_key: sync_key.to_owned(),
        last_mtime_ns: mtime_ns,
        last_offset: 0,
        updated_at_ms: now_ms,
    });
}

/// Scans an OpenCode data directory (`opencode.db` + `opencode-<profile>.db` + legacy
/// `storage/message/**/*.json`), deduplicating messages across v2 `session_message`, v1 `message`,
/// and JSON files by `message_id`.
fn scan_opencode_data_dir_incremental(
    instance_id: &str,
    data_dir: &Path,
    db_override: Option<&str>,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
    out_records: &mut Vec<ExternalUsageRecord>,
    out_watermarks: &mut Vec<UsageSyncWatermark>,
) -> bool {
    let mut complete = true;
    let mut db_paths: Vec<PathBuf> = Vec::new();
    if let Some(custom_db) = db_override {
        let candidate = Path::new(custom_db);
        let full = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            data_dir.join(candidate)
        };
        if full.is_file() {
            db_paths.push(full);
        } else if full.try_exists().is_err() {
            complete = false;
        }
    } else if let Ok(entries) = fs::read_dir(data_dir) {
        let mut names: Vec<String> = entries
            .filter_map(|entry| {
                let Ok(entry) = entry else {
                    complete = false;
                    return None;
                };
                let Ok(ft) = entry.file_type() else {
                    complete = false;
                    return None;
                };
                if !ft.is_file() {
                    return None;
                }
                let name = entry.file_name().to_str()?.to_owned();
                is_opencode_db_filename(&name).then_some(name)
            })
            .collect();
        names.sort_by(|a, b| {
            let a_primary = a == "opencode.db";
            let b_primary = b == "opencode.db";
            b_primary.cmp(&a_primary).then_with(|| a.cmp(b))
        });
        for name in names {
            db_paths.push(data_dir.join(name));
        }
    } else if !matches!(data_dir.try_exists(), Ok(false)) {
        complete = false;
    }

    let mut seen_msg_ids: HashSet<String> = HashSet::new();
    for db_path in db_paths {
        complete &= scan_opencode_db_inner(
            instance_id,
            &db_path,
            watermarks,
            now_ms,
            &mut seen_msg_ids,
            out_records,
            out_watermarks,
        );
    }

    // Legacy JSON fallback (`<data_dir>/storage/message/**/*.json`)
    let legacy_dir = data_dir.join("storage").join("message");
    if legacy_dir.is_dir() {
        complete &= scan_opencode_legacy_json_dir(
            instance_id,
            &legacy_dir,
            watermarks,
            now_ms,
            &mut seen_msg_ids,
            out_records,
            out_watermarks,
        );
    }
    complete
}

fn is_opencode_db_filename(name: &str) -> bool {
    if name == "opencode.db" {
        return true;
    }
    let Some(rest) = name
        .strip_prefix("opencode-")
        .and_then(|s| s.strip_suffix(".db"))
    else {
        return false;
    };
    !rest.is_empty()
        && rest
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Scans `<opencode_db>` read-only, checking `max(mtime(db), mtime(db-wal))` and per-session
/// watermarks across BOTH OpenCode v2 (`session_v2` / `session_message`) and v1 (`session` /
/// `message`) schemas, importing completed assistant messages with exact tokens and cost.
pub fn scan_opencode_db_incremental(
    instance_id: &str,
    db_path: &Path,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
    out_records: &mut Vec<ExternalUsageRecord>,
    out_watermarks: &mut Vec<UsageSyncWatermark>,
) {
    let mut seen_msg_ids = HashSet::new();
    scan_opencode_db_inner(
        instance_id,
        db_path,
        watermarks,
        now_ms,
        &mut seen_msg_ids,
        out_records,
        out_watermarks,
    );
}

#[derive(Debug, Clone)]
struct OpenCodeForkInfo {
    parent: String,
    last_copied_seq: i64,
    created_ms: i64,
}

fn resolve_opencode_fork_origin(
    forks: &HashMap<String, OpenCodeForkInfo>,
    session_id: &str,
    seq: i64,
    created_ms: i64,
) -> String {
    let mut visited: HashSet<&str> = HashSet::new();
    let mut current = session_id;
    while let Some(fork) = forks.get(current) {
        if seq > fork.last_copied_seq || created_ms >= fork.created_ms || !visited.insert(current) {
            break;
        }
        current = fork.parent.as_str();
    }
    format!("{current}:{seq}")
}

#[allow(clippy::too_many_arguments)]
fn parse_opencode_message_json(
    instance_id: &str,
    message_id: &str,
    session_id: Option<&str>,
    data_source: &str,
    data_json: &str,
    fallback_ts_ms: Option<i64>,
    now_ms: i64,
) -> OpenCodeParsedMessage {
    let Ok(val) = serde_json::from_str::<Value>(data_json) else {
        return OpenCodeParsedMessage::Skip;
    };
    // OpenCode v1 stores `role: "assistant"`; v2 `session_message` omits `role` and encodes it
    // in the SQL `type` column (`assistant` / `compaction`).
    if let Some(role) = val.get("role").and_then(Value::as_str)
        && role != "assistant"
    {
        return OpenCodeParsedMessage::Skip;
    }
    let Some(tokens) = val.get("tokens").and_then(Value::as_object) else {
        return OpenCodeParsedMessage::Skip;
    };
    let time_obj = val.get("time").and_then(Value::as_object);
    if time_obj.and_then(|t| t.get("completed")).is_none() {
        return OpenCodeParsedMessage::Incomplete;
    }

    let input = tokens.get("input").and_then(Value::as_u64).unwrap_or(0);
    let output = tokens.get("output").and_then(Value::as_u64).unwrap_or(0);
    let reasoning = tokens.get("reasoning").and_then(Value::as_u64).unwrap_or(0);
    let cache_obj = tokens.get("cache").and_then(Value::as_object);
    let cache_read = cache_obj
        .and_then(|c| c.get("read"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = cache_obj
        .and_then(|c| c.get("write"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let output_total = output.saturating_add(reasoning);
    if input == 0 && output_total == 0 && cache_read == 0 && cache_write == 0 {
        return OpenCodeParsedMessage::Skip;
    }

    let model_obj = val.get("model").and_then(Value::as_object);
    let model_id = model_obj
        .and_then(|m| m.get("id").or_else(|| m.get("modelID")))
        .or_else(|| val.get("modelID"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_owned();
    let provider_id = model_obj
        .and_then(|m| m.get("providerID"))
        .or_else(|| val.get("providerID"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");

    let is_gateway_free =
        matches!(provider_id, "opencode" | "opencode-go") && model_id.ends_with("-free");
    let raw_cost = val
        .get("cost")
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c > 0.0);
    let costs = resolve_cost_channels(
        raw_cost,
        is_gateway_free,
        &model_id,
        input,
        output_total,
        cache_read,
        cache_write,
    );

    let created_ms = time_obj
        .and_then(|t| t.get("created"))
        .and_then(Value::as_i64)
        .filter(|t| *t > 0);
    let completed_ms = time_obj
        .and_then(|t| t.get("completed"))
        .and_then(Value::as_i64)
        .filter(|t| *t > 0);
    let first_tok_abs = time_obj
        .and_then(|t| t.get("firstToken"))
        .and_then(Value::as_i64)
        .filter(|t| *t > 0);
    let streamed_abs = time_obj
        .and_then(|t| t.get("streamed"))
        .and_then(Value::as_i64)
        .filter(|t| *t > 0);

    let latency_ms = created_ms.zip(completed_ms).and_then(|(c, done)| {
        let d = done.saturating_sub(c);
        (d > 0 && d < 1_800_000).then_some(d as u64)
    });
    let mut first_token_ms = created_ms.zip(first_tok_abs).and_then(|(c, ft)| {
        let d = ft.saturating_sub(c);
        (d > 0 && d < 600_000).then_some(d as u64)
    });
    if let (Some(ft), Some(lat)) = (first_token_ms, latency_ms)
        && ft > lat
    {
        first_token_ms = Some(lat);
    }
    let decode_ms = first_tok_abs.and_then(|ft| {
        streamed_abs
            .or(completed_ms)
            .and_then(|end| (end > ft).then_some((end - ft) as u64))
    });
    let output_tps = compute_output_tps(output_total, latency_ms, decode_ms);

    let ts_ms = created_ms
        .or_else(|| fallback_ts_ms.filter(|t| *t > 0))
        .unwrap_or(now_ms);
    let resolved_session = session_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            val.get("sessionID")
                .or_else(|| val.get("sessionId"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });

    OpenCodeParsedMessage::Record(Box::new(ExternalUsageRecord {
        record_key: format!("opencode:{instance_id}:{message_id}"),
        instance_id: instance_id.to_owned(),
        provider_kind: "opencode".to_owned(),
        model_id,
        input_tokens: input,
        output_tokens: output_total,
        cached_input_tokens: cache_read,
        cache_creation_tokens: cache_write,
        reasoning_tokens: reasoning.min(output_total),
        cost_usd: costs.total,
        input_cost_usd: costs.input,
        output_cost_usd: costs.output,
        cache_read_cost_usd: costs.cache_read,
        cache_creation_cost_usd: costs.cache_creation,
        latency_ms,
        first_token_ms,
        output_tps,
        session_id: resolved_session,
        data_source: Some(data_source.to_owned()),
        created_at_ms: ts_ms,
    }))
}

enum OpenCodeParsedMessage {
    Record(Box<ExternalUsageRecord>),
    Incomplete,
    Skip,
}

fn scan_opencode_db_inner(
    instance_id: &str,
    db_path: &Path,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
    seen_msg_ids: &mut HashSet<String>,
    out_records: &mut Vec<ExternalUsageRecord>,
    out_watermarks: &mut Vec<UsageSyncWatermark>,
) -> bool {
    let Ok(meta) = fs::metadata(db_path) else {
        return false;
    };
    let mut file_mtime_ns = meta.modified().map(system_time_to_nanos).unwrap_or(0);

    let mut wal_os = db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    if let Ok(wal_meta) = fs::metadata(PathBuf::from(wal_os))
        && let Ok(wal_mod) = wal_meta.modified()
    {
        file_mtime_ns = file_mtime_ns.max(system_time_to_nanos(wal_mod));
    }

    let db_sync_key = format!("opencode_db:{instance_id}:{}", db_path.display());
    if let Some((prev_mtime, _)) = watermarks.get(&db_sync_key)
        && file_mtime_ns <= *prev_mtime
    {
        return true;
    }

    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = rusqlite::Connection::open_with_flags(db_path, flags) else {
        return false;
    };
    drop(conn.busy_timeout(Duration::from_millis(100)));

    let Ok(tables) = read_table_names(&conn) else {
        return false;
    };
    let mut complete = true;
    let mut any_incomplete = false;

    // 1. OpenCode v2 (`session_v2` + `session_message`) — primary source in modern OpenCode.
    if tables.contains("session_message") {
        let mut forks: HashMap<String, OpenCodeForkInfo> = HashMap::new();
        if tables.contains("session_v2")
            && let Ok(mut fork_stmt) = conn.prepare(
                "SELECT fork.id, fork.fork_session_id, fork.time_created,
                        (SELECT MAX(copied.seq) FROM session_message AS copied
                         WHERE copied.session_id = fork.fork_session_id
                           AND CASE json_extract(fork.fork_boundary, '$.type')
                             WHEN 'through' THEN copied.seq <= boundary.seq
                             WHEN 'before' THEN copied.seq < boundary.seq
                           END) AS last_copied_seq
                 FROM session_v2 AS fork
                 JOIN session_message AS boundary
                   ON boundary.session_id = fork.fork_session_id
                  AND boundary.id = json_extract(fork.fork_boundary, '$.messageID')
                 WHERE fork.fork_session_id IS NOT NULL AND json_valid(fork.fork_boundary)",
            )
            && let Ok(rows) = fork_stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            })
        {
            for (id, parent, created_ms, last_copied_seq) in rows.flatten() {
                if let Some(seq) = last_copied_seq {
                    forks.insert(
                        id,
                        OpenCodeForkInfo {
                            parent,
                            last_copied_seq: seq,
                            created_ms,
                        },
                    );
                }
            }
        }

        let sessions_v2: Vec<(String, i64)> = if tables.contains("session_v2") {
            conn.prepare(
                "SELECT s.id,
                        MAX(s.time_updated, COALESCE(MAX(m.time_updated), s.time_updated)) AS wm
                 FROM session_v2 s
                 LEFT JOIN session_message m ON m.session_id = s.id
                 GROUP BY s.id
                 ORDER BY wm",
            )
            .and_then(|mut s| {
                let rows =
                    s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
                rows.collect::<Result<Vec<_>, _>>()
            })
            .unwrap_or_else(|_| {
                complete = false;
                Vec::new()
            })
        } else {
            conn.prepare(
                "SELECT session_id, MAX(time_updated) AS wm
                 FROM session_message
                 GROUP BY session_id
                 ORDER BY wm",
            )
            .and_then(|mut s| {
                let rows =
                    s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
                rows.collect::<Result<Vec<_>, _>>()
            })
            .unwrap_or_else(|_| {
                complete = false;
                Vec::new()
            })
        };

        let mut seen_fork_origins: HashSet<String> = HashSet::new();
        if let Ok(mut msg_stmt) = conn.prepare(
            "SELECT id, time_created, seq, data
             FROM session_message
             WHERE session_id = ?1 AND type IN ('assistant', 'compaction')
             ORDER BY seq, time_created",
        ) {
            for (session_id, session_wm) in sessions_v2 {
                let sess_key = format!("{db_sync_key}:v2:{session_id}");
                if let Some((prev_wm, _)) = watermarks.get(&sess_key)
                    && session_wm <= *prev_wm
                {
                    continue;
                }
                let Ok(rows) = msg_stmt.query_map([&session_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                }) else {
                    complete = false;
                    continue;
                };

                let mut session_has_incomplete = false;
                for record in rows {
                    let Ok((message_id, time_created, seq, data_json)) = record else {
                        complete = false;
                        session_has_incomplete = true;
                        continue;
                    };
                    if !forks.is_empty() {
                        let origin =
                            resolve_opencode_fork_origin(&forks, &session_id, seq, time_created);
                        if !seen_fork_origins.insert(origin) {
                            continue;
                        }
                    }
                    match parse_opencode_message_json(
                        instance_id,
                        &message_id,
                        Some(&session_id),
                        "opencode_v2",
                        &data_json,
                        Some(time_created),
                        now_ms,
                    ) {
                        OpenCodeParsedMessage::Record(rec) => {
                            if seen_msg_ids.insert(message_id) {
                                out_records.push(*rec);
                            }
                        }
                        OpenCodeParsedMessage::Incomplete => {
                            session_has_incomplete = true;
                            any_incomplete = true;
                        }
                        OpenCodeParsedMessage::Skip => {}
                    }
                }

                if !session_has_incomplete {
                    out_watermarks.push(UsageSyncWatermark {
                        sync_key: sess_key,
                        last_mtime_ns: session_wm,
                        last_offset: 0,
                        updated_at_ms: now_ms,
                    });
                }
            }
        } else {
            complete = false;
        }
    }

    // 2. OpenCode v1 (`session` + `message`) — legacy tables (deduped via `seen_msg_ids`).
    if tables.contains("message") && tables.contains("session") {
        let sessions_v1: Vec<(String, i64)> = conn
            .prepare(
                "SELECT s.id,
                        MAX(s.time_updated, COALESCE(MAX(m.time_updated), s.time_updated)) AS wm
                 FROM session s
                 LEFT JOIN message m ON m.session_id = s.id
                 GROUP BY s.id
                 ORDER BY wm",
            )
            .and_then(|mut s| {
                let rows =
                    s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
                rows.collect::<Result<Vec<_>, _>>()
            })
            .unwrap_or_else(|_| {
                complete = false;
                Vec::new()
            });

        if let Ok(mut msg_stmt) = conn.prepare(
            "SELECT id, time_created, data FROM message WHERE session_id = ?1 ORDER BY time_created",
        ) {
            for (session_id, session_wm) in sessions_v1 {
                let sess_key = format!("{db_sync_key}:{session_id}");
                if let Some((prev_wm, _)) = watermarks.get(&sess_key)
                    && session_wm <= *prev_wm
                {
                    continue;
                }
                let Ok(rows) = msg_stmt.query_map([&session_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                }) else {
                    complete=false;
                    continue;
                };

                let mut session_has_incomplete = false;
                for record in rows {
                    let Ok((message_id, time_created, data_json))=record else {complete=false;session_has_incomplete=true;continue;};
                    if seen_msg_ids.contains(&message_id) {
                        continue;
                    }
                    match parse_opencode_message_json(
                        instance_id,
                        &message_id,
                        Some(&session_id),
                        "opencode_v1",
                        &data_json,
                        Some(time_created),
                        now_ms,
                    ) {
                        OpenCodeParsedMessage::Record(rec) => {
                            if seen_msg_ids.insert(message_id) {
                                out_records.push(*rec);
                            }
                        }
                        OpenCodeParsedMessage::Incomplete => {
                            session_has_incomplete = true;
                            any_incomplete = true;
                        }
                        OpenCodeParsedMessage::Skip => {}
                    }
                }

                if !session_has_incomplete {
                    out_watermarks.push(UsageSyncWatermark {
                        sync_key: sess_key,
                        last_mtime_ns: session_wm,
                        last_offset: 0,
                        updated_at_ms: now_ms,
                    });
                }
            }
        } else {complete=false;}
    }

    if complete && !any_incomplete {
        out_watermarks.push(UsageSyncWatermark {
            sync_key: db_sync_key,
            last_mtime_ns: file_mtime_ns,
            last_offset: 0,
            updated_at_ms: now_ms,
        });
    }
    complete
}

fn read_table_names(conn: &rusqlite::Connection) -> rusqlite::Result<HashSet<String>> {
    conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect()
}

fn scan_opencode_legacy_json_dir(
    instance_id: &str,
    dir: &Path,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
    seen_msg_ids: &mut HashSet<String>,
    out_records: &mut Vec<ExternalUsageRecord>,
    out_watermarks: &mut Vec<UsageSyncWatermark>,
) -> bool {
    let mut files = Vec::new();
    let mut complete = collect_files_by_predicate(
        dir,
        0,
        &|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        },
        &mut files,
    );

    for (mtime, path) in files {
        let Some(msg_id) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else {
            continue;
        };
        if seen_msg_ids.contains(&msg_id) {
            continue;
        }
        let mtime_ns = system_time_to_nanos(mtime);
        let sync_key = format!("opencode_json:{instance_id}:{}", path.display());
        if let Some((prev_mtime, _)) = watermarks.get(&sync_key)
            && mtime_ns <= *prev_mtime
        {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            complete = false;
            continue;
        };
        let fallback_ms = (mtime_ns > 0).then_some(mtime_ns / 1_000_000);
        let parent_sid = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str());
        match parse_opencode_message_json(
            instance_id,
            &msg_id,
            parent_sid,
            "opencode_json",
            &raw,
            fallback_ms,
            now_ms,
        ) {
            OpenCodeParsedMessage::Record(rec) => {
                if seen_msg_ids.insert(msg_id) {
                    out_records.push(*rec);
                }
                out_watermarks.push(UsageSyncWatermark {
                    sync_key,
                    last_mtime_ns: mtime_ns,
                    last_offset: 0,
                    updated_at_ms: now_ms,
                });
            }
            OpenCodeParsedMessage::Skip => {
                out_watermarks.push(UsageSyncWatermark {
                    sync_key,
                    last_mtime_ns: mtime_ns,
                    last_offset: 0,
                    updated_at_ms: now_ms,
                });
            }
            OpenCodeParsedMessage::Incomplete => {}
        }
    }
    complete
}

/// Scans `<codex_dir>/sessions/**/*.{jsonl,jsonl.zst}` and
/// `<codex_dir>/archived_sessions/**/*.{jsonl,jsonl.zst}` incrementally by file `mtime_ns`.
pub fn scan_codex_dir_incremental(
    instance_id: &str,
    codex_dir: &Path,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
    out_records: &mut Vec<ExternalUsageRecord>,
    out_watermarks: &mut Vec<UsageSyncWatermark>,
) {
    let _ = scan_codex_dir_with_budget(
        instance_id,
        codex_dir,
        watermarks,
        now_ms,
        u64::MAX,
        out_records,
        out_watermarks,
    );
}

/// Distinguish deferred historical archives from files that failed to decode.
fn scan_codex_dir_with_budget(
    instance_id: &str,
    codex_dir: &Path,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
    older_zst_budget_bytes: u64,
    out_records: &mut Vec<ExternalUsageRecord>,
    out_watermarks: &mut Vec<UsageSyncWatermark>,
) -> ScanProgress {
    let mut files = Vec::new();
    let mut progress = ScanProgress::default();
    for dir in ["sessions", "archived_sessions"] {
        progress.incomplete |= !collect_jsonl_files(&codex_dir.join(dir), 0, true, &mut files);
    }
    if files.is_empty() {
        return progress;
    }

    // Filter to unsynced / modified files FIRST so previously watermarked sessions never crowd
    // out older archives or newly discovered files.
    let mut unsynced: Vec<(i64, bool, u64, PathBuf, String)> = Vec::new();
    for (mtime, path) in files {
        let mtime_ns = system_time_to_nanos(mtime);
        let sync_key = format!("codex:{instance_id}:{}", path.display());
        if let Some((prev_mtime, _)) = watermarks.get(&sync_key)
            && mtime_ns <= *prev_mtime
        {
            continue;
        }
        let is_zst = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".jsonl.zst"));
        let file_size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        unsynced.push((mtime_ns, is_zst, file_size, path, sync_key));
    }

    // Scan newest files first.
    unsynced.sort_by_key(|item| std::cmp::Reverse(item.0));

    let recent_cutoff_ns = now_ms
        .saturating_sub(CODEX_RECENT_ZST_WINDOW_MS)
        .saturating_mul(1_000_000);
    let mut older_zst_bytes_used = 0u64;
    let mut batch: Vec<(i64, bool, PathBuf, String)> = Vec::new();

    for (mtime_ns, is_zst, file_size, path, sync_key) in unsynced {
        let is_old_zst = is_zst && mtime_ns < recent_cutoff_ns;
        if is_old_zst && older_zst_budget_bytes < u64::MAX {
            if older_zst_budget_bytes == 0 || older_zst_bytes_used >= older_zst_budget_bytes {
                progress.more_archives = true;
                continue;
            }
            older_zst_bytes_used = older_zst_bytes_used.saturating_add(file_size.max(1));
        }
        batch.push((mtime_ns, is_zst, path, sync_key));
    }

    if !batch.is_empty() {
        let expected = out_watermarks.len() + batch.len();
        let worker_count = batch.len().clamp(1, SCAN_WORKER_THREADS);
        let cursor = AtomicUsize::new(0);
        let results: Vec<(Vec<ExternalUsageRecord>, Vec<UsageSyncWatermark>)> =
            std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(worker_count);
                for _ in 0..worker_count {
                    handles.push(s.spawn(|| {
                        let finders = CodexLineFinders::new();
                        let mut line_buf: Vec<u8> = Vec::with_capacity(64 * 1024);
                        let mut local_records = Vec::new();
                        let mut local_watermarks = Vec::new();
                        loop {
                            let idx = cursor.fetch_add(1, Ordering::Relaxed);
                            let Some((mtime_ns, is_zst, path, sync_key)) = batch.get(idx) else {
                                break;
                            };
                            let Ok(file) = File::open(path) else {
                                continue;
                            };
                            let mut reader: Box<dyn BufRead> = if *is_zst {
                                let Ok(dec) = zstd::stream::read::Decoder::new(file) else {
                                    continue;
                                };
                                Box::new(BufReader::with_capacity(64 * 1024, dec))
                            } else {
                                Box::new(BufReader::with_capacity(64 * 1024, file))
                            };
                            let start = local_records.len();
                            if parse_codex_stream(
                                instance_id,
                                path,
                                *is_zst,
                                &mut *reader,
                                &finders,
                                &mut line_buf,
                                now_ms,
                                &mut local_records,
                            )
                            .is_err()
                            {
                                // A decoder may yield valid lines before discovering
                                // a truncated frame. Retry the whole file next pass.
                                local_records.truncate(start);
                                continue;
                            }
                            local_watermarks.push(UsageSyncWatermark {
                                sync_key: sync_key.clone(),
                                last_mtime_ns: *mtime_ns,
                                last_offset: 0,
                                updated_at_ms: now_ms,
                            });
                        }
                        (local_records, local_watermarks)
                    }));
                }
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });

        for (recs, wms) in results {
            out_records.extend(recs);
            out_watermarks.extend(wms);
        }
        progress.incomplete |= out_watermarks.len() != expected;
    }

    progress
}

struct CodexLineFinders {
    token_usage_record: memchr::memmem::Finder<'static>,
    token_count: memchr::memmem::Finder<'static>,
    turn_context: memchr::memmem::Finder<'static>,
    session_meta: memchr::memmem::Finder<'static>,
    response_item: memchr::memmem::Finder<'static>,
    user_message: memchr::memmem::Finder<'static>,
    fn_call_out: memchr::memmem::Finder<'static>,
    custom_tool_out: memchr::memmem::Finder<'static>,
    role_user: memchr::memmem::Finder<'static>,
    type_reasoning: memchr::memmem::Finder<'static>,
    type_fn_call: memchr::memmem::Finder<'static>,
    type_custom_tool: memchr::memmem::Finder<'static>,
    role_assistant: memchr::memmem::Finder<'static>,
    timestamp: memchr::memmem::Finder<'static>,
}

impl CodexLineFinders {
    fn new() -> Self {
        Self {
            token_usage_record: memchr::memmem::Finder::new(b"\"token_usage_record\""),
            token_count: memchr::memmem::Finder::new(b"\"token_count\""),
            turn_context: memchr::memmem::Finder::new(b"\"turn_context\""),
            session_meta: memchr::memmem::Finder::new(b"\"session_meta\""),
            response_item: memchr::memmem::Finder::new(b"\"response_item\""),
            user_message: memchr::memmem::Finder::new(b"\"user_message\""),
            fn_call_out: memchr::memmem::Finder::new(b"\"function_call_output\""),
            custom_tool_out: memchr::memmem::Finder::new(b"\"custom_tool_call_output\""),
            role_user: memchr::memmem::Finder::new(b"\"role\":\"user\""),
            type_reasoning: memchr::memmem::Finder::new(b"\"type\":\"reasoning\""),
            type_fn_call: memchr::memmem::Finder::new(b"\"type\":\"function_call\""),
            type_custom_tool: memchr::memmem::Finder::new(b"\"type\":\"custom_tool_call\""),
            role_assistant: memchr::memmem::Finder::new(b"\"role\":\"assistant\""),
            timestamp: memchr::memmem::Finder::new(b"\"timestamp\""),
        }
    }

    #[inline]
    fn matches_usage_or_meta(&self, line: &[u8]) -> bool {
        self.token_usage_record.find(line).is_some()
            || self.token_count.find(line).is_some()
            || self.turn_context.find(line).is_some()
            || self.session_meta.find(line).is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CodexTokenTuple {
    input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
    reasoning: u64,
}

fn parse_codex_token_tuple(obj: &serde_json::Map<String, Value>) -> CodexTokenTuple {
    CodexTokenTuple {
        input: obj.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_read: obj
            .get("cached_input_tokens")
            .or_else(|| obj.get("cache_read_input_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cache_write: obj
            .get("cache_write_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        output: obj
            .get("output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        reasoning: obj
            .get("reasoning_output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    }
}

fn is_codex_forked_meta(payload: &serde_json::Map<String, Value>) -> bool {
    if payload
        .get("forked_from_id")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        return true;
    }
    payload
        .get("source")
        .and_then(|s| s.get("subagent"))
        .and_then(|s| s.get("thread_spawn"))
        .and_then(|s| s.get("parent_thread_id"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
}

#[allow(clippy::too_many_arguments)]
fn parse_codex_stream(
    instance_id: &str,
    path: &Path,
    is_zst: bool,
    reader: &mut dyn BufRead,
    finders: &CodexLineFinders,
    line_buf: &mut Vec<u8>,
    now_ms: i64,
    out_records: &mut Vec<ExternalUsageRecord>,
) -> std::io::Result<()> {
    let fallback_sid = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(|n| {
            n.strip_suffix(".jsonl.zst")
                .or_else(|| n.strip_suffix(".jsonl"))
                .unwrap_or(n)
        })
        .unwrap_or("session")
        .to_owned();

    let data_source = if is_zst { "codex_zst" } else { "codex_jsonl" };
    let mut session_id = fallback_sid;
    let mut current_model = "gpt-5".to_owned();
    let mut prev_total: Option<CodexTokenTuple> = None;
    let mut event_idx = 0u32;
    let mut saw_session_meta = false;
    let mut request_ledger_active = false;
    let mut suppressing_fork_copies = false;
    let mut fork_copy_anchor_ms = 0i64;
    let mut req_start_ts: Option<i64> = None;
    let mut first_out_ts: Option<i64> = None;

    loop {
        line_buf.clear();
        let read_n = reader.read_until(b'\n', line_buf)?;
        if read_n == 0 {
            break;
        }

        // Fast SIMD path for timing-only lines (`response_item`, `user_message`) without full JSON decode.
        if !finders.matches_usage_or_meta(line_buf) {
            let head = &line_buf[..line_buf.len().min(320)];
            if finders.user_message.find(head).is_some() {
                if let Some(ts) = extract_json_timestamp_ms_fast(line_buf, &finders.timestamp) {
                    req_start_ts = Some(ts);
                    first_out_ts = None;
                }
            } else if finders.response_item.find(head).is_some()
                || (line_buf.len() <= 2048 && finders.response_item.find(line_buf).is_some())
            {
                let scan = if line_buf.len() <= 2048 {
                    &line_buf[..]
                } else {
                    head
                };
                if finders.fn_call_out.find(scan).is_some()
                    || finders.custom_tool_out.find(scan).is_some()
                    || finders.role_user.find(scan).is_some()
                {
                    if let Some(ts) = extract_json_timestamp_ms_fast(line_buf, &finders.timestamp) {
                        req_start_ts = Some(ts);
                        first_out_ts = None;
                    }
                } else if req_start_ts.is_some()
                    && first_out_ts.is_none()
                    && (finders.type_reasoning.find(scan).is_some()
                        || finders.type_fn_call.find(scan).is_some()
                        || finders.type_custom_tool.find(scan).is_some()
                        || finders.role_assistant.find(scan).is_some())
                    && let Some(ts) = extract_json_timestamp_ms_fast(line_buf, &finders.timestamp)
                {
                    first_out_ts = Some(ts);
                }
            }
            continue;
        }

        let Ok(line_str) = std::str::from_utf8(line_buf) else {
            continue;
        };
        let trimmed = line_str.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let entry_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = val.get("payload").and_then(Value::as_object);

        match entry_type {
            "session_meta" if !saw_session_meta => {
                saw_session_meta = true;
                if let Some(p) = payload {
                    if let Some(sid) = p
                        .get("id")
                        .or_else(|| p.get("session_id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        session_id = sid.to_owned();
                    }
                    if is_codex_forked_meta(p)
                        && let Some(ts) = val.get("timestamp").and_then(parse_timestamp_ms_value)
                    {
                        suppressing_fork_copies = true;
                        fork_copy_anchor_ms = ts;
                    }
                }
            }
            "turn_context" => {
                request_ledger_active = false;
                if let Some(ts) = val.get("timestamp").and_then(parse_timestamp_ms_value) {
                    req_start_ts = Some(ts);
                    first_out_ts = None;
                }
                if let Some(m) = payload
                    .and_then(|p| p.get("model"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    current_model = normalize_codex_model(m);
                }
            }
            "token_usage_record" => {
                let Some(p) = payload else { continue };
                let Some(usage_obj) = p.get("usage").and_then(Value::as_object) else {
                    continue;
                };
                let ts_ms = val
                    .get("timestamp")
                    .and_then(parse_timestamp_ms_value)
                    .unwrap_or(now_ms);
                if suppressing_fork_copies {
                    if ts_ms.saturating_sub(fork_copy_anchor_ms) < CODEX_FORK_COPY_MAX_GAP_MS {
                        fork_copy_anchor_ms = ts_ms;
                        continue;
                    }
                    suppressing_fork_copies = false;
                }

                let response_id = p
                    .get("response_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let Some(resp_id) = response_id else {
                    // Unidentified records are reconciled by the subsequent `token_count` event.
                    request_ledger_active = false;
                    continue;
                };

                request_ledger_active = true;
                let u = parse_codex_token_tuple(usage_obj);
                let fresh_in = u
                    .input
                    .saturating_sub(u.cache_read)
                    .saturating_sub(u.cache_write);
                if fresh_in == 0 && u.cache_read == 0 && u.cache_write == 0 && u.output == 0 {
                    continue;
                }
                let latency_ms = req_start_ts.and_then(|t0| {
                    let d = ts_ms.saturating_sub(t0);
                    (d > 0 && d < 600_000).then_some(d as u64)
                });
                let first_token_ms = req_start_ts.zip(first_out_ts).and_then(|(t0, ft)| {
                    let d = ft.saturating_sub(t0);
                    (d > 0 && latency_ms.is_none_or(|l| (d as u64) <= l)).then_some(d as u64)
                });
                // Codex emits `reasoning` items after the reasoning block finishes, so use full
                // turn latency as the denominator for realistic effective throughput.
                let output_tps = compute_output_tps(u.output, latency_ms, None);
                req_start_ts = Some(ts_ms);
                first_out_ts = None;

                let costs = resolve_cost_channels(
                    None,
                    false,
                    &current_model,
                    fresh_in,
                    u.output,
                    u.cache_read,
                    u.cache_write,
                );
                out_records.push(ExternalUsageRecord {
                    record_key: format!("codex:{instance_id}:resp:{resp_id}"),
                    instance_id: instance_id.to_owned(),
                    provider_kind: "codex".to_owned(),
                    model_id: current_model.clone(),
                    input_tokens: fresh_in,
                    output_tokens: u.output,
                    cached_input_tokens: u.cache_read,
                    cache_creation_tokens: u.cache_write,
                    reasoning_tokens: u.reasoning.min(u.output),
                    cost_usd: costs.total,
                    input_cost_usd: costs.input,
                    output_cost_usd: costs.output,
                    cache_read_cost_usd: costs.cache_read,
                    cache_creation_cost_usd: costs.cache_creation,
                    latency_ms,
                    first_token_ms,
                    output_tps,
                    session_id: Some(session_id.clone()),
                    data_source: Some(data_source.to_owned()),
                    created_at_ms: ts_ms,
                });
            }
            "event_msg" => {
                let Some(p) = payload else { continue };
                if p.get("type").and_then(Value::as_str) != Some("token_count") {
                    continue;
                }
                let Some(info) = p.get("info").and_then(Value::as_object) else {
                    continue;
                };
                let cur_total = info
                    .get("total_token_usage")
                    .and_then(Value::as_object)
                    .map(parse_codex_token_tuple);
                let last_usage = info
                    .get("last_token_usage")
                    .and_then(Value::as_object)
                    .map(parse_codex_token_tuple);
                if cur_total.is_none() && last_usage.is_none() {
                    continue;
                }

                let ts_ms = val
                    .get("timestamp")
                    .and_then(parse_timestamp_ms_value)
                    .unwrap_or(now_ms);
                if suppressing_fork_copies {
                    if ts_ms.saturating_sub(fork_copy_anchor_ms) < CODEX_FORK_COPY_MAX_GAP_MS {
                        fork_copy_anchor_ms = ts_ms;
                        if let Some(ct) = cur_total {
                            prev_total = Some(ct);
                        }
                        continue;
                    }
                    suppressing_fork_copies = false;
                }

                if request_ledger_active {
                    if let Some(ct) = cur_total {
                        prev_total = Some(ct);
                    }
                    continue;
                }

                // Deduplicate identical cumulative snapshots.
                if let (Some(ct), Some(pt)) = (cur_total, prev_total)
                    && ct == pt
                {
                    continue;
                }

                // Prefer `last_token_usage` when available so resumed/forked sessions with a
                // pre-existing cumulative baseline never inflate the first turn delta.
                let delta = if let Some(lu) = last_usage {
                    lu
                } else if let Some(ct) = cur_total {
                    match prev_total {
                        None => ct,
                        Some(pt) => CodexTokenTuple {
                            input: ct.input.saturating_sub(pt.input),
                            cache_read: ct.cache_read.saturating_sub(pt.cache_read),
                            cache_write: ct.cache_write.saturating_sub(pt.cache_write),
                            output: ct.output.saturating_sub(pt.output),
                            reasoning: ct.reasoning.saturating_sub(pt.reasoning),
                        },
                    }
                } else {
                    continue;
                };

                if let Some(ct) = cur_total {
                    prev_total = Some(ct);
                }

                let fresh_in = delta
                    .input
                    .saturating_sub(delta.cache_read)
                    .saturating_sub(delta.cache_write);
                if fresh_in == 0
                    && delta.cache_read == 0
                    && delta.cache_write == 0
                    && delta.output == 0
                {
                    continue;
                }

                let latency_ms = req_start_ts.and_then(|t0| {
                    let d = ts_ms.saturating_sub(t0);
                    (d > 0 && d < 600_000).then_some(d as u64)
                });
                let first_token_ms = req_start_ts.zip(first_out_ts).and_then(|(t0, ft)| {
                    let d = ft.saturating_sub(t0);
                    (d > 0 && latency_ms.is_none_or(|l| (d as u64) <= l)).then_some(d as u64)
                });
                let output_tps = compute_output_tps(delta.output, latency_ms, None);
                req_start_ts = Some(ts_ms);
                first_out_ts = None;

                event_idx += 1;
                let costs = resolve_cost_channels(
                    None,
                    false,
                    &current_model,
                    fresh_in,
                    delta.output,
                    delta.cache_read,
                    delta.cache_write,
                );
                out_records.push(ExternalUsageRecord {
                    record_key: format!("codex:{instance_id}:{session_id}:{event_idx}"),
                    instance_id: instance_id.to_owned(),
                    provider_kind: "codex".to_owned(),
                    model_id: current_model.clone(),
                    input_tokens: fresh_in,
                    output_tokens: delta.output,
                    cached_input_tokens: delta.cache_read,
                    cache_creation_tokens: delta.cache_write,
                    reasoning_tokens: delta.reasoning.min(delta.output),
                    cost_usd: costs.total,
                    input_cost_usd: costs.input,
                    output_cost_usd: costs.output,
                    cache_read_cost_usd: costs.cache_read,
                    cache_creation_cost_usd: costs.cache_creation,
                    latency_ms,
                    first_token_ms,
                    output_tps,
                    session_id: Some(session_id.clone()),
                    data_source: Some(data_source.to_owned()),
                    created_at_ms: ts_ms,
                });
            }
            _ => {}
        }
    }
    Ok(())
}

/// Resolves Antigravity `conversations/` directories for a target instance.
///
/// Always includes the instance's own isolated `GEMINI_HOME` / `config_dir` subdirectories when
/// configured, AND attributes native `~/.gemini/{antigravity,antigravity-cli,antigravity-acp,
/// antigravity-ide,antigravity-backup}/conversations` (+ `~/.config/antigravity`) once to either
/// an un-isolated instance or (when all Antigravity instances have isolated OAuth directories —
/// including when `build_usage_probe_target` auto-injects `GEMINI_HOME = config_dir`) the
/// canonical default `antigravity-acp` slot.
fn resolve_antigravity_conversation_dirs(
    target: &UsageSyncTarget,
    roots: &UsageSyncRoots,
    has_unisolated_antigravity: bool,
) -> Vec<PathBuf> {
    let mut gemini_roots: Vec<PathBuf> = Vec::new();
    let custom_gemini = target
        .env
        .get("GEMINI_HOME")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    if let Some(ref gh) = custom_gemini {
        gemini_roots.push(gh.clone());
    }
    if let Some(cfg) = target.config_dir.as_ref()
        && !gemini_roots.iter().any(|r| r == cfg)
    {
        gemini_roots.push(cfg.clone());
    }

    let should_include_native = (custom_gemini.is_none() && target.config_dir.is_none())
        || (target.is_default_slot && !has_unisolated_antigravity);
    if should_include_native
        && let Some(native) = roots.gemini_native_dir.as_ref()
        && !gemini_roots.iter().any(|r| r == native)
    {
        gemini_roots.push(native.clone());
        // Only probe `~/.config/antigravity` when scanning the real home `.gemini` root so
        // offline tests using temporary `gemini_native_dir` roots stay hermetically isolated.
        if let Some(home) = default_home_dir()
            && canonical_or_self(native) == canonical_or_self(&home.join(".gemini"))
        {
            let xdg_agy = home.join(".config").join("antigravity");
            if xdg_agy.is_dir() && !gemini_roots.iter().any(|r| r == &xdg_agy) {
                gemini_roots.push(xdg_agy);
            }
        }
    }

    let mut conv_dirs = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for root in gemini_roots {
        for sub in [
            "antigravity",
            "antigravity-cli",
            "antigravity-acp",
            "antigravity-ide",
            "antigravity-backup",
        ] {
            let candidate = root.join(sub).join("conversations");
            if candidate.is_dir() && seen.insert(canonical_or_self(&candidate)) {
                conv_dirs.push(candidate);
            }
        }
        let direct = root.join("conversations");
        if direct.is_dir() && seen.insert(canonical_or_self(&direct)) {
            conv_dirs.push(direct);
        }
    }
    conv_dirs
}

enum PbVal<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

fn pb_read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() && shift < 64 {
        let b = buf[*pos];
        *pos += 1;
        val |= u64::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
    }
    None
}

fn pb_decode_fields(buf: &[u8]) -> Vec<(u32, PbVal<'_>)> {
    let mut pos = 0usize;
    let mut out = Vec::new();
    while pos < buf.len() {
        let Some(key) = pb_read_varint(buf, &mut pos) else {
            break;
        };
        let field = (key >> 3) as u32;
        let wire = (key & 0x7) as u8;
        match wire {
            0 => {
                let Some(v) = pb_read_varint(buf, &mut pos) else {
                    break;
                };
                out.push((field, PbVal::Varint(v)));
            }
            1 => {
                if pos.saturating_add(8) > buf.len() {
                    break;
                }
                pos += 8;
            }
            2 => {
                let Some(len_u64) = pb_read_varint(buf, &mut pos) else {
                    break;
                };
                let Ok(len) = usize::try_from(len_u64) else {
                    break;
                };
                if len > buf.len().saturating_sub(pos) {
                    break;
                }
                let slice = &buf[pos..pos + len];
                pos += len;
                out.push((field, PbVal::Bytes(slice)));
            }
            5 => {
                if pos.saturating_add(4) > buf.len() {
                    break;
                }
                pos += 4;
            }
            _ => break,
        }
    }
    out
}

fn pb_extract_timestamp_ms(buf: &[u8]) -> Option<i64> {
    let mut secs = 0u64;
    let mut nanos = 0u64;
    for (f, val) in pb_decode_fields(buf) {
        if let PbVal::Varint(v) = val {
            if f == 1 {
                secs = v;
            } else if f == 2 {
                nanos = v;
            }
        }
    }
    if secs > 1_000_000_000 {
        i64::try_from(secs)
            .ok()
            .and_then(|s| s.checked_mul(1_000))
            .map(|ms| ms.saturating_add((nanos / 1_000_000) as i64))
    } else {
        None
    }
}

fn pb_extract_duration_ms(buf: &[u8]) -> Option<u64> {
    let mut secs = 0u64;
    let mut nanos = 0u64;
    let mut saw_any = false;
    for (f, val) in pb_decode_fields(buf) {
        if let PbVal::Varint(v) = val {
            if f == 1 {
                secs = v;
                saw_any = true;
            } else if f == 2 {
                nanos = v;
                saw_any = true;
            }
        }
    }
    if !saw_any {
        return None;
    }
    let ms = secs.saturating_mul(1_000).saturating_add(nanos / 1_000_000);
    (ms > 0 && ms < 1_800_000).then_some(ms)
}

fn antigravity_model_id_name(id: u64) -> Option<&'static str> {
    match id {
        246 => Some("gemini-2.5-pro"),
        312 => Some("gemini-2.5-flash"),
        313 | 329 => Some("gemini-2.5-flash-thinking"),
        330 => Some("gemini-2.5-flash-lite"),
        281 | 282 => Some("claude-sonnet-4"),
        290 | 291 => Some("claude-opus-4"),
        333 | 334 => Some("claude-sonnet-4-5"),
        340 | 341 => Some("claude-haiku-4-5"),
        342 => Some("gpt-oss-120b-medium"),
        1016 | 1036 | 1037 => Some("gemini-3.1-pro"),
        1018 | 1047 | 1084 => Some("gemini-3-flash-preview"),
        1020 => Some("gemini-3.5-flash-medium"),
        1021 => Some("gemini-3.1-flash-image"),
        1026 => Some("claude-opus-4-6"),
        1035 => Some("claude-sonnet-4-6"),
        1050 => Some("gemini-3.1-flash-lite"),
        1071 => Some("gemini-3.6-flash-high"),
        1072 => Some("gemini-3.6-flash-medium"),
        1073 => Some("gemini-3.6-flash-low"),
        1132 | 1133 => Some("gemini-3.5-flash-high"),
        1187 => Some("gemini-3.5-flash-extra-low"),
        1196 | 1266 => Some("gemini-3.6-flash"),
        1298 => Some("gemini-3.7-flash-high"),
        1299 => Some("gemini-3.7-flash-medium"),
        1300 => Some("gemini-3.7-flash-low"),
        1301 => Some("gemini-3.7-flash-tiered"),
        1318 => Some("gemini-3.8-flash-high"),
        1319 => Some("gemini-3.8-flash-medium"),
        1320 => Some("gemini-3.8-flash-low"),
        1322 => Some("gemini-3.8-flash-tiered"),
        1402 => Some("claude-opus-5-5"),
        1417..=1419 => Some("gemini-4-argon"),
        1427 | 1437 => Some("gemini-4-carbon"),
        1525..=1527 => Some("gemini-4-hydrogen"),
        1532 | 1533 => Some("gemini-4-neon"),
        1537 => Some("gemini-pro-orchestrator-neon"),
        1667 => Some("gemini-pro-orchestrator"),
        1669 => Some("gemini-4-hydrogen-orchestrator"),
        1681 => Some("gemini-pro-orchestrator-argon"),
        _ => None,
    }
}

fn normalize_antigravity_model_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // Preserve placeholder tokens as-is so `is_concrete_antigravity_model` rejects them cleanly.
    if trimmed.starts_with("MODEL_") || trimmed.starts_with("model_") {
        return trimmed.to_owned();
    }
    let lower = trimmed.to_ascii_lowercase();
    // Convert trailing `(High)` / `(xHigh)` / `(Low)` -> `-high` / `-xhigh` / `-low`.
    let with_effort = if let Some(open) = lower.rfind('(')
        && lower.ends_with(')')
    {
        let prefix = lower[..open].trim_end();
        let inside = lower[open + 1..lower.len() - 1].trim();
        if inside.is_empty() {
            prefix.to_owned()
        } else {
            format!("{prefix}-{inside}")
        }
    } else {
        lower
    };
    let slug: String = with_effort.split_whitespace().collect::<Vec<_>>().join("-");

    // Rewrite `claude-5.5-sonnet-high` -> `claude-sonnet-5-5-high`.
    if let Some(rest) = slug.strip_prefix("claude-") {
        let parts: Vec<&str> = rest.split('-').collect();
        if parts.len() >= 2
            && parts[0].chars().all(|c| c.is_ascii_digit() || c == '.')
            && matches!(parts[1], "sonnet" | "opus" | "haiku" | "fable" | "mythos")
        {
            let ver = parts[0].replace('.', "-");
            let mut rebuilt = format!("claude-{}-{ver}", parts[1]);
            for tail in &parts[2..] {
                rebuilt.push('-');
                rebuilt.push_str(tail);
            }
            return rebuilt;
        }
        return slug.replace('.', "-");
    }
    slug
}

fn is_concrete_antigravity_model(model: &str) -> bool {
    (model.starts_with("gemini-")
        || model.starts_with("claude-sonnet-")
        || model.starts_with("claude-opus-")
        || model.starts_with("claude-haiku-")
        || model.starts_with("claude-fable-")
        || model.starts_with("claude-mythos-")
        || model.starts_with("gpt-"))
        && !model.starts_with("gemini-3-flash-agent")
}

struct AgyUsageBlob {
    model_id_num: u64,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_create_tokens: u64,
    reasoning_tokens: u64,
    resp_id: Option<String>,
    dedup_id: Option<String>,
}

fn parse_agy_usage_blob(ub: &[u8]) -> AgyUsageBlob {
    let mut model_id_num = 0u64;
    let mut input_tokens = 0u64;
    let mut output_f3 = 0u64;
    let mut cache_create_tokens = 0u64;
    let mut cache_read_tokens = 0u64;
    let mut out_f9 = 0u64;
    let mut out_f10 = 0u64;
    let mut id_11: Option<String> = None;
    let mut id_12: Option<String> = None;
    let mut id_7: Option<String> = None;

    for (uf, uval) in pb_decode_fields(ub) {
        match (uf, uval) {
            (1, PbVal::Varint(v)) => model_id_num = v,
            (2, PbVal::Varint(v)) => input_tokens = v,
            (3, PbVal::Varint(v)) => output_f3 = v,
            (4, PbVal::Varint(v)) => cache_create_tokens = v,
            (5, PbVal::Varint(v)) => cache_read_tokens = v,
            (9, PbVal::Varint(v)) => out_f9 = v,
            (10, PbVal::Varint(v)) => out_f10 = v,
            (11, PbVal::Bytes(b)) => {
                if let Ok(s) = std::str::from_utf8(b)
                    && !s.is_empty()
                {
                    id_11 = Some(s.to_owned());
                }
            }
            (12, PbVal::Bytes(b)) => {
                if let Ok(s) = std::str::from_utf8(b)
                    && !s.is_empty()
                {
                    id_12 = Some(s.to_owned());
                }
            }
            (7, PbVal::Bytes(b)) => {
                if let Ok(s) = std::str::from_utf8(b)
                    && !s.is_empty()
                {
                    id_7 = Some(s.to_owned());
                }
            }
            _ => {}
        }
    }

    let output_tokens = output_f3.max(out_f9.saturating_add(out_f10));
    let reasoning_tokens = out_f9.min(output_tokens);
    let dedup_id = id_11
        .map(|s| format!("11:{s}"))
        .or_else(|| id_12.map(|s| format!("12:{s}")))
        .or_else(|| id_7.as_ref().map(|s| format!("7:{s}")));

    AgyUsageBlob {
        model_id_num,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_create_tokens,
        reasoning_tokens,
        resp_id: id_7,
        dedup_id,
    }
}

struct AgyCandidate {
    dedup_key: String,
    model_name: String,
    model_id_num: u64,
    model_quality: u8,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_create_tokens: u64,
    reasoning_tokens: u64,
    latency_ms: Option<u64>,
    first_token_ms: Option<u64>,
    timestamp_ms: i64,
    timestamp_quality: u8,
}

/// Scans an Antigravity `conversations/` directory (`*.db` + `-wal`) incrementally by file mtime,
/// decoding per-turn token telemetry from BOTH `gen_metadata` (primary + retry blobs) and
/// `steps.metadata` (primary + retry blobs), deduplicating by response/usage IDs and matching
/// exact turn timestamps and model names.
pub fn scan_antigravity_conversations_dir_incremental(
    instance_id: &str,
    conv_dir: &Path,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
    out_records: &mut Vec<ExternalUsageRecord>,
    out_watermarks: &mut Vec<UsageSyncWatermark>,
) {
    scan_antigravity_files(
        instance_id,
        conv_dir,
        watermarks,
        now_ms,
        out_records,
        out_watermarks,
    );
}

fn scan_antigravity_files(
    instance_id: &str,
    conv_dir: &Path,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
    out_records: &mut Vec<ExternalUsageRecord>,
    out_watermarks: &mut Vec<UsageSyncWatermark>,
) -> bool {
    let entries = match fs::read_dir(conv_dir) {
        Ok(v) => v,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
    };
    let mut complete = true;

    let mut db_files: Vec<(i64, PathBuf, String)> = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            complete = false;
            continue;
        };
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("db") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            complete = false;
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let db_mtime_ns = meta.modified().map(system_time_to_nanos).unwrap_or(0);
        let wal_path = PathBuf::from(format!("{}-wal", path.display()));
        let wal_mtime_ns = fs::metadata(&wal_path)
            .ok()
            .and_then(|m| m.modified().ok())
            .map(system_time_to_nanos)
            .unwrap_or(0);
        let eff_mtime_ns = db_mtime_ns.max(wal_mtime_ns);
        let sync_key = format!("antigravity:{instance_id}:{}", path.display());
        if let Some((prev_mtime, _)) = watermarks.get(&sync_key)
            && eff_mtime_ns <= *prev_mtime
        {
            continue;
        }
        db_files.push((eff_mtime_ns, path, sync_key));
    }

    db_files.sort_by_key(|b| std::cmp::Reverse(b.0));
    db_files.truncate(MAX_ANTIGRAVITY_DBS);

    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;

    'files: for (eff_mtime_ns, path, sync_key) in db_files {
        let Ok(conn) = rusqlite::Connection::open_with_flags(&path, flags) else {
            complete = false;
            continue;
        };
        drop(conn.busy_timeout(Duration::from_millis(100)));

        let Ok(tables) = read_table_names(&conn) else {
            complete = false;
            continue;
        };
        if !tables.contains("gen_metadata") && !tables.contains("steps") {
            out_watermarks.push(UsageSyncWatermark {
                sync_key,
                last_mtime_ns: eff_mtime_ns,
                last_offset: 0,
                updated_at_ms: now_ms,
            });
            continue;
        }

        let file_mtime_ms = if eff_mtime_ns > 0 {
            eff_mtime_ns / 1_000_000
        } else {
            now_ms
        };
        let conv_stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("conv");

        // Conversation-level fallback timestamp from `trajectory_metadata_blob`.
        let traj_ts_ms: Option<i64> = if tables.contains("trajectory_metadata_blob") {
            conn.query_row(
                "SELECT data FROM trajectory_metadata_blob LIMIT 1",
                [],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .ok()
            .and_then(|blob| {
                pb_decode_fields(&blob).into_iter().find_map(|(f, val)| {
                    if f == 2
                        && let PbVal::Bytes(b) = val
                    {
                        pb_extract_timestamp_ms(b)
                    } else {
                        None
                    }
                })
            })
        } else {
            None
        };

        let mut learned_models: HashMap<u64, String> = HashMap::new();
        let mut resp_ts: HashMap<String, i64> = HashMap::new();
        let mut step_ts: HashMap<i64, i64> = HashMap::new();
        let mut resp_timing: HashMap<String, (Option<u64>, Option<u64>)> = HashMap::new();
        let mut step_timing: HashMap<i64, (Option<u64>, Option<u64>)> = HashMap::new();
        let mut candidates: HashMap<String, AgyCandidate> = HashMap::new();

        // 1. Parse `steps.metadata` for timestamps, step timing, AND step-level usage blobs.
        type AgyStepRecord = (
            i64,
            Vec<AgyUsageBlob>,
            String,
            u64,
            Option<i64>,
            Option<u64>,
            Option<u64>,
        );
        let mut step_records: Vec<AgyStepRecord> = Vec::new();
        if tables.contains("steps") {
            let Ok(mut stmt) = conn
                .prepare("SELECT idx, metadata FROM steps WHERE metadata IS NOT NULL ORDER BY idx")
            else {
                complete = false;
                continue;
            };
            let Ok(rows) = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
            }) else {
                complete = false;
                continue;
            };
            for record in rows {
                let Ok((step_idx, meta_blob)) = record else {
                    complete = false;
                    continue 'files;
                };
                let mut start_ts: Option<i64> = None;
                let mut first_tok_ts: Option<i64> = None;
                let mut done_ts: Option<i64> = None;
                let mut resp_id: Option<String> = None;
                let mut usages: Vec<AgyUsageBlob> = Vec::new();
                let mut step_model_names: Vec<String> = Vec::new();
                let mut step_model_id = 0u64;

                for (f, val) in pb_decode_fields(&meta_blob) {
                    match (f, val) {
                        (1, PbVal::Bytes(b)) => {
                            if let Some(ts) = pb_extract_timestamp_ms(b) {
                                start_ts = Some(ts);
                            }
                        }
                        (6, PbVal::Bytes(b)) => {
                            if let Some(ts) = pb_extract_timestamp_ms(b) {
                                first_tok_ts = Some(ts);
                            }
                        }
                        (7 | 8, PbVal::Bytes(b)) => {
                            if let Some(ts) = pb_extract_timestamp_ms(b) {
                                done_ts = Some(ts);
                            }
                        }
                        (35, PbVal::Bytes(b)) => {
                            if let Ok(s) = std::str::from_utf8(b)
                                && !s.is_empty()
                            {
                                resp_id = Some(s.to_owned());
                            }
                        }
                        (9, PbVal::Bytes(b)) => {
                            let parsed = parse_agy_usage_blob(b);
                            if resp_id.is_none() {
                                resp_id = parsed.resp_id.clone();
                            }
                            if step_model_id == 0 && parsed.model_id_num > 0 {
                                step_model_id = parsed.model_id_num;
                            }
                            usages.push(parsed);
                        }
                        (28, PbVal::Bytes(b)) => {
                            for (rf, rval) in pb_decode_fields(b) {
                                if rf == 2
                                    && let PbVal::Bytes(rub) = rval
                                {
                                    usages.push(parse_agy_usage_blob(rub));
                                }
                            }
                        }
                        (24, PbVal::Bytes(b)) => {
                            for (mf, mval) in pb_decode_fields(b) {
                                match (mf, mval) {
                                    (1, PbVal::Varint(v)) if v > 0 => step_model_id = v,
                                    (12 | 8, PbVal::Bytes(mb)) => {
                                        if let Ok(s) = std::str::from_utf8(mb) {
                                            let norm = normalize_antigravity_model_name(s);
                                            if !norm.is_empty() {
                                                step_model_names.push(norm);
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }

                let best_ts = done_ts.or(first_tok_ts).or(start_ts);
                let step_latency_ms = start_ts.zip(done_ts).and_then(|(s, e)| {
                    let d = e.saturating_sub(s);
                    (d > 0 && d < 1_800_000).then_some(d as u64)
                });
                let step_ttft_ms = start_ts.zip(first_tok_ts).and_then(|(s, ft)| {
                    let d = ft.saturating_sub(s);
                    (d > 0 && d < 600_000).then_some(d as u64)
                });

                if let Some(ts) = best_ts {
                    step_ts.insert(step_idx, ts);
                }
                if step_latency_ms.is_some() || step_ttft_ms.is_some() {
                    step_timing.insert(step_idx, (step_latency_ms, step_ttft_ms));
                }
                if let Some(rid) = resp_id {
                    if let Some(ts) = best_ts {
                        resp_ts.insert(rid.clone(), ts);
                    }
                    if step_latency_ms.is_some() || step_ttft_ms.is_some() {
                        resp_timing.insert(rid, (step_latency_ms, step_ttft_ms));
                    }
                }
                let chosen_model = step_model_names
                    .iter()
                    .find(|m| is_concrete_antigravity_model(m))
                    .or_else(|| {
                        step_model_names
                            .iter()
                            .find(|m| !m.starts_with("MODEL_") && !m.starts_with("model_"))
                    })
                    .or_else(|| step_model_names.first())
                    .cloned()
                    .unwrap_or_default();
                if step_model_id > 0 && is_concrete_antigravity_model(&chosen_model) {
                    learned_models
                        .entry(step_model_id)
                        .or_insert_with(|| chosen_model.clone());
                }
                if !usages.is_empty() {
                    step_records.push((
                        step_idx,
                        usages,
                        chosen_model,
                        step_model_id,
                        best_ts,
                        step_latency_ms,
                        step_ttft_ms,
                    ));
                }
            }
        }

        // 2. Parse `gen_metadata` (primary usage field 4, retry usages field 17, durations 11/12).
        if tables.contains("gen_metadata") {
            let Ok(mut stmt) = conn.prepare("SELECT idx, data FROM gen_metadata ORDER BY idx")
            else {
                complete = false;
                continue;
            };
            let Ok(rows) = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
            }) else {
                complete = false;
                continue;
            };
            for record in rows {
                let Ok((gm_idx, data_blob)) = record else {
                    complete = false;
                    continue 'files;
                };
                let Some(meta_slice) =
                    pb_decode_fields(&data_blob).into_iter().find_map(|(f, v)| {
                        if f == 1
                            && let PbVal::Bytes(b) = v
                        {
                            Some(b)
                        } else {
                            None
                        }
                    })
                else {
                    continue;
                };

                let mut usages: Vec<AgyUsageBlob> = Vec::new();
                let mut model_names: Vec<String> = Vec::new();
                let mut entry_model_id = 0u64;
                let mut gen_ts: Option<i64> = None;
                let mut gen_ttft_ms: Option<u64> = None;
                let mut gen_latency_ms: Option<u64> = None;
                let mut last_step_index: Option<i64> = None;

                for (f, val) in pb_decode_fields(meta_slice) {
                    match (f, val) {
                        (3, PbVal::Varint(v)) if v > 0 => entry_model_id = v,
                        (4, PbVal::Bytes(b)) => usages.push(parse_agy_usage_blob(b)),
                        (11, PbVal::Bytes(b)) => {
                            if let Some(d) = pb_extract_duration_ms(b) {
                                gen_ttft_ms = Some(d);
                            }
                        }
                        (12, PbVal::Bytes(b)) => {
                            if let Some(d) = pb_extract_duration_ms(b) {
                                gen_latency_ms = Some(d);
                            }
                        }
                        (17, PbVal::Bytes(b)) => {
                            for (rf, rval) in pb_decode_fields(b) {
                                if rf == 2
                                    && let PbVal::Bytes(rub) = rval
                                {
                                    usages.push(parse_agy_usage_blob(rub));
                                }
                            }
                        }
                        (19 | 21, PbVal::Bytes(b)) => {
                            if let Ok(s) = std::str::from_utf8(b) {
                                let norm = normalize_antigravity_model_name(s);
                                if !norm.is_empty() {
                                    model_names.push(norm);
                                }
                            }
                        }
                        (9, PbVal::Bytes(b)) => {
                            for (tf, tval) in pb_decode_fields(b) {
                                if tf == 4
                                    && let PbVal::Bytes(tb) = tval
                                    && let Some(ts) = pb_extract_timestamp_ms(tb)
                                {
                                    gen_ts = Some(ts);
                                }
                            }
                        }
                        (20, PbVal::Bytes(b)) => {
                            let mut k = None;
                            let mut v = None;
                            for (ef, ev) in pb_decode_fields(b) {
                                if ef == 1
                                    && let PbVal::Bytes(kb) = ev
                                {
                                    k = std::str::from_utf8(kb).ok();
                                } else if ef == 2
                                    && let PbVal::Bytes(vb) = ev
                                {
                                    v = std::str::from_utf8(vb).ok();
                                }
                            }
                            if k == Some("last_step_index")
                                && let Some(vs) = v
                                && let Ok(parsed) = vs.parse::<i64>()
                            {
                                last_step_index = Some(parsed);
                            }
                        }
                        _ => {}
                    }
                }

                let entry_model = model_names
                    .iter()
                    .find(|m| is_concrete_antigravity_model(m))
                    .or_else(|| {
                        model_names
                            .iter()
                            .find(|m| !m.starts_with("MODEL_") && !m.starts_with("model_"))
                    })
                    .or_else(|| model_names.first())
                    .cloned()
                    .unwrap_or_default();
                if entry_model_id > 0 && is_concrete_antigravity_model(&entry_model) {
                    learned_models
                        .entry(entry_model_id)
                        .or_insert_with(|| entry_model.clone());
                }

                for (u_idx, u) in usages.into_iter().enumerate() {
                    if u.input_tokens == 0
                        && u.output_tokens == 0
                        && u.cache_read_tokens == 0
                        && u.cache_create_tokens == 0
                    {
                        continue;
                    }
                    let model_id_num = if u.model_id_num > 0 {
                        u.model_id_num
                    } else {
                        entry_model_id
                    };
                    let exact_ts = gen_ts
                        .or_else(|| {
                            u.resp_id
                                .as_deref()
                                .and_then(|rid| resp_ts.get(rid).copied())
                        })
                        .or_else(|| {
                            last_step_index.and_then(|si| {
                                step_ts.get(&si).or_else(|| step_ts.get(&(si + 1))).copied()
                            })
                        });
                    let fallback_timing = u
                        .resp_id
                        .as_deref()
                        .and_then(|rid| resp_timing.get(rid).copied())
                        .or_else(|| {
                            last_step_index.and_then(|si| {
                                step_timing
                                    .get(&si)
                                    .or_else(|| step_timing.get(&(si + 1)))
                                    .copied()
                            })
                        });
                    let latency_ms = gen_latency_ms.or_else(|| fallback_timing.and_then(|t| t.0));
                    let first_token_ms = gen_ttft_ms.or_else(|| fallback_timing.and_then(|t| t.1));
                    let (timestamp_ms, timestamp_quality) = if let Some(ts) = exact_ts {
                        (ts, 2)
                    } else if let Some(ts) = traj_ts_ms {
                        (ts, 1)
                    } else {
                        (file_mtime_ms, 0)
                    };
                    let dedup_key = match u.dedup_id {
                        Some(id) => format!("antigravity:{instance_id}:id:{id}"),
                        None => {
                            format!("antigravity:{instance_id}:{conv_stem}:gen:{gm_idx}:{u_idx}")
                        }
                    };
                    let model_quality = if is_concrete_antigravity_model(&entry_model) {
                        4
                    } else if !entry_model.is_empty() {
                        1
                    } else {
                        0
                    };
                    merge_agy_candidate(
                        &mut candidates,
                        AgyCandidate {
                            dedup_key,
                            model_name: entry_model.clone(),
                            model_id_num,
                            model_quality,
                            input_tokens: u.input_tokens,
                            output_tokens: u.output_tokens,
                            cache_read_tokens: u.cache_read_tokens,
                            cache_create_tokens: u.cache_create_tokens,
                            reasoning_tokens: u.reasoning_tokens,
                            latency_ms,
                            first_token_ms,
                            timestamp_ms,
                            timestamp_quality,
                        },
                    );
                }
            }
        }

        // 3. Merge step-level usage blobs (captures step-only telemetry and enriches timestamps/timing).
        for (step_idx, usages, step_model, step_model_id, best_ts, step_latency_ms, step_ttft_ms) in
            step_records
        {
            for (u_idx, u) in usages.into_iter().enumerate() {
                if u.input_tokens == 0
                    && u.output_tokens == 0
                    && u.cache_read_tokens == 0
                    && u.cache_create_tokens == 0
                {
                    continue;
                }
                let model_id_num = if u.model_id_num > 0 {
                    u.model_id_num
                } else {
                    step_model_id
                };
                let (timestamp_ms, timestamp_quality) = if let Some(ts) = best_ts {
                    (ts, 2)
                } else if let Some(ts) = traj_ts_ms {
                    (ts, 1)
                } else {
                    (file_mtime_ms, 0)
                };
                let dedup_key = match u.dedup_id {
                    Some(id) => format!("antigravity:{instance_id}:id:{id}"),
                    None => {
                        format!("antigravity:{instance_id}:{conv_stem}:step:{step_idx}:{u_idx}")
                    }
                };
                let model_quality = if is_concrete_antigravity_model(&step_model) {
                    4
                } else if !step_model.is_empty() {
                    1
                } else {
                    0
                };
                merge_agy_candidate(
                    &mut candidates,
                    AgyCandidate {
                        dedup_key,
                        model_name: step_model.clone(),
                        model_id_num,
                        model_quality,
                        input_tokens: u.input_tokens,
                        output_tokens: u.output_tokens,
                        cache_read_tokens: u.cache_read_tokens,
                        cache_create_tokens: u.cache_create_tokens,
                        reasoning_tokens: u.reasoning_tokens,
                        latency_ms: step_latency_ms,
                        first_token_ms: step_ttft_ms,
                        timestamp_ms,
                        timestamp_quality,
                    },
                );
            }
        }

        for cand in candidates.into_values() {
            let model_id = if cand.model_quality == 4 {
                cand.model_name
            } else if let Some(learned) = learned_models.get(&cand.model_id_num) {
                learned.clone()
            } else if let Some(known) = antigravity_model_id_name(cand.model_id_num) {
                known.to_owned()
            } else if !cand.model_name.is_empty() {
                cand.model_name
            } else if cand.model_id_num > 0 {
                format!("antigravity-model-{}", cand.model_id_num)
            } else {
                "antigravity-unknown".to_owned()
            };

            let latency_ms = cand.latency_ms;
            let mut first_token_ms = cand.first_token_ms;
            if let (Some(ft), Some(lat)) = (first_token_ms, latency_ms)
                && ft > lat
            {
                first_token_ms = Some(lat);
            }
            let decode_ms = latency_ms
                .zip(first_token_ms)
                .and_then(|(l, ft)| l.checked_sub(ft));
            let output_tps = compute_output_tps(cand.output_tokens, latency_ms, decode_ms);

            let costs = resolve_cost_channels(
                None,
                false,
                &model_id,
                cand.input_tokens,
                cand.output_tokens,
                cand.cache_read_tokens,
                cand.cache_create_tokens,
            );
            out_records.push(ExternalUsageRecord {
                record_key: cand.dedup_key,
                instance_id: instance_id.to_owned(),
                provider_kind: "antigravity".to_owned(),
                model_id,
                input_tokens: cand.input_tokens,
                output_tokens: cand.output_tokens,
                cached_input_tokens: cand.cache_read_tokens,
                cache_creation_tokens: cand.cache_create_tokens,
                reasoning_tokens: cand.reasoning_tokens.min(cand.output_tokens),
                cost_usd: costs.total,
                input_cost_usd: costs.input,
                output_cost_usd: costs.output,
                cache_read_cost_usd: costs.cache_read,
                cache_creation_cost_usd: costs.cache_creation,
                latency_ms,
                first_token_ms,
                output_tps,
                session_id: Some(conv_stem.to_owned()),
                data_source: Some("antigravity_db".to_owned()),
                created_at_ms: cand.timestamp_ms,
            });
        }

        out_watermarks.push(UsageSyncWatermark {
            sync_key,
            last_mtime_ns: eff_mtime_ns,
            last_offset: 0,
            updated_at_ms: now_ms,
        });
    }
    complete
}

fn merge_agy_candidate(map: &mut HashMap<String, AgyCandidate>, incoming: AgyCandidate) {
    match map.get_mut(&incoming.dedup_key) {
        None => {
            map.insert(incoming.dedup_key.clone(), incoming);
        }
        Some(existing) => {
            existing.input_tokens = existing.input_tokens.max(incoming.input_tokens);
            existing.output_tokens = existing.output_tokens.max(incoming.output_tokens);
            existing.cache_read_tokens = existing.cache_read_tokens.max(incoming.cache_read_tokens);
            existing.cache_create_tokens = existing
                .cache_create_tokens
                .max(incoming.cache_create_tokens);
            existing.reasoning_tokens = existing.reasoning_tokens.max(incoming.reasoning_tokens);
            if existing.latency_ms.is_none() {
                existing.latency_ms = incoming.latency_ms;
            }
            if existing.first_token_ms.is_none() {
                existing.first_token_ms = incoming.first_token_ms;
            }
            if existing.model_id_num == 0 {
                existing.model_id_num = incoming.model_id_num;
            }
            if incoming.model_quality > existing.model_quality {
                existing.model_name = incoming.model_name;
                existing.model_quality = incoming.model_quality;
            }
            if incoming.timestamp_quality > existing.timestamp_quality
                || (incoming.timestamp_quality == existing.timestamp_quality
                    && incoming.timestamp_ms < existing.timestamp_ms)
            {
                existing.timestamp_ms = incoming.timestamp_ms;
                existing.timestamp_quality = incoming.timestamp_quality;
            }
        }
    }
}

/// Normalizes Codex model slugs (lowercase, strip `provider/` prefix, strip `-YYYY-MM-DD` / `-YYYYMMDD`).
#[must_use]
pub fn normalize_codex_model(raw: &str) -> String {
    let mut name = raw.trim().to_ascii_lowercase();
    if let Some(pos) = name.rfind('/') {
        name = name[pos + 1..].to_owned();
    }
    if name.len() > 11 && name.is_char_boundary(name.len() - 11) {
        let suffix = &name[name.len() - 11..];
        if suffix.is_ascii()
            && suffix.as_bytes()[0] == b'-'
            && suffix[1..5].chars().all(|c| c.is_ascii_digit())
            && suffix.as_bytes()[5] == b'-'
            && suffix[6..8].chars().all(|c| c.is_ascii_digit())
            && suffix.as_bytes()[8] == b'-'
            && suffix[9..11].chars().all(|c| c.is_ascii_digit())
        {
            name.truncate(name.len() - 11);
        }
    }
    if name.len() > 9 && name.is_char_boundary(name.len() - 9) {
        let suffix = &name[name.len() - 9..];
        if suffix.is_ascii()
            && suffix.as_bytes()[0] == b'-'
            && suffix[1..9].chars().all(|c| c.is_ascii_digit())
        {
            name.truncate(name.len() - 9);
        }
    }
    name
}

fn strip_pricing_suffixes(raw: &str) -> String {
    let mut name = normalize_codex_model(raw);
    if let Some(rest) = name.strip_prefix("anthropic.") {
        name = rest.to_owned();
    }
    if let Some(bracket) = name.find('[') {
        name.truncate(bracket);
    }
    // Strip compact `-YYMMDD` / `-YYMM` date suffixes (e.g. `-261017`, `-2603`, `-2512`).
    for len in [7usize, 5usize] {
        if name.len() > len && name.is_char_boundary(name.len() - len) {
            let suffix = &name[name.len() - len..];
            if suffix.starts_with('-') && suffix[1..].chars().all(|c| c.is_ascii_digit()) {
                name.truncate(name.len() - len);
                break;
            }
        }
    }
    // Strip Antigravity / reasoning effort & variant suffixes repeatedly.
    const EFFORT_SUFFIXES: &[&str] = &[
        "-extra-low",
        "-xhigh",
        "-high",
        "-medium",
        "-low",
        "-minimal",
        "-thinking",
        "-tiered",
        "-control",
        "-agent",
        "-orchestrator",
        "-preview-latest",
        "-preview",
    ];
    loop {
        let mut stripped = false;
        for suf in EFFORT_SUFFIXES {
            if let Some(prefix) = name.strip_suffix(suf)
                && !prefix.is_empty()
            {
                name = prefix.to_owned();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    name
}

/// Returns `(input, output, cache_read, cache_creation)` USD rates per 1M tokens, aligned with
/// `cc-switch`'s `model_pricing` catalog and T3 Code's pricing semantics.
fn lookup_model_pricing_per_million(model_id: &str) -> Option<(f64, f64, f64, f64)> {
    let raw_lower = model_id.trim().to_ascii_lowercase();
    if raw_lower.is_empty()
        || raw_lower == "unknown"
        || raw_lower == "<synthetic>"
        || raw_lower == "synthetic"
        || raw_lower.starts_with("model_placeholder")
        || raw_lower.ends_with("-free")
        || raw_lower.ends_with(":free")
        || raw_lower.contains("free")
    {
        return None;
    }

    let key = strip_pricing_suffixes(&raw_lower);
    if key.is_empty() {
        return None;
    }

    // 1. Exact & alias table (matches cc-switch `model_pricing` verbatim).
    let exact: Option<(f64, f64, f64, f64)> = match key.as_str() {
        // Claude family
        "claude-opus-5-5" | "claude-opus-5.5" => Some((4.0, 20.0, 0.20, 5.0)),
        "claude-opus-5" | "claude-opus-4-8" | "claude-opus-4.8" | "claude-opus-4-7"
        | "claude-opus-4.7" | "claude-opus-4-6" | "claude-opus-4.6" | "claude-opus-4-5"
        | "claude-opus-4.5" => Some((5.0, 25.0, 0.50, 6.25)),
        "claude-opus-4-1" | "claude-opus-4.1" | "claude-opus-4" => Some((15.0, 75.0, 1.50, 18.75)),
        "claude-sonnet-5-5" | "claude-sonnet-5.5" => Some((2.0, 10.0, 0.10, 2.50)),
        "claude-sonnet-5" => Some((2.0, 10.0, 0.20, 2.50)),
        "claude-sonnet-4-6" | "claude-sonnet-4.6" | "claude-sonnet-4-5" | "claude-sonnet-4.5"
        | "claude-sonnet-4" | "claude-3-5-sonnet" | "claude-3.5-sonnet" => {
            Some((3.0, 15.0, 0.30, 3.75))
        }
        "claude-haiku-5-5" | "claude-haiku-5.5" => Some((0.10, 0.50, 0.01, 0.125)),
        "claude-haiku-4-5" | "claude-haiku-4.5" => Some((1.0, 5.0, 0.10, 1.25)),
        "claude-3-5-haiku" | "claude-3.5-haiku" => Some((0.80, 4.0, 0.08, 1.0)),
        "claude-fable-5-2" | "claude-fable-5.2" => Some((8.0, 40.0, 0.20, 10.0)),
        "claude-fable-5-1" | "claude-fable-5.1" | "claude-mythos-5-1" | "claude-mythos-5.1" => {
            Some((10.0, 50.0, 0.25, 12.50))
        }
        "claude-fable-5" | "claude-mythos-5" => Some((10.0, 50.0, 1.00, 12.50)),

        // OpenAI / Codex GPT-6 / GPT-5 / GPT-4 / o-series
        "gpt-6-astra" => Some((10.0, 50.0, 1.0, 12.50)),
        "gpt-6.2-astra" => Some((8.0, 40.0, 0.40, 10.0)),
        "gpt-6.2-sol" | "gpt-6.1-sol" => Some((2.0, 10.0, 0.10, 2.50)),
        "gpt-6-sol" => Some((2.0, 10.0, 0.20, 2.50)),
        "gpt-6.1-terra" => Some((1.0, 5.0, 0.05, 1.25)),
        "gpt-6-luna" => Some((0.10, 0.50, 0.01, 0.125)),
        "gpt-5.6-cyber" => Some((12.50, 75.0, 1.25, 15.625)),
        "gpt-5.6-luna" => Some((0.20, 1.20, 0.02, 0.25)),
        "gpt-5.6-terra" => Some((2.0, 12.0, 0.20, 2.50)),
        "gpt-5.6" | "gpt-5.6-sol" => Some((4.0, 20.0, 0.40, 5.0)),
        "gpt-5.5-pro" | "gpt-5.4-pro" => Some((30.0, 180.0, 0.0, 0.0)),
        "gpt-5.5" => Some((5.0, 30.0, 0.50, 0.0)),
        "gpt-5.4-mini" => Some((0.75, 4.50, 0.075, 0.0)),
        "gpt-5.4-nano" => Some((0.20, 1.25, 0.02, 0.0)),
        "gpt-5.4" => Some((2.50, 15.0, 0.25, 0.0)),
        "gpt-5.2-pro" => Some((21.0, 168.0, 0.0, 0.0)),
        "gpt-5.3-codex" | "gpt-5.3-codex-spark" | "gpt-5.2" | "gpt-5.2-codex" => {
            Some((1.75, 14.0, 0.175, 0.0))
        }
        "gpt-5-nano" => Some((0.05, 0.40, 0.005, 0.0)),
        "gpt-5-mini" => Some((0.25, 2.0, 0.025, 0.0)),
        "gpt-5.1" | "gpt-5.1-codex" | "gpt-5.1-codex-max" | "gpt-5.1-codex-mini" | "gpt-5"
        | "gpt-5-codex" | "gpt-5-codex-mini" => Some((1.25, 10.0, 0.125, 0.0)),
        "codex-mini" => Some((0.75, 3.0, 0.025, 0.0)),
        "gpt-4.1-nano" => Some((0.10, 0.40, 0.025, 0.0)),
        "gpt-4.1-mini" => Some((0.40, 1.60, 0.10, 0.0)),
        "gpt-4.1" => Some((2.0, 8.0, 0.50, 0.0)),
        "gpt-4o-mini" => Some((0.15, 0.60, 0.075, 0.0)),
        "gpt-4o" => Some((2.50, 10.0, 1.25, 0.0)),
        "o3-pro" => Some((20.0, 80.0, 0.0, 0.0)),
        "o3" => Some((2.0, 8.0, 0.50, 0.0)),
        "o3-mini" => Some((1.10, 4.40, 0.55, 0.0)),
        "o4-mini" => Some((1.10, 4.40, 0.275, 0.0)),
        "o1-mini" => Some((0.55, 2.20, 0.55, 0.0)),
        "o1" => Some((15.0, 60.0, 7.50, 0.0)),

        // Gemini / Antigravity family
        "gemini-4-neon" | "gemini-pro-orchestrator-neon" => Some((3.0, 15.0, 0.15, 0.0)),
        "gemini-4-hydrogen" => Some((1.50, 7.50, 0.075, 0.0)),
        "gemini-4-argon"
        | "gemini-4-carbon"
        | "gemini-pro-orchestrator-argon"
        | "gemini-pro-orchestrator" => Some((2.0, 10.0, 0.10, 0.0)),
        "gemini-3.8-flash" | "gemini-3.7-flash" | "gemini-3.6-flash" => {
            Some((0.75, 3.75, 0.075, 0.0))
        }
        "gemini-3.5-flash-lite" => Some((0.30, 2.50, 0.03, 0.0)),
        "gemini-3.5-flash" => Some((1.50, 9.0, 0.15, 0.0)),
        "gemini-3.1-flash-lite" => Some((0.25, 1.50, 0.025, 0.0)),
        "gemini-3.1-pro" | "gemini-3-pro" => Some((2.0, 12.0, 0.20, 0.0)),
        "gemini-3-flash" => Some((0.50, 3.0, 0.05, 0.0)),
        "gemini-2.5-pro" => Some((1.25, 10.0, 0.125, 0.0)),
        "gemini-2.5-flash" => Some((0.30, 2.50, 0.03, 0.0)),
        "gemini-2.5-flash-lite" => Some((0.10, 0.40, 0.01, 0.0)),
        "gemini-2.0-flash" => Some((0.10, 0.40, 0.025, 0.0)),

        // DeepSeek family
        "deepseek-v4-pro" => Some((1.32, 3.96, 0.044, 0.0)),
        "deepseek-v4.1-flash"
        | "deepseek-v4-1-flash"
        | "deepseek-v4-flash"
        | "deepseek-v4-flash-vision-exp"
        | "deepseek-flash" => Some((0.30, 1.20, 0.006, 0.0)),
        "deepseek-v3.2" => Some((0.28, 0.42, 0.028, 0.0)),
        "deepseek-v3.1" => Some((0.55, 1.67, 0.055, 0.0)),
        "deepseek-v3" => Some((0.28, 1.11, 0.028, 0.0)),
        "deepseek-chat" | "deepseek-reasoner" => Some((0.44, 1.32, 0.014, 0.0)),

        // GLM family (unlisted preview slugs such as `glm-5.4` intentionally stay None)
        "glm-5.3-flashx" => Some((0.37, 1.25, 0.075, 0.0)),
        "glm-5.3-flash" => Some((0.15, 0.50, 0.03, 0.0)),
        "glm-5.3" | "glm-5.2" | "glm-5.1" => Some((1.40, 4.40, 0.26, 0.0)),
        "glm-5-turbo" | "glm-5v-turbo" => Some((1.20, 4.0, 0.24, 0.0)),
        "glm-5" => Some((1.0, 3.20, 0.20, 0.0)),
        "glm-4.7" | "glm-4.6" => Some((0.60, 2.20, 0.11, 0.0)),

        // Kimi / Moonshot family
        "kimi-k3" | "k3" => Some((3.0, 15.0, 0.30, 3.0)),
        "kimi-k3.1-pro" | "k3.1-pro" => Some((2.0, 10.0, 0.20, 2.0)),
        "kimi-k3.1-pro-highspeed" | "k3.1-pro-highspeed" => Some((4.0, 20.0, 0.20, 4.0)),
        "kimi-k2.7-code-highspeed" => Some((1.90, 8.0, 0.38, 0.0)),
        "kimi-k2.7-code" => Some((0.95, 4.0, 0.19, 0.0)),
        "kimi-k2.6" => Some((0.95, 4.0, 0.16, 0.0)),
        "kimi-k2.5" => Some((0.60, 3.0, 0.10, 0.0)),
        "kimi-k2-turbo" => Some((1.11, 8.06, 0.14, 0.0)),
        "kimi-k2" | "kimi-k2-0905" => Some((0.55, 2.20, 0.10, 0.0)),

        // Doubao Seed family
        "doubao-seed-2-0-code"
        | "doubao-seed-2.0-code"
        | "doubao-seed-2-0-pro"
        | "doubao-seed-2.0-pro" => Some((0.47, 2.37, 0.09, 0.0)),
        "doubao-seed-2-1-pro" | "doubao-seed-2.1-pro" => Some((0.84, 4.20, 0.17, 0.0)),
        "doubao-seed-2-1-turbo" | "doubao-seed-2.1-turbo" => Some((0.42, 2.10, 0.08, 0.0)),
        "doubao-seed-2-0-lite" | "doubao-seed-2.0-lite" => Some((0.08, 0.50, 0.017, 0.0)),
        "doubao-seed-2-0-mini" | "doubao-seed-2.0-mini" => Some((0.03, 0.31, 0.0056, 0.0)),
        "doubao-seed-code" => Some((0.17, 1.11, 0.02, 0.0)),

        // Qwen family
        "qwen4-max" => Some((1.50, 4.50, 0.075, 1.875)),
        "qwen3.8-max" | "qwen3.8-2.4t-a95b" => Some((2.0, 6.0, 0.25, 2.50)),
        "qwen3.8-27b" => Some((0.50, 3.0, 0.10, 0.625)),
        "qwen3.8-flash" => Some((0.15, 0.47, 0.016, 0.20)),
        "qwen3.8-omni-flash" => Some((0.15, 0.47, 0.016, 0.0)),
        "qwen3.7-max" => Some((2.50, 7.50, 0.25, 0.0)),
        "qwen3.7-plus" => Some((0.40, 1.60, 0.08, 0.0)),
        "qwen3.7-flash" => Some((0.03, 0.13, 0.006, 0.0375)),
        "qwen3.6-plus" => Some((0.325, 1.95, 0.065, 0.0)),
        "qwen3.6-flash" => Some((0.1875, 1.125, 0.0375, 0.0)),
        "qwen3.6-27b" => Some((0.60, 3.60, 0.0, 0.0)),
        "qwen3.5-plus" => Some((0.26, 1.56, 0.052, 0.0)),
        "qwen3-coder-plus" => Some((0.65, 3.25, 0.13, 0.0)),
        "qwen3-coder-flash" => Some((0.195, 0.975, 0.039, 0.0)),
        "qwen3-coder-next" => Some((0.12, 0.75, 0.0, 0.0)),
        "qwen3-max" => Some((0.78, 3.90, 0.0, 0.0)),

        // MiniMax family
        "minimax-m3.1-flash" => Some((0.15, 0.60, 0.015, 0.0)),
        "minimax-m3" => Some((0.30, 1.20, 0.06, 0.0)),
        "minimax-m2.7-highspeed" => Some((0.60, 2.40, 0.06, 0.375)),
        "minimax-m2.7" => Some((0.30, 1.20, 0.06, 0.375)),
        "minimax-m2.5-lightning" => Some((0.30, 2.40, 0.03, 0.0)),
        "minimax-m2.5" | "minimax-m2.1" | "minimax-m2" => Some((0.30, 1.20, 0.03, 0.375)),

        // MiMo family
        "mimo-v2.6-pro-ultraspeed" => Some((4.35, 8.70, 0.036, 0.0)),
        "mimo-v2.6-pro" | "mimo-v2.5-pro" | "mimo-v2-pro" => Some((0.435, 0.87, 0.0036, 0.0)),
        "mimo-v2.6-flash" | "mimo-v2.5" => Some((0.14, 0.28, 0.0028, 0.0)),
        "mimo-v2-flash" => Some((0.09, 0.29, 0.009, 0.0)),

        // Grok / xAI family
        "grok-4.7-build-fast" => Some((4.0, 12.0, 1.0, 0.0)),
        "grok-4.7" | "grok-4.7-build" | "grok-4.6" | "grok-4.6-build" => {
            Some((2.0, 6.0, 0.50, 0.0))
        }
        "grok-4.5" | "grok-4.5-build" => Some((2.0, 6.0, 0.30, 0.0)),
        "grok-4.3" | "grok-4.20-0309-reasoning" | "grok-4.20-0309-non-reasoning" => {
            Some((1.25, 2.50, 0.20, 0.0))
        }
        "grok-4" | "grok-3" => Some((3.0, 15.0, 0.75, 0.0)),
        "grok-code-fast-1" | "grok-build-0.1" => Some((1.0, 2.0, 0.20, 0.0)),

        // Step / Hunyuan
        "step-3.7-flash" => Some((0.19, 1.13, 0.04, 0.0)),
        "step-3.5-flash" => Some((0.10, 0.30, 0.02, 0.0)),
        "hy4" => Some((0.84, 2.52, 0.042, 0.0)),
        "hy3" | "hunyuan-hy3" => Some((0.14, 0.56, 0.035, 0.0)),

        _ => None,
    };
    if exact.is_some() {
        return exact;
    }

    // 2. Conservative family fallback for well-known versioned aliases (never guesses unknown
    //    or preview models so costs stay aligned with cc-switch & T3 Code).
    if key.starts_with("claude-opus-5-5") || key.starts_with("claude-opus-5.5") {
        Some((4.0, 20.0, 0.20, 5.0))
    } else if key.starts_with("claude-opus-5")
        || key.starts_with("claude-opus-4-5")
        || key.starts_with("claude-opus-4-6")
        || key.starts_with("claude-opus-4-7")
        || key.starts_with("claude-opus-4-8")
    {
        Some((5.0, 25.0, 0.50, 6.25))
    } else if key.starts_with("claude-opus") {
        Some((15.0, 75.0, 1.50, 18.75))
    } else if key.starts_with("claude-sonnet-5-5") || key.starts_with("claude-sonnet-5.5") {
        Some((2.0, 10.0, 0.10, 2.50))
    } else if key.starts_with("claude-sonnet-5") {
        Some((2.0, 10.0, 0.20, 2.50))
    } else if key.starts_with("claude-sonnet") || key.contains("sonnet") {
        Some((3.0, 15.0, 0.30, 3.75))
    } else if key.starts_with("claude-haiku-5") {
        Some((0.10, 0.50, 0.01, 0.125))
    } else if key.starts_with("claude-haiku-4") {
        Some((1.0, 5.0, 0.10, 1.25))
    } else if key.contains("haiku") {
        Some((0.80, 4.0, 0.08, 1.0))
    } else if key.starts_with("gpt-5.") {
        Some((1.75, 14.0, 0.175, 0.0))
    } else if key.starts_with("gpt-5") {
        Some((1.25, 10.0, 0.125, 0.0))
    } else if key.starts_with("gemini-4-neon") {
        Some((3.0, 15.0, 0.15, 0.0))
    } else if key.starts_with("gemini-4-hydrogen") {
        Some((1.50, 7.50, 0.075, 0.0))
    } else if key.starts_with("gemini-4-") {
        Some((2.0, 10.0, 0.10, 0.0))
    } else if key.starts_with("gemini-3") && key.contains("flash") {
        Some((0.75, 3.75, 0.075, 0.0))
    } else if key.starts_with("gemini-2.5-pro") {
        Some((1.25, 10.0, 0.125, 0.0))
    } else if key.starts_with("gemini-2.5-flash") {
        Some((0.30, 2.50, 0.03, 0.0))
    } else {
        None
    }
}

/// Four-channel USD breakdown separating fresh input, output, cache read, and cache creation costs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CostBreakdown {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_creation: f64,
    pub total: f64,
}

fn round_usd_6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

/// Four-channel USD estimator (`$ / 1M tokens`) separating fresh input, output, cache read, and
/// cache creation tokens. Returns `None` for free or unlisted models so costs are never fabricated.
#[must_use]
pub fn estimate_cost_breakdown(
    model_id: &str,
    fresh_input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
) -> Option<CostBreakdown> {
    let (in_rate, out_rate, cr_rate, cw_rate) = lookup_model_pricing_per_million(model_id)?;
    let input = round_usd_6(fresh_input_tokens as f64 * in_rate / 1_000_000.0);
    let output = round_usd_6(output_tokens as f64 * out_rate / 1_000_000.0);
    let cache_read = round_usd_6(cache_read_tokens as f64 * cr_rate / 1_000_000.0);
    let cache_creation = round_usd_6(cache_creation_tokens as f64 * cw_rate / 1_000_000.0);
    let total = round_usd_6(
        (fresh_input_tokens as f64 * in_rate
            + output_tokens as f64 * out_rate
            + cache_read_tokens as f64 * cr_rate
            + cache_creation_tokens as f64 * cw_rate)
            / 1_000_000.0,
    );
    Some(CostBreakdown {
        input,
        output,
        cache_read,
        cache_creation,
        total,
    })
}

#[derive(Debug, Clone, Copy, Default)]
struct ResolvedCosts {
    total: Option<f64>,
    input: Option<f64>,
    output: Option<f64>,
    cache_read: Option<f64>,
    cache_creation: Option<f64>,
}

/// Resolves `(total, input, output, cache_read, cache_creation)` USD cost channels.
/// When an authoritative `raw_cost` is present alongside a known pricing table entry, sub-channels
/// are scaled proportionally so their sum aligns with `raw_cost`.
fn resolve_cost_channels(
    raw_cost: Option<f64>,
    is_free: bool,
    model_id: &str,
    fresh_input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
) -> ResolvedCosts {
    if is_free && raw_cost.is_none() {
        return ResolvedCosts::default();
    }
    let estimated = estimate_cost_breakdown(
        model_id,
        fresh_input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_creation_tokens,
    );
    match (raw_cost, estimated) {
        (Some(raw), Some(cb)) => {
            if cb.total > 0.0 {
                let ratio = raw / cb.total;
                ResolvedCosts {
                    total: Some(round_usd_6(raw)),
                    input: Some(round_usd_6(cb.input * ratio)),
                    output: Some(round_usd_6(cb.output * ratio)),
                    cache_read: Some(round_usd_6(cb.cache_read * ratio)),
                    cache_creation: Some(round_usd_6(cb.cache_creation * ratio)),
                }
            } else {
                ResolvedCosts {
                    total: Some(round_usd_6(raw)),
                    input: Some(0.0),
                    output: Some(0.0),
                    cache_read: Some(0.0),
                    cache_creation: Some(0.0),
                }
            }
        }
        (Some(raw), None) => ResolvedCosts {
            total: Some(round_usd_6(raw)),
            ..ResolvedCosts::default()
        },
        (None, Some(cb)) => ResolvedCosts {
            total: Some(cb.total),
            input: Some(cb.input),
            output: Some(cb.output),
            cache_read: Some(cb.cache_read),
            cache_creation: Some(cb.cache_creation),
        },
        (None, None) => ResolvedCosts::default(),
    }
}

/// Computes output throughput (`tokens / sec`), preferring `decode_window_ms` when `>= 250ms` and
/// guarding against sub-100ms noise or extreme outliers.
fn compute_output_tps(
    output_tokens: u64,
    latency_ms: Option<u64>,
    decode_window_ms: Option<u64>,
) -> Option<f64> {
    if output_tokens == 0 {
        return None;
    }
    let denom_ms = match (decode_window_ms, latency_ms) {
        (Some(d), _) if d >= 250 => d,
        (_, Some(l)) if l >= 100 => l,
        _ => return None,
    };
    let tps = output_tokens as f64 / (denom_ms as f64 / 1_000.0);
    if tps.is_finite() && (0.1..=2_000.0).contains(&tps) {
        Some((tps * 10.0).round() / 10.0)
    } else {
        None
    }
}

/// Four-channel USD estimator (`$ / 1M tokens`) separating fresh input, output, cache read, and
/// cache creation tokens. Returns `None` for free or unlisted models so costs are never fabricated.
#[must_use]
pub fn estimate_cost_usd_detailed(
    model_id: &str,
    fresh_input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
) -> Option<f64> {
    estimate_cost_breakdown(
        model_id,
        fresh_input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_creation_tokens,
    )
    .map(|cb| cb.total)
}

/// Lightweight three-channel USD estimator (`$ / 1M tokens`) preserved for existing callers.
#[must_use]
pub fn estimate_cost_usd(
    model_id: &str,
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
) -> Option<f64> {
    estimate_cost_usd_detailed(
        model_id,
        input_tokens,
        output_tokens,
        cached_input_tokens,
        0,
    )
}

fn collect_jsonl_files(
    dir: &Path,
    depth: usize,
    include_zst: bool,
    out: &mut Vec<(SystemTime, PathBuf)>,
) -> bool {
    collect_files_by_predicate(
        dir,
        depth,
        &|path| {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                return false;
            };
            let lower = name.to_ascii_lowercase();
            lower.ends_with(".jsonl") || (include_zst && lower.ends_with(".jsonl.zst"))
        },
        out,
    )
}

fn collect_files_by_predicate(
    dir: &Path,
    depth: usize,
    predicate: &dyn Fn(&Path) -> bool,
    out: &mut Vec<(SystemTime, PathBuf)>,
) -> bool {
    if depth > MAX_WALK_DEPTH {
        return true;
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound && depth == 0,
    };
    let mut complete = true;
    for entry in entries {
        let Ok(entry) = entry else {
            complete = false;
            continue;
        };
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            complete = false;
            continue;
        };
        if ft.is_dir() {
            complete &= collect_files_by_predicate(&path, depth + 1, predicate, out);
        } else if ft.is_file() && predicate(&path) {
            let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) else {
                complete = false;
                continue;
            };
            out.push((mtime, path));
        }
    }
    complete
}

fn system_time_to_nanos(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn parse_timestamp_ms_value(val: &Value) -> Option<i64> {
    if let Some(n) = val.as_i64() {
        if n <= 0 {
            return None;
        }
        return Some(if n < 100_000_000_000 { n * 1000 } else { n });
    }
    let s = val.as_str()?.trim();
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.timestamp_millis())
        .filter(|ms| *ms > 0)
}

/// Zero-allocation SIMD extraction of `"timestamp": <rfc3339 | epoch>` from a raw JSONL line so
/// timing-anchor lines (`type: "user"`, `response_item`, `user_message`) avoid full JSON decoding.
fn extract_json_timestamp_ms_fast(
    line: &[u8],
    ts_finder: &memchr::memmem::Finder<'_>,
) -> Option<i64> {
    let pos = ts_finder.find(line)?;
    let mut i = pos + b"\"timestamp\"".len();
    while i < line.len() && matches!(line[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    if i >= line.len() || line[i] != b':' {
        return None;
    }
    i += 1;
    while i < line.len() && matches!(line[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    if i >= line.len() {
        return None;
    }
    if line[i] == b'"' {
        i += 1;
        let start = i;
        while i < line.len() && line[i] != b'"' && i - start < 48 {
            i += 1;
        }
        if i >= line.len() || line[i] != b'"' {
            return None;
        }
        let s = std::str::from_utf8(&line[start..i]).ok()?.trim();
        DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|dt| dt.timestamp_millis())
            .filter(|ms| *ms > 0)
    } else if line[i].is_ascii_digit() {
        let start = i;
        while i < line.len() && line[i].is_ascii_digit() && i - start < 20 {
            i += 1;
        }
        let s = std::str::from_utf8(&line[start..i]).ok()?;
        let n = s.parse::<i64>().ok()?;
        if n <= 0 {
            return None;
        }
        Some(if n < 100_000_000_000 { n * 1000 } else { n })
    } else {
        None
    }
}

fn default_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{NewRunUsage, UsageInstanceMeta};
    use pigcode_protocol::methods::UsageSummaryParams;
    use pigcode_protocol::{RunId, ThreadId, UsageRange};
    use serde_json::json;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn normalize_codex_model_strips_prefix_and_date_suffixes() {
        assert_eq!(
            normalize_codex_model("openai/GPT-5.4-2026-03-05"),
            "gpt-5.4"
        );
        assert_eq!(normalize_codex_model("azure/o4-mini-20260401"), "o4-mini");
        assert_eq!(normalize_codex_model("gpt-5-codex"), "gpt-5-codex");
    }

    #[test]
    fn pricing_table_aligns_with_cc_switch_for_modern_models_and_cache_write() {
        // claude-opus-5-5: 4 / 20 / 0.20 / 5
        let opus = estimate_cost_usd_detailed(
            "claude-opus-5-5",
            1_000_000,
            1_000_000,
            1_000_000,
            1_000_000,
        )
        .expect("opus-5-5 priced");
        assert!((opus - 29.20).abs() < 1e-6, "got {opus}");

        // gpt-6.2-sol: 2 / 10 / 0.10 / 2.50
        let sol = estimate_cost_usd_detailed("gpt-6.2-sol", 1_000_000, 500_000, 10_000_000, 0)
            .expect("gpt-6.2-sol priced");
        assert!((sol - 8.0).abs() < 1e-6, "got {sol}");

        // gemini-4-neon-xhigh -> strips -xhigh -> 3 / 15 / 0.15
        let neon =
            estimate_cost_usd_detailed("gemini-4-neon-xhigh", 1_000_000, 100_000, 10_000_000, 0)
                .expect("gemini-4-neon-xhigh priced");
        assert!((neon - 6.0).abs() < 1e-6, "got {neon}");

        // deepseek-v4.1-flash: 0.30 / 1.20 / 0.006
        let ds =
            estimate_cost_usd_detailed("deepseek-v4.1-flash", 1_000_000, 1_000_000, 10_000_000, 0)
                .expect("deepseek-v4.1-flash priced");
        assert!((ds - 1.56).abs() < 1e-6, "got {ds}");

        // Free & unlisted models stay None (never fabricated).
        assert_eq!(
            estimate_cost_usd_detailed("glm-5.4", 1_000_000, 100_000, 0, 0),
            None
        );
        assert_eq!(
            estimate_cost_usd_detailed("mimo-v2-pro-free", 1_000_000, 100_000, 0, 0),
            None
        );
    }

    #[tokio::test]
    async fn sync_and_query_usage_summary_merges_claude_opencode_codex_and_dedups_run_usage() {
        let dir = TempDir::new().expect("tempdir");
        let db_path = dir.path().join("pigcode.db");
        let storage = StorageHandle::open(&db_path).expect("open host db");

        let now_ms = Utc::now().timestamp_millis();
        let now_iso = DateTime::from_timestamp_millis(now_ms)
            .unwrap()
            .to_rfc3339();

        // 1. Seed Claude JSONL with 2 turns (1 matching run_usage -> must dedup, 1 external-only)
        let claude_dir = dir.path().join("claude_home");
        fs::create_dir_all(claude_dir.join("projects/p1")).unwrap();
        let claude_lines = [
            json!({
                "timestamp": now_iso,
                "requestId": "req-dup",
                "costUSD": 0.05,
                "message": {
                    "id": "msg-dup",
                    "model": "claude-sonnet-4-5",
                    "usage": { "input_tokens": 1000, "output_tokens": 200, "cache_read_input_tokens": 300 }
                }
            }),
            json!({
                "timestamp": now_iso,
                "requestId": "req-ext",
                "costUSD": 0.15,
                "message": {
                    "id": "msg-ext",
                    "model": "claude-opus-4-5",
                    "usage": { "input_tokens": 2000, "output_tokens": 500 }
                }
            }),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        fs::write(claude_dir.join("projects/p1/s.jsonl"), claude_lines).unwrap();

        // Matching Pigcode run_usage row for msg-dup (total = 1500)
        storage
            .record_run_usage(NewRunUsage {
                run_id: RunId("run-1".to_owned()),
                thread_id: ThreadId("th-1".to_owned()),
                instance_id: "claude".to_owned(),
                agent_id: "claude".to_owned(),
                model_id: Some("claude-sonnet-4-5".to_owned()),
                input_tokens: 1000,
                output_tokens: 200,
                cached_input_tokens: 300,
                cache_creation_tokens: 0,
                reasoning_tokens: 0,
                context_used_tokens: None,
                context_window: None,
                last_input_tokens: None,
                last_cache_read_tokens: None,
                last_cache_creation_tokens: None,
                last_output_tokens: None,
                last_reasoning_tokens: None,
                cost_usd: Some(0.05),
                created_at_ms: now_ms + 500,
            })
            .await
            .unwrap();

        // 2. Seed OpenCode SQLite DB (1 completed + 1 in-progress skipped)
        let oc_dir = dir.path().join("opencode_data");
        fs::create_dir_all(&oc_dir).unwrap();
        let oc_db = rusqlite::Connection::open(oc_dir.join("opencode.db")).unwrap();
        oc_db
            .execute_batch(
                "CREATE TABLE session (id TEXT PRIMARY KEY, time_updated INTEGER);
                 CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);",
            )
            .unwrap();
        oc_db
            .execute(
                "INSERT INTO session VALUES ('s1', ?1)",
                rusqlite::params![now_ms],
            )
            .unwrap();
        let oc_done = json!({
            "role": "assistant",
            "cost": 0.02,
            "modelID": "opencode-go/glm-5",
            "tokens": {
                "input": 3000,
                "output": 400,
                "reasoning": 100,
                "cache": { "read": 1500, "write": 0 }
            },
            "time": { "created": now_ms, "completed": now_ms + 1000 }
        })
        .to_string();
        let oc_wip = json!({
            "role": "assistant",
            "modelID": "opencode-go/glm-5",
            "tokens": { "input": 999, "output": 10 },
            "time": { "created": now_ms + 2000 }
        })
        .to_string();
        oc_db
            .execute(
                "INSERT INTO message VALUES ('m1', 's1', ?1, ?1, ?2), ('m2', 's1', ?1, ?1, ?3)",
                rusqlite::params![now_ms, oc_done, oc_wip],
            )
            .unwrap();
        drop(oc_db);

        // 3. Seed Codex JSONL (cumulative token_count -> delta computation)
        let codex_dir = dir.path().join("codex_home");
        fs::create_dir_all(codex_dir.join("sessions/2026/12/04")).unwrap();
        let codex_lines = [
            json!({ "type": "session_meta", "payload": { "id": "cx-1" } }),
            json!({ "type": "turn_context", "payload": { "model": "openai/gpt-5.4-2026-03-05" } }),
            json!({
                "type": "event_msg",
                "timestamp": now_iso,
                "payload": {
                    "type": "token_count",
                    "info": { "total_token_usage": { "input_tokens": 1000, "cached_input_tokens": 400, "output_tokens": 200 } }
                }
            }),
            json!({
                "type": "event_msg",
                "timestamp": now_iso,
                "payload": {
                    "type": "token_count",
                    "info": { "total_token_usage": { "input_tokens": 1500, "cached_input_tokens": 600, "output_tokens": 350 } }
                }
            }),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        fs::write(
            codex_dir.join("sessions/2026/12/04/rollout.jsonl"),
            codex_lines,
        )
        .unwrap();

        let roots = UsageSyncRoots {
            claude_native_dir: Some(claude_dir),
            codex_native_dir: Some(codex_dir),
            opencode_native_data_dir: Some(oc_dir),
            gemini_native_dir: None,
        };
        let targets = vec![
            UsageSyncTarget {
                instance_id: "claude".to_owned(),
                provider: InstanceProviderKind::Claude,
                config_dir: None,
                shadow_home: None,
                env: BTreeMap::new(),
                is_default_slot: true,
            },
            UsageSyncTarget {
                instance_id: "opencode-acp".to_owned(),
                provider: InstanceProviderKind::OpenCode,
                config_dir: None,
                shadow_home: None,
                env: BTreeMap::new(),
                is_default_slot: true,
            },
            UsageSyncTarget {
                instance_id: "codex-acp".to_owned(),
                provider: InstanceProviderKind::Codex,
                config_dir: None,
                shadow_home: None,
                env: BTreeMap::new(),
                is_default_slot: true,
            },
        ];

        let synced_at = sync_external_usage_sources(&targets, &roots, &storage, None, true).await;
        let metas = vec![
            UsageInstanceMeta {
                instance_id: "claude".to_owned(),
                display_name: "Claude Code".to_owned(),
                provider_kind: "claude".to_owned(),
                accent_color: None,
            },
            UsageInstanceMeta {
                instance_id: "opencode-acp".to_owned(),
                display_name: "OpenCode".to_owned(),
                provider_kind: "opencode".to_owned(),
                accent_color: None,
            },
            UsageInstanceMeta {
                instance_id: "codex-acp".to_owned(),
                display_name: "Codex".to_owned(),
                provider_kind: "codex".to_owned(),
                accent_color: None,
            },
        ];

        let summary = storage
            .query_usage_summary(
                UsageSummaryParams {
                    range: UsageRange::Today,
                    ..UsageSummaryParams::default()
                },
                metas.clone(),
                now_ms,
                synced_at,
            )
            .await
            .unwrap();

        // Total turns: Claude 2 (dup collapsed!) + OpenCode 1 (wip skipped!) + Codex 2 = 5
        assert_eq!(summary.kpis.total_turns, 5);
        // Total tokens: Claude (1500 + 2500 = 4000) + OpenCode (3000 + 500 + 1500 = 5000) + Codex (1200 + 650 = 1850) = 10850
        assert_eq!(summary.kpis.total_tokens, 10_850);
        assert_eq!(summary.buckets.len(), 24);
        assert_eq!(summary.by_instance.len(), 3);
        assert_eq!(summary.by_instance[0].instance_id, "opencode-acp");
        assert_eq!(summary.by_instance[0].total_tokens, 5000);
        assert_eq!(summary.recent_logs.len(), 5);

        // Cascading filter by provider = opencode
        let oc_only = storage
            .query_usage_summary(
                UsageSummaryParams {
                    range: UsageRange::Today,
                    provider_kind: Some("opencode".to_owned()),
                    ..UsageSummaryParams::default()
                },
                metas,
                now_ms,
                synced_at,
            )
            .await
            .unwrap();
        assert_eq!(oc_only.kpis.total_turns, 1);
        assert_eq!(oc_only.kpis.total_tokens, 5000);
        assert_eq!(oc_only.available_models, vec!["opencode-go/glm-5"]);

        storage.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn sync_opencode_v2_session_message_and_codex_zst_dual_ledger() {
        let dir = TempDir::new().expect("tempdir");
        let storage = StorageHandle::open(dir.path().join("host.db")).unwrap();
        let now_ms = Utc::now().timestamp_millis();
        let now_iso = DateTime::from_timestamp_millis(now_ms)
            .unwrap()
            .to_rfc3339();

        // 1. OpenCode v2 (`session_v2` + `session_message` without `data.role`, plus duplicate in v1 `message`)
        let oc_dir = dir.path().join("opencode_v2");
        fs::create_dir_all(&oc_dir).unwrap();
        let oc_db = rusqlite::Connection::open(oc_dir.join("opencode.db")).unwrap();
        oc_db
            .execute_batch(
                "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, fork_session_id TEXT, fork_boundary TEXT, time_created INTEGER, time_updated INTEGER);
                 CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);
                 CREATE TABLE session (id TEXT PRIMARY KEY, time_updated INTEGER);
                 CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);",
            )
            .unwrap();
        oc_db
            .execute(
                "INSERT INTO session_v2 VALUES ('ses_v2', NULL, NULL, ?1, ?1)",
                rusqlite::params![now_ms],
            )
            .unwrap();
        let v2_payload = json!({
            "time": { "created": now_ms, "completed": now_ms + 500 },
            "model": { "id": "deepseek-v4.1-flash", "providerID": "opencode-go" },
            "cost": 0,
            "tokens": { "input": 2000, "output": 500, "reasoning": 100, "cache": { "read": 10000, "write": 0 } }
        })
        .to_string();
        oc_db
            .execute(
                "INSERT INTO session_message VALUES ('msg_v2_1', 'ses_v2', 'assistant', 1, ?1, ?1, ?2)",
                rusqlite::params![now_ms, v2_payload],
            )
            .unwrap();
        // Same message_id also mirrored in legacy `message` table -> MUST NOT double count!
        oc_db
            .execute(
                "INSERT INTO session VALUES ('ses_v2', ?1)",
                rusqlite::params![now_ms],
            )
            .unwrap();
        oc_db
            .execute(
                "INSERT INTO message VALUES ('msg_v2_1', 'ses_v2', ?1, ?1, ?2)",
                rusqlite::params![now_ms, v2_payload],
            )
            .unwrap();
        drop(oc_db);

        // 2. Codex `.jsonl.zst` archive with BOTH `token_usage_record` (with response_id) AND
        //    subsequent `event_msg(token_count)` -> must count ONCE and price `gpt-6.2-sol`!
        let codex_dir = dir.path().join("codex_zst");
        fs::create_dir_all(codex_dir.join("sessions/2026/12/04")).unwrap();
        let zst_lines = [
            json!({ "type": "session_meta", "timestamp": now_iso, "payload": { "id": "cx-zst-1" } }),
            json!({ "type": "turn_context", "timestamp": now_iso, "payload": { "model": "gpt-6.2-sol" } }),
            json!({
                "type": "token_usage_record",
                "timestamp": now_iso,
                "payload": {
                    "response_id": "resp_unique_1",
                    "usage": { "input_tokens": 100_000, "cached_input_tokens": 90_000, "cache_write_input_tokens": 0, "output_tokens": 1_000 }
                }
            }),
            json!({
                "type": "event_msg",
                "timestamp": now_iso,
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": { "input_tokens": 100_000, "cached_input_tokens": 90_000, "output_tokens": 1_000 },
                        "last_token_usage": { "input_tokens": 100_000, "cached_input_tokens": 90_000, "output_tokens": 1_000 }
                    }
                }
            }),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        let zst_path = codex_dir.join("sessions/2026/12/04/rollout.jsonl.zst");
        {
            let f = File::create(&zst_path).unwrap();
            let mut enc = zstd::stream::write::Encoder::new(f, 1).unwrap();
            enc.write_all(zst_lines.as_bytes()).unwrap();
            enc.finish().unwrap();
        }

        let roots = UsageSyncRoots {
            claude_native_dir: None,
            codex_native_dir: Some(codex_dir),
            opencode_native_data_dir: Some(oc_dir),
            gemini_native_dir: None,
        };
        let targets = vec![
            UsageSyncTarget {
                instance_id: "opencode-acp".to_owned(),
                provider: InstanceProviderKind::OpenCode,
                config_dir: None,
                shadow_home: None,
                env: BTreeMap::new(),
                is_default_slot: true,
            },
            UsageSyncTarget {
                instance_id: "codex-acp".to_owned(),
                provider: InstanceProviderKind::Codex,
                config_dir: None,
                shadow_home: None,
                env: BTreeMap::new(),
                is_default_slot: true,
            },
        ];

        let synced_at = sync_external_usage_sources(&targets, &roots, &storage, None, true).await;
        let metas = vec![
            UsageInstanceMeta {
                instance_id: "opencode-acp".to_owned(),
                display_name: "OpenCode".to_owned(),
                provider_kind: "opencode".to_owned(),
                accent_color: None,
            },
            UsageInstanceMeta {
                instance_id: "codex-acp".to_owned(),
                display_name: "Codex".to_owned(),
                provider_kind: "codex".to_owned(),
                accent_color: None,
            },
        ];

        let summary = storage
            .query_usage_summary(
                UsageSummaryParams {
                    range: UsageRange::Today,
                    ..UsageSummaryParams::default()
                },
                metas,
                now_ms,
                synced_at,
            )
            .await
            .unwrap();

        assert_eq!(summary.kpis.total_turns, 2);
        // OpenCode: 2000 + 600 + 10000 = 12_600; Codex: 10_000 + 1_000 + 90_000 = 101_000
        assert_eq!(summary.kpis.total_tokens, 113_600);
        assert!(summary.kpis.estimated_cost_usd.is_some_and(|c| c > 0.03));

        storage.shutdown().await.unwrap();
    }

    fn pb_encode_varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn pb_field_varint(out: &mut Vec<u8>, field: u32, v: u64) {
        pb_encode_varint(out, u64::from(field) << 3);
        pb_encode_varint(out, v);
    }

    fn pb_field_bytes(out: &mut Vec<u8>, field: u32, payload: &[u8]) {
        pb_encode_varint(out, (u64::from(field) << 3) | 2);
        pb_encode_varint(out, payload.len() as u64);
        out.extend_from_slice(payload);
    }

    #[tokio::test]
    async fn sync_antigravity_native_dirs_even_when_default_slot_has_isolated_oauth_config_dir_and_gemini_home_env()
     {
        let temp = tempfile::tempdir().unwrap();
        let storage = StorageHandle::open(temp.path().join("host.db")).unwrap();
        let now_ms = Utc::now().timestamp_millis();
        let now_sec = (now_ms / 1000) as u64;

        // Native `~/.gemini/antigravity/conversations/<id>.db` with protobuf steps + gen_metadata
        let gemini_native = temp.path().join("native-gemini");
        let native_conv_dir = gemini_native.join("antigravity").join("conversations");
        fs::create_dir_all(&native_conv_dir).unwrap();
        let isolated_dir = temp.path().join("isolated-antigravity");
        fs::create_dir_all(isolated_dir.join("antigravity-acp").join("conversations")).unwrap();

        let db_path = native_conv_dir.join("conv-001.db");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE steps (idx INTEGER PRIMARY KEY, metadata BLOB);
                 CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);
                 CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);",
            )
            .unwrap();

            let mut ts_pb = Vec::new();
            pb_field_varint(&mut ts_pb, 1, now_sec);
            let mut step_meta = Vec::new();
            pb_field_bytes(&mut step_meta, 7, &ts_pb);
            pb_field_bytes(&mut step_meta, 35, b"resp-agy-1");
            conn.execute(
                "INSERT INTO steps (idx, metadata) VALUES (1, ?1)",
                rusqlite::params![step_meta],
            )
            .unwrap();

            let mut usage_pb = Vec::new();
            pb_field_varint(&mut usage_pb, 2, 12_000);
            pb_field_varint(&mut usage_pb, 3, 1_500);
            pb_field_varint(&mut usage_pb, 5, 48_000);
            pb_field_bytes(&mut usage_pb, 7, b"resp-agy-1");

            let mut m1 = Vec::new();
            pb_field_bytes(&mut m1, 4, &usage_pb);
            pb_field_bytes(&mut m1, 19, b"gemini-4-neon-xhigh");

            let mut gm_pb = Vec::new();
            pb_field_bytes(&mut gm_pb, 1, &m1);
            conn.execute(
                "INSERT INTO gen_metadata (idx, data) VALUES (0, ?1)",
                rusqlite::params![gm_pb],
            )
            .unwrap();
        }

        let roots = UsageSyncRoots {
            claude_native_dir: None,
            codex_native_dir: None,
            opencode_native_data_dir: None,
            gemini_native_dir: Some(gemini_native),
        };
        // Simulate real `build_usage_probe_target`, which injects `GEMINI_HOME = isolated_dir`
        // into `target.env` whenever `config_dir` is set!
        let mut env = BTreeMap::new();
        env.insert(
            "GEMINI_HOME".to_owned(),
            isolated_dir.to_string_lossy().into_owned(),
        );
        let targets = vec![UsageSyncTarget {
            instance_id: "antigravity-acp".to_owned(),
            provider: InstanceProviderKind::Antigravity,
            config_dir: Some(isolated_dir),
            shadow_home: None,
            env,
            is_default_slot: true,
        }];

        let synced_at = sync_external_usage_sources(&targets, &roots, &storage, None, true).await;
        let summary = storage
            .query_usage_summary(
                UsageSummaryParams {
                    range: UsageRange::Today,
                    provider_kind: Some("antigravity".to_owned()),
                    ..UsageSummaryParams::default()
                },
                vec![UsageInstanceMeta {
                    instance_id: "antigravity-acp".to_owned(),
                    display_name: "Antigravity".to_owned(),
                    provider_kind: "antigravity".to_owned(),
                    accent_color: None,
                }],
                now_ms,
                synced_at,
            )
            .await
            .unwrap();

        assert_eq!(summary.kpis.total_turns, 1);
        assert_eq!(summary.kpis.input_tokens, 12_000);
        assert_eq!(summary.kpis.output_tokens, 1_500);
        assert_eq!(summary.kpis.cached_input_tokens, 48_000);
        assert_eq!(summary.kpis.total_tokens, 61_500);
        assert_eq!(summary.available_models, vec!["gemini-4-neon-xhigh"]);
        assert!(summary.kpis.estimated_cost_usd.is_some_and(|c| c > 0.0));

        // Second sync without file modification hits watermark and keeps exact totals.
        let synced_at_2 = sync_external_usage_sources(&targets, &roots, &storage, None, true).await;
        let summary_2 = storage
            .query_usage_summary(
                UsageSummaryParams {
                    range: UsageRange::Today,
                    provider_kind: Some("antigravity".to_owned()),
                    ..UsageSummaryParams::default()
                },
                vec![UsageInstanceMeta {
                    instance_id: "antigravity-acp".to_owned(),
                    display_name: "Antigravity".to_owned(),
                    provider_kind: "antigravity".to_owned(),
                    accent_color: None,
                }],
                now_ms,
                synced_at_2,
            )
            .await
            .unwrap();
        assert_eq!(summary_2.kpis.total_turns, 1);
        assert_eq!(summary_2.kpis.total_tokens, 61_500);

        storage.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn schema_version_upgrade_atomically_replaces_stale_v1_usage_cache() {
        let dir = TempDir::new().expect("tempdir");
        let storage = StorageHandle::open(dir.path().join("host.db")).unwrap();
        let now_ms = Utc::now().timestamp_millis();

        // Seed a stale v1 record + watermark WITHOUT `__usage_sync_version__`.
        storage
            .apply_external_usage_batch(
                vec![ExternalUsageRecord {
                    record_key: "stale:v1:row".to_owned(),
                    instance_id: "claude".to_owned(),
                    provider_kind: "claude".to_owned(),
                    model_id: "claude-opus-5-5".to_owned(),
                    input_tokens: 999_999,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    cache_creation_tokens: 0,
                    reasoning_tokens: 0,
                    cost_usd: Some(999.0),
                    input_cost_usd: Some(999.0),
                    output_cost_usd: Some(0.0),
                    cache_read_cost_usd: Some(0.0),
                    cache_creation_cost_usd: Some(0.0),
                    latency_ms: None,
                    first_token_ms: None,
                    output_tps: None,
                    session_id: None,
                    data_source: Some("claude_jsonl".to_owned()),
                    created_at_ms: now_ms,
                }],
                vec![UsageSyncWatermark {
                    sync_key: "claude:claude:/nonexistent/old.jsonl".to_owned(),
                    last_mtime_ns: i64::MAX,
                    last_offset: 0,
                    updated_at_ms: now_ms,
                }],
            )
            .await
            .unwrap();

        let synced_at =
            sync_external_usage_sources(&[], &UsageSyncRoots::default(), &storage, None, true)
                .await;

        let summary = storage
            .query_usage_summary(
                UsageSummaryParams {
                    range: UsageRange::All,
                    ..UsageSummaryParams::default()
                },
                vec![],
                now_ms,
                synced_at,
            )
            .await
            .unwrap();
        assert_eq!(summary.kpis.total_turns, 0);
        let states = storage.load_usage_sync_states().await.unwrap();
        assert_eq!(
            states.get(USAGE_SYNC_VERSION_KEY).map(|(_, v)| *v),
            Some(USAGE_SYNC_SCHEMA_VERSION)
        );
        assert!(!states.contains_key("claude:claude:/nonexistent/old.jsonl"));

        storage.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn usage_v2_extracts_timing_tps_four_channel_costs_and_supports_custom_query_sort_page() {
        use pigcode_protocol::UsageLogSortBy;

        let dir = TempDir::new().expect("tempdir");
        let storage = StorageHandle::open(dir.path().join("host.db")).unwrap();
        let now_ms = Utc::now().timestamp_millis();
        let fmt_iso = |ms: i64| DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339();

        // 1. Claude JSONL with user prompt -> streaming assistant chunks (TTFT + latency + cache_creation + sessionId)
        let claude_dir = dir.path().join("claude_v2");
        fs::create_dir_all(claude_dir.join("projects/p1")).unwrap();
        let t0 = now_ms - 60_000;
        let claude_lines = [
            json!({
                "type": "user",
                "timestamp": fmt_iso(t0),
                "sessionId": "ses-claude-alpha",
                "message": { "role": "user", "content": "implement feature" }
            }),
            json!({
                "type": "assistant",
                "timestamp": fmt_iso(t0 + 1_000),
                "requestId": "req-cl-1",
                "sessionId": "ses-claude-alpha",
                "message": {
                    "id": "msg-cl-1",
                    "model": "claude-opus-4-5",
                    "usage": {
                        "input_tokens": 2_000,
                        "output_tokens": 100,
                        "cache_read_input_tokens": 80_000,
                        "cache_creation_input_tokens": 10_000
                    }
                }
            }),
            json!({
                "type": "assistant",
                "timestamp": fmt_iso(t0 + 5_000),
                "requestId": "req-cl-1",
                "sessionId": "ses-claude-alpha",
                "message": {
                    "id": "msg-cl-1",
                    "model": "claude-opus-4-5",
                    "usage": {
                        "input_tokens": 2_000,
                        "output_tokens": 800,
                        "cache_read_input_tokens": 80_000,
                        "cache_creation_input_tokens": 10_000
                    }
                }
            }),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        fs::write(
            claude_dir.join("projects/p1/ses-claude-alpha.jsonl"),
            claude_lines,
        )
        .unwrap();

        // 2. OpenCode v2 with firstToken / streamed / completed + reasoning tokens
        let oc_dir = dir.path().join("opencode_v2_timing");
        fs::create_dir_all(&oc_dir).unwrap();
        let oc_db = rusqlite::Connection::open(oc_dir.join("opencode.db")).unwrap();
        oc_db
            .execute_batch(
                "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, fork_session_id TEXT, fork_boundary TEXT, time_created INTEGER, time_updated INTEGER);
                 CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);",
            )
            .unwrap();
        let t1 = now_ms - 40_000;
        oc_db
            .execute(
                "INSERT INTO session_v2 VALUES ('ses-oc-beta', NULL, NULL, ?1, ?1)",
                rusqlite::params![t1],
            )
            .unwrap();
        let oc_payload = json!({
            "time": { "created": t1, "firstToken": t1 + 1_200, "streamed": t1 + 6_200, "completed": t1 + 6_500 },
            "model": { "id": "deepseek-v4.1-flash", "providerID": "opencode-go" },
            "tokens": { "input": 4_000, "output": 1_000, "reasoning": 500, "cache": { "read": 20_000, "write": 2_000 } }
        })
        .to_string();
        oc_db
            .execute(
                "INSERT INTO session_message VALUES ('msg-oc-1', 'ses-oc-beta', 'assistant', 1, ?1, ?1, ?2)",
                rusqlite::params![t1, oc_payload],
            )
            .unwrap();
        drop(oc_db);

        // 3. Codex JSONL with turn_context + response_item(reasoning) + token_usage_record
        let codex_dir = dir.path().join("codex_v2_timing");
        fs::create_dir_all(codex_dir.join("sessions/2026/12/04")).unwrap();
        let t2 = now_ms - 20_000;
        let codex_lines = [
            json!({ "type": "session_meta", "timestamp": fmt_iso(t2), "payload": { "id": "ses-codex-gamma" } }),
            json!({ "type": "turn_context", "timestamp": fmt_iso(t2), "payload": { "model": "gpt-5.4" } }),
            json!({ "type": "response_item", "timestamp": fmt_iso(t2 + 1_500), "payload": { "type": "reasoning", "summary": [] } }),
            json!({
                "type": "token_usage_record",
                "timestamp": fmt_iso(t2 + 10_000),
                "payload": {
                    "response_id": "resp-cx-1",
                    "usage": {
                        "input_tokens": 50_000,
                        "cached_input_tokens": 40_000,
                        "cache_write_input_tokens": 0,
                        "output_tokens": 1_200,
                        "reasoning_output_tokens": 700
                    }
                }
            }),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        fs::write(
            codex_dir.join("sessions/2026/12/04/rollout.jsonl"),
            codex_lines,
        )
        .unwrap();

        // 4. Antigravity DB with gen_metadata durations (f=11 TTFT = 2.0s, f=12 latency = 12.0s) & thinking tokens (f=9)
        let agy_root = dir.path().join("gemini_v2");
        let agy_conv = agy_root.join("antigravity").join("conversations");
        fs::create_dir_all(&agy_conv).unwrap();
        let t3 = now_ms - 10_000;
        {
            let conn = rusqlite::Connection::open(agy_conv.join("ses-agy-delta.db")).unwrap();
            conn.execute_batch(
                "CREATE TABLE steps (idx INTEGER PRIMARY KEY, metadata BLOB);
                 CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);",
            )
            .unwrap();
            let mut ts_pb = Vec::new();
            pb_field_varint(&mut ts_pb, 1, (t3 / 1_000) as u64);
            let mut step_meta = Vec::new();
            pb_field_bytes(&mut step_meta, 7, &ts_pb);
            pb_field_bytes(&mut step_meta, 35, b"resp-agy-v2");
            conn.execute(
                "INSERT INTO steps (idx, metadata) VALUES (1, ?1)",
                rusqlite::params![step_meta],
            )
            .unwrap();

            let mut usage_pb = Vec::new();
            pb_field_varint(&mut usage_pb, 2, 5_000);
            pb_field_varint(&mut usage_pb, 3, 2_000);
            pb_field_varint(&mut usage_pb, 4, 1_000);
            pb_field_varint(&mut usage_pb, 5, 30_000);
            pb_field_varint(&mut usage_pb, 9, 1_200);
            pb_field_bytes(&mut usage_pb, 7, b"resp-agy-v2");

            let mut ttft_dur = Vec::new();
            pb_field_varint(&mut ttft_dur, 1, 2);
            let mut lat_dur = Vec::new();
            pb_field_varint(&mut lat_dur, 1, 12);

            let mut m1 = Vec::new();
            pb_field_bytes(&mut m1, 4, &usage_pb);
            pb_field_bytes(&mut m1, 11, &ttft_dur);
            pb_field_bytes(&mut m1, 12, &lat_dur);
            pb_field_bytes(&mut m1, 19, b"gemini-4-neon-xhigh");

            let mut gm_pb = Vec::new();
            pb_field_bytes(&mut gm_pb, 1, &m1);
            conn.execute(
                "INSERT INTO gen_metadata (idx, data) VALUES (0, ?1)",
                rusqlite::params![gm_pb],
            )
            .unwrap();
        }

        let roots = UsageSyncRoots {
            claude_native_dir: Some(claude_dir),
            codex_native_dir: Some(codex_dir),
            opencode_native_data_dir: Some(oc_dir),
            gemini_native_dir: Some(agy_root),
        };
        let targets = vec![
            UsageSyncTarget {
                instance_id: "claude".to_owned(),
                provider: InstanceProviderKind::Claude,
                config_dir: None,
                shadow_home: None,
                env: BTreeMap::new(),
                is_default_slot: true,
            },
            UsageSyncTarget {
                instance_id: "opencode-acp".to_owned(),
                provider: InstanceProviderKind::OpenCode,
                config_dir: None,
                shadow_home: None,
                env: BTreeMap::new(),
                is_default_slot: true,
            },
            UsageSyncTarget {
                instance_id: "codex-acp".to_owned(),
                provider: InstanceProviderKind::Codex,
                config_dir: None,
                shadow_home: None,
                env: BTreeMap::new(),
                is_default_slot: true,
            },
            UsageSyncTarget {
                instance_id: "antigravity-acp".to_owned(),
                provider: InstanceProviderKind::Antigravity,
                config_dir: None,
                shadow_home: None,
                env: BTreeMap::new(),
                is_default_slot: true,
            },
        ];
        let metas = vec![
            UsageInstanceMeta {
                instance_id: "claude".to_owned(),
                display_name: "Claude Code".to_owned(),
                provider_kind: "claude".to_owned(),
                accent_color: None,
            },
            UsageInstanceMeta {
                instance_id: "opencode-acp".to_owned(),
                display_name: "OpenCode".to_owned(),
                provider_kind: "opencode".to_owned(),
                accent_color: None,
            },
            UsageInstanceMeta {
                instance_id: "codex-acp".to_owned(),
                display_name: "Codex".to_owned(),
                provider_kind: "codex".to_owned(),
                accent_color: None,
            },
            UsageInstanceMeta {
                instance_id: "antigravity-acp".to_owned(),
                display_name: "Antigravity".to_owned(),
                provider_kind: "antigravity".to_owned(),
                accent_color: None,
            },
        ];

        let synced_at = sync_external_usage_sources(&targets, &roots, &storage, None, true).await;

        // 1. Verify full telemetry & KPI averages
        let full = storage
            .query_usage_summary(
                UsageSummaryParams {
                    range: UsageRange::Last24Hours,
                    sort_by: UsageLogSortBy::SpeedDesc,
                    page: 0,
                    page_size: 2,
                    ..UsageSummaryParams::default()
                },
                metas.clone(),
                now_ms,
                synced_at,
            )
            .await
            .unwrap();
        assert_eq!(full.kpis.total_turns, 4);
        assert_eq!(full.total_log_count, 4);
        assert_eq!(full.page, 0);
        assert_eq!(full.page_size, 2);
        assert_eq!(full.recent_logs.len(), 2);
        assert!(full.kpis.avg_output_tps.is_some_and(|v| v > 100.0));
        assert!(full.kpis.avg_latency_ms.is_some_and(|v| v > 5_000.0));
        assert!(full.kpis.avg_first_token_ms.is_some_and(|v| v >= 1_000.0));
        // Fastest is OpenCode (1500 tok / 5.0s decode = 300.0 tok/s), then Claude/Antigravity (200.0 tok/s)
        assert_eq!(full.recent_logs[0].provider_kind, "opencode");
        assert_eq!(full.recent_logs[0].output_tps, Some(300.0));
        assert_eq!(full.recent_logs[0].first_token_ms, Some(1_200));
        assert_eq!(full.recent_logs[0].latency_ms, Some(6_500));
        assert_eq!(full.recent_logs[0].reasoning_tokens, 500);
        assert_eq!(full.recent_logs[0].cache_creation_tokens, 2_000);
        assert_eq!(
            full.recent_logs[0].data_source.as_deref(),
            Some("opencode_v2")
        );
        assert_eq!(
            full.recent_logs[0].session_id.as_deref(),
            Some("ses-oc-beta")
        );

        // 2. Page 2 (0-indexed page = 1) returns the remaining 2 logs
        let page2 = storage
            .query_usage_summary(
                UsageSummaryParams {
                    range: UsageRange::Last24Hours,
                    sort_by: UsageLogSortBy::SpeedDesc,
                    page: 1,
                    page_size: 2,
                    ..UsageSummaryParams::default()
                },
                metas.clone(),
                now_ms,
                synced_at,
            )
            .await
            .unwrap();
        assert_eq!(page2.recent_logs.len(), 2);
        // Slowest is Codex: 1200 tok / 10.0s = 120.0 tok/s
        assert_eq!(page2.recent_logs[1].provider_kind, "codex");
        assert_eq!(page2.recent_logs[1].output_tps, Some(120.0));
        assert_eq!(page2.recent_logs[1].first_token_ms, Some(1_500));
        assert_eq!(page2.recent_logs[1].latency_ms, Some(10_000));
        assert_eq!(page2.recent_logs[1].reasoning_tokens, 700);

        // 3. Verify Claude 4-channel cost breakdown and pure fresh input separation
        let claude_q = storage
            .query_usage_summary(
                UsageSummaryParams {
                    range: UsageRange::Last24Hours,
                    query: Some("ses-claude-alpha".to_owned()),
                    ..UsageSummaryParams::default()
                },
                metas.clone(),
                now_ms,
                synced_at,
            )
            .await
            .unwrap();
        assert_eq!(claude_q.kpis.total_turns, 1);
        let cl = &claude_q.recent_logs[0];
        assert_eq!(cl.input_tokens, 2_000);
        assert_eq!(cl.cache_creation_tokens, 10_000);
        assert_eq!(cl.cached_input_tokens, 80_000);
        assert_eq!(cl.output_tokens, 800);
        assert_eq!(cl.first_token_ms, Some(1_000));
        assert_eq!(cl.latency_ms, Some(5_000));
        assert_eq!(cl.output_tps, Some(200.0));
        // claude-opus-4-5: 5 / 25 / 0.50 / 6.25 -> in=0.01, out=0.02, cr=0.04, cw=0.0625, total=0.1325
        assert_eq!(cl.input_cost_usd, Some(0.01));
        assert_eq!(cl.output_cost_usd, Some(0.02));
        assert_eq!(cl.cache_read_cost_usd, Some(0.04));
        assert_eq!(cl.cache_creation_cost_usd, Some(0.0625));
        assert_eq!(cl.cost_usd, Some(0.1325));

        // 4. Verify Custom time window isolates only the Antigravity + Codex turns
        let custom = storage
            .query_usage_summary(
                UsageSummaryParams {
                    range: UsageRange::Custom,
                    start_ms: Some(now_ms - 25_000),
                    end_ms: Some(now_ms),
                    ..UsageSummaryParams::default()
                },
                metas,
                now_ms,
                synced_at,
            )
            .await
            .unwrap();
        assert_eq!(custom.kpis.total_turns, 2);
        assert_eq!(custom.range_start_ms, Some(now_ms - 25_000));
        assert_eq!(custom.range_end_ms, Some(now_ms));
        let agy = custom
            .recent_logs
            .iter()
            .find(|l| l.provider_kind == "antigravity")
            .expect("antigravity log");
        assert_eq!(agy.first_token_ms, Some(2_000));
        assert_eq!(agy.latency_ms, Some(12_000));
        assert_eq!(agy.output_tps, Some(200.0));
        assert_eq!(agy.reasoning_tokens, 1_200);
        assert_eq!(agy.cache_creation_tokens, 1_000);
        assert_eq!(agy.session_id.as_deref(), Some("ses-agy-delta"));

        storage.shutdown().await.unwrap();
    }
}

#[cfg(test)]
mod recovery_tests;
