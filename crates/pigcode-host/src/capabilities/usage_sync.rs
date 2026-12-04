//! Incremental read-only local session usage scanners for Claude Code (`.jsonl`),
//! OpenCode (`opencode.db` + `-wal`), and Codex (`sessions/**/*.jsonl`), persisted into
//! Host SQLite (`external_usage_records` + `usage_sync_state`) for fast `usage.summary` queries.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::capabilities::InstanceProviderKind;
use crate::storage::{ExternalUsageRecord, StorageHandle, UsageSyncWatermark};

/// Minimum interval between automatic disk rescans unless `force_sync == true`.
const DEFAULT_SYNC_THROTTLE: Duration = Duration::from_secs(15);

/// Maximum JSONL files scanned per Claude or Codex directory in one pass.
const MAX_JSONL_FILES: usize = 250;

/// Maximum aggregate bytes read across JSONL files in one scan pass (`64 MiB`).
const MAX_JSONL_BYTES: usize = 64 * 1024 * 1024;

/// Maximum depth when walking session subdirectories.
const MAX_WALK_DEPTH: usize = 6;

/// Target instance metadata passed to [`sync_external_usage_sources`].
#[derive(Debug, Clone)]
pub struct UsageSyncTarget {
    pub instance_id: String,
    pub provider: InstanceProviderKind,
    pub config_dir: Option<PathBuf>,
    pub shadow_home: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub is_default_slot: bool,
}

/// Optional directory overrides for offline deterministic unit tests.
#[derive(Debug, Clone, Default)]
pub struct UsageSyncRoots {
    pub claude_native_dir: Option<PathBuf>,
    pub codex_native_dir: Option<PathBuf>,
    pub opencode_native_data_dir: Option<PathBuf>,
}

impl UsageSyncRoots {
    #[must_use]
    pub fn from_environment() -> Self {
        let home = default_home_dir();
        let xdg_data = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".local").join("share")));
        Self {
            claude_native_dir: home.as_ref().map(|h| h.join(".claude")),
            codex_native_dir: home.as_ref().map(|h| h.join(".codex")),
            opencode_native_data_dir: xdg_data.map(|d| d.join("opencode")),
        }
    }
}

/// Shared throttle state so rapid filter changes on the desktop Usage page serve straight
/// from SQLite without repeatedly hitting the filesystem.
#[derive(Debug, Default)]
pub struct UsageSyncThrottle {
    last_synced: Mutex<Option<(Instant, i64)>>,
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
}

/// Incrementally scans all eligible external CLI usage stores for `targets` and persists
/// newly discovered records & watermarks into `storage`. Returns `synced_at_ms`.
pub async fn sync_external_usage_sources(
    targets: &[UsageSyncTarget],
    roots: &UsageSyncRoots,
    storage: &StorageHandle,
    throttle: Option<&UsageSyncThrottle>,
    force_sync: bool,
) -> i64 {
    if !force_sync
        && let Some(t) = throttle
        && let Some(ts) = t.recent_sync_ms()
    {
        return ts;
    }

    let watermarks = storage.load_usage_sync_states().await.unwrap_or_default();
    let targets_owned = targets.to_vec();
    let roots_owned = roots.clone();
    let now_ms = Utc::now().timestamp_millis();

    let (records, next_watermarks) = tokio::task::spawn_blocking(move || {
        scan_all_targets_blocking(&targets_owned, &roots_owned, &watermarks, now_ms)
    })
    .await
    .unwrap_or_default();

    if !records.is_empty() || !next_watermarks.is_empty() {
        drop(
            storage
                .apply_external_usage_batch(records, next_watermarks)
                .await,
        );
    }

    let synced_at_ms = Utc::now().timestamp_millis();
    if let Some(t) = throttle {
        t.mark_synced(synced_at_ms);
    }
    synced_at_ms
}

fn scan_all_targets_blocking(
    targets: &[UsageSyncTarget],
    roots: &UsageSyncRoots,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
) -> (Vec<ExternalUsageRecord>, Vec<UsageSyncWatermark>) {
    // Prioritize default slots first so when multiple instances share the same native CLI data
    // directory, external session logs are attributed deterministically to the default slot once.
    let mut ordered: Vec<&UsageSyncTarget> = targets.iter().collect();
    ordered.sort_by_key(|t| (!t.is_default_slot, t.instance_id.as_str()));

    let mut claimed_dirs: HashSet<(InstanceProviderKind, PathBuf)> = HashSet::new();
    let mut all_records = Vec::new();
    let mut all_watermarks = Vec::new();

    for target in ordered {
        let Some(dir) = resolve_target_data_dir(target, roots) else {
            continue;
        };
        let canonical = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if !claimed_dirs.insert((target.provider, canonical)) {
            continue;
        }

        match target.provider {
            InstanceProviderKind::Claude => {
                scan_claude_dir_incremental(
                    &target.instance_id,
                    &dir,
                    watermarks,
                    now_ms,
                    &mut all_records,
                    &mut all_watermarks,
                );
            }
            InstanceProviderKind::OpenCode => {
                let db_file = target
                    .env
                    .get("OPENCODE_DB")
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("opencode.db");
                if db_file != ":memory:" {
                    scan_opencode_db_incremental(
                        &target.instance_id,
                        &dir.join(db_file),
                        watermarks,
                        now_ms,
                        &mut all_records,
                        &mut all_watermarks,
                    );
                }
            }
            InstanceProviderKind::Codex => {
                scan_codex_dir_incremental(
                    &target.instance_id,
                    &dir,
                    watermarks,
                    now_ms,
                    &mut all_records,
                    &mut all_watermarks,
                );
            }
            InstanceProviderKind::Antigravity | InstanceProviderKind::Other => {}
        }
    }

    (all_records, all_watermarks)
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
                return Some(PathBuf::from(home).join(".local").join("share").join("opencode"));
            }
            if let Some(cfg) = target.config_dir.as_deref()
                && cfg.join("opencode.db").is_file()
            {
                return Some(cfg.to_path_buf());
            }
            roots.opencode_native_data_dir.clone()
        }
        InstanceProviderKind::Antigravity | InstanceProviderKind::Other => None,
    }
}

/// Scans `<claude_dir>/projects/**/*.jsonl` incrementally by file `mtime_ns`, deduplicating
/// streaming assistant snapshots by `message.id:requestId`.
pub fn scan_claude_dir_incremental(
    instance_id: &str,
    claude_dir: &Path,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
    out_records: &mut Vec<ExternalUsageRecord>,
    out_watermarks: &mut Vec<UsageSyncWatermark>,
) {
    let projects_dir = claude_dir.join("projects");
    if !projects_dir.is_dir() {
        return;
    }

    let mut files = Vec::new();
    collect_jsonl_files(&projects_dir, 0, &mut files);
    files.sort_by_key(|b| std::cmp::Reverse(b.0));
    files.truncate(MAX_JSONL_FILES);

    let mut bytes_budget = MAX_JSONL_BYTES;
    for (mtime, path) in files {
        if bytes_budget == 0 {
            break;
        }
        let mtime_ns = system_time_to_nanos(mtime);
        let sync_key = format!("claude:{instance_id}:{}", path.display());
        if let Some((prev_mtime, _)) = watermarks.get(&sync_key)
            && mtime_ns <= *prev_mtime
        {
            continue;
        }

        let Ok(file) = File::open(&path) else {
            continue;
        };
        let reader = BufReader::new(file);
        let file_stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("session");

        // Streaming dedupe within the file: key -> (model, input, output, cached, cost, ts_ms)
        type ClaudeDedupRow = (String, u64, u64, u64, Option<f64>, i64);
        let mut deduped: HashMap<String, ClaudeDedupRow> = HashMap::new();
        let mut line_idx = 0usize;

        for line_res in reader.lines() {
            let Ok(line) = line_res else { break };
            if line.len() > bytes_budget {
                bytes_budget = 0;
                break;
            }
            bytes_budget = bytes_budget.saturating_sub(line.len());
            line_idx += 1;

            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.starts_with('{') {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let Some(msg) = val.get("message").and_then(Value::as_object) else {
                continue;
            };
            let Some(usage) = msg.get("usage").and_then(Value::as_object) else {
                continue;
            };

            let input = usage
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
            let cached = cache_read.saturating_add(cache_create);
            if input == 0 && output == 0 && cached == 0 {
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
            let cost = raw_cost.or_else(|| estimate_cost_usd(&model_id, input, output, cached));

            let msg_id = msg.get("id").and_then(Value::as_str).unwrap_or("");
            let req_id = val.get("requestId").and_then(Value::as_str).unwrap_or("");
            let dedup_key = if !msg_id.is_empty() || !req_id.is_empty() {
                format!("{msg_id}:{req_id}")
            } else {
                format!("{file_stem}:{line_idx}")
            };

            let total = input.saturating_add(output).saturating_add(cached);
            let replace = match deduped.get(&dedup_key) {
                None => true,
                Some(prev) => {
                    let prev_total = prev.1.saturating_add(prev.2).saturating_add(prev.3);
                    total >= prev_total
                }
            };
            if replace {
                deduped.insert(dedup_key, (model_id, input, output, cached, cost, ts_ms));
            }
        }

        for (dk, (model_id, input, output, cached, cost, ts_ms)) in deduped {
            out_records.push(ExternalUsageRecord {
                record_key: format!("claude:{instance_id}:{dk}"),
                instance_id: instance_id.to_owned(),
                provider_kind: "claude".to_owned(),
                model_id,
                input_tokens: input,
                output_tokens: output,
                cached_input_tokens: cached,
                cost_usd: cost,
                created_at_ms: ts_ms,
            });
        }

        out_watermarks.push(UsageSyncWatermark {
            sync_key,
            last_mtime_ns: mtime_ns,
            last_offset: 0,
            updated_at_ms: now_ms,
        });
    }
}

/// Scans `<opencode_db>` read-only, checking `max(mtime(db), mtime(db-wal))` and per-session
/// watermarks, importing completed assistant messages with exact tokens and cost.
pub fn scan_opencode_db_incremental(
    instance_id: &str,
    db_path: &Path,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
    out_records: &mut Vec<ExternalUsageRecord>,
    out_watermarks: &mut Vec<UsageSyncWatermark>,
) {
    let Ok(meta) = fs::metadata(db_path) else {
        return;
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
        return;
    }

    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = rusqlite::Connection::open_with_flags(db_path, flags) else {
        return;
    };
    drop(conn.busy_timeout(Duration::from_millis(100)));

    let Ok(mut sess_stmt) = conn.prepare(
        "SELECT s.id,
                MAX(s.time_updated, COALESCE(MAX(m.time_updated), s.time_updated)) AS wm
         FROM session s
         LEFT JOIN message m ON m.session_id = s.id
         GROUP BY s.id
         ORDER BY wm",
    ) else {
        return;
    };

    let Ok(sess_rows) = sess_stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    }) else {
        return;
    };

    let sessions: Vec<(String, i64)> = sess_rows.flatten().collect();
    let Ok(mut msg_stmt) =
        conn.prepare("SELECT id, data FROM message WHERE session_id = ?1 ORDER BY time_created")
    else {
        return;
    };

    let mut any_incomplete = false;
    for (session_id, session_wm) in sessions {
        let sess_key = format!("{db_sync_key}:{session_id}");
        if let Some((prev_wm, _)) = watermarks.get(&sess_key)
            && session_wm <= *prev_wm
        {
            continue;
        }

        let Ok(rows) = msg_stmt.query_map([&session_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        }) else {
            continue;
        };

        let mut session_has_incomplete = false;
        for row in rows.flatten() {
            let (message_id, data_json) = row;
            let Ok(val) = serde_json::from_str::<Value>(&data_json) else {
                continue;
            };
            if val.get("role").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            let Some(tokens) = val.get("tokens").and_then(Value::as_object) else {
                continue;
            };
            if val.get("time").and_then(|t| t.get("completed")).is_none() {
                session_has_incomplete = true;
                any_incomplete = true;
                continue;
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
            let cached_total = cache_read.saturating_add(cache_write);
            if input == 0 && output_total == 0 && cached_total == 0 {
                continue;
            }

            let model_id = val
                .get("modelID")
                .or_else(|| val.get("model").and_then(|m| m.get("id")))
                .or_else(|| val.get("model").and_then(|m| m.get("modelID")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_owned();

            let raw_cost = val
                .get("cost")
                .and_then(Value::as_f64)
                .filter(|c| c.is_finite() && *c > 0.0);
            let cost = raw_cost
                .or_else(|| estimate_cost_usd(&model_id, input, output_total, cached_total));

            let ts_ms = val
                .get("time")
                .and_then(|t| t.get("created"))
                .and_then(Value::as_i64)
                .filter(|t| *t > 0)
                .unwrap_or(now_ms);

            out_records.push(ExternalUsageRecord {
                record_key: format!("opencode:{instance_id}:{session_id}:{message_id}"),
                instance_id: instance_id.to_owned(),
                provider_kind: "opencode".to_owned(),
                model_id,
                input_tokens: input,
                output_tokens: output_total,
                cached_input_tokens: cached_total,
                cost_usd: cost,
                created_at_ms: ts_ms,
            });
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

    if !any_incomplete {
        out_watermarks.push(UsageSyncWatermark {
            sync_key: db_sync_key,
            last_mtime_ns: file_mtime_ns,
            last_offset: 0,
            updated_at_ms: now_ms,
        });
    }
}

/// Scans `<codex_dir>/sessions/**/*.jsonl` incrementally by file `mtime_ns`, computing exact
/// per-turn token deltas from cumulative `token_count` events.
pub fn scan_codex_dir_incremental(
    instance_id: &str,
    codex_dir: &Path,
    watermarks: &HashMap<String, (i64, i64)>,
    now_ms: i64,
    out_records: &mut Vec<ExternalUsageRecord>,
    out_watermarks: &mut Vec<UsageSyncWatermark>,
) {
    let sessions_dir = codex_dir.join("sessions");
    if !sessions_dir.is_dir() {
        return;
    }

    let mut files = Vec::new();
    collect_jsonl_files(&sessions_dir, 0, &mut files);
    files.sort_by_key(|b| std::cmp::Reverse(b.0));
    files.truncate(MAX_JSONL_FILES);

    let mut bytes_budget = MAX_JSONL_BYTES;
    for (mtime, path) in files {
        if bytes_budget == 0 {
            break;
        }
        let mtime_ns = system_time_to_nanos(mtime);
        let sync_key = format!("codex:{instance_id}:{}", path.display());
        if let Some((prev_mtime, _)) = watermarks.get(&sync_key)
            && mtime_ns <= *prev_mtime
        {
            continue;
        }

        let Ok(file) = File::open(&path) else {
            continue;
        };
        let reader = BufReader::new(file);
        let fallback_sid = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("session")
            .to_owned();

        let mut session_id = fallback_sid;
        let mut current_model = "gpt-5".to_owned();
        let mut prev_total: Option<(u64, u64, u64)> = None;
        let mut event_idx = 0u32;

        for line_res in reader.lines() {
            let Ok(line) = line_res else { break };
            if line.len() > bytes_budget {
                bytes_budget = 0;
                break;
            }
            bytes_budget = bytes_budget.saturating_sub(line.len());

            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.starts_with('{') {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let entry_type = val.get("type").and_then(Value::as_str).unwrap_or("");
            let payload = val.get("payload").and_then(Value::as_object);

            match entry_type {
                "session_meta" => {
                    if let Some(sid) = payload
                        .and_then(|p| p.get("id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        session_id = sid.to_owned();
                    }
                }
                "turn_context" => {
                    if let Some(m) = payload
                        .and_then(|p| p.get("model"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        current_model = normalize_codex_model(m);
                    }
                }
                "event_msg" => {
                    let Some(p) = payload else { continue };
                    if p.get("type").and_then(Value::as_str) != Some("token_count") {
                        continue;
                    }
                    let Some(total_usage) = p
                        .get("info")
                        .and_then(|i| i.get("total_token_usage"))
                        .and_then(Value::as_object)
                    else {
                        continue;
                    };
                    let cur_in = total_usage
                        .get("input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let cur_cached = total_usage
                        .get("cached_input_tokens")
                        .or_else(|| total_usage.get("cache_read_input_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let cur_out = total_usage
                        .get("output_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);

                    let (d_in, d_cached, d_out) = match prev_total {
                        None => (cur_in, cur_cached, cur_out),
                        Some((p_in, p_cached, p_out)) => (
                            cur_in.saturating_sub(p_in),
                            cur_cached.saturating_sub(p_cached),
                            cur_out.saturating_sub(p_out),
                        ),
                    };
                    prev_total = Some((cur_in, cur_cached, cur_out));

                    // OpenAI/Codex reports `input_tokens` inclusive of `cached_input_tokens`;
                    // normalize to fresh input so total = fresh_input + output + cached.
                    let fresh_in = d_in.saturating_sub(d_cached);
                    if fresh_in == 0 && d_cached == 0 && d_out == 0 {
                        continue;
                    }

                    event_idx += 1;
                    let ts_ms = val
                        .get("timestamp")
                        .and_then(parse_timestamp_ms_value)
                        .unwrap_or(now_ms);
                    let cost = estimate_cost_usd(&current_model, fresh_in, d_out, d_cached);

                    out_records.push(ExternalUsageRecord {
                        record_key: format!("codex:{instance_id}:{session_id}:{event_idx}"),
                        instance_id: instance_id.to_owned(),
                        provider_kind: "codex".to_owned(),
                        model_id: current_model.clone(),
                        input_tokens: fresh_in,
                        output_tokens: d_out,
                        cached_input_tokens: d_cached,
                        cost_usd: cost,
                        created_at_ms: ts_ms,
                    });
                }
                _ => {}
            }
        }

        out_watermarks.push(UsageSyncWatermark {
            sync_key,
            last_mtime_ns: mtime_ns,
            last_offset: 0,
            updated_at_ms: now_ms,
        });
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

/// Lightweight built-in USD estimator (`$ / 1M tokens`) used only when a CLI log does not report
/// an explicit cost. Returns `None` for free or unknown models so costs are never fabricated.
#[must_use]
pub fn estimate_cost_usd(
    model_id: &str,
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
) -> Option<f64> {
    let lower = model_id.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "unknown" || lower.ends_with("-free") || lower.contains("free")
    {
        return None;
    }

    // (input_per_m, output_per_m, cached_per_m)
    let rates = if lower.contains("opus") {
        (15.0, 75.0, 1.5)
    } else if lower.contains("sonnet") {
        (3.0, 15.0, 0.3)
    } else if lower.contains("haiku") {
        (0.8, 4.0, 0.08)
    } else if lower.contains("gpt-5") || lower.contains("codex") {
        (2.0, 8.0, 0.2)
    } else if lower.contains("o3") || lower.contains("o4") || lower.contains("gpt-4.1") {
        (2.0, 8.0, 0.5)
    } else if lower.contains("gpt-4o-mini") {
        (0.15, 0.6, 0.075)
    } else if lower.contains("gpt-4o") {
        (2.5, 10.0, 1.25)
    } else if lower.contains("gemini") && lower.contains("flash") {
        (0.3, 2.5, 0.075)
    } else if lower.contains("gemini") {
        (1.25, 10.0, 0.31)
    } else if lower.contains("deepseek") {
        (0.27, 1.1, 0.07)
    } else if lower.contains("qwen") || lower.contains("glm") || lower.contains("minimax") {
        (0.4, 1.6, 0.1)
    } else {
        return None;
    };

    let usd = (input_tokens as f64 * rates.0
        + output_tokens as f64 * rates.1
        + cached_input_tokens as f64 * rates.2)
        / 1_000_000.0;
    Some((usd * 1_000_000.0).round() / 1_000_000.0)
}

fn collect_jsonl_files(dir: &Path, depth: usize, out: &mut Vec<(SystemTime, PathBuf)>) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            collect_jsonl_files(&path, depth + 1, out);
        } else if ft.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
        {
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            out.push((mtime, path));
        }
    }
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
            .execute("INSERT INTO session VALUES ('s1', ?1)", rusqlite::params![now_ms])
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
        fs::write(codex_dir.join("sessions/2026/12/04/rollout.jsonl"), codex_lines).unwrap();

        let roots = UsageSyncRoots {
            claude_native_dir: Some(claude_dir),
            codex_native_dir: Some(codex_dir),
            opencode_native_data_dir: Some(oc_dir),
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
}
