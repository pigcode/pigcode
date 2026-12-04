//! Per-run token & cost telemetry persistence (`run_usage` table), cached external CLI usage
//! records (`external_usage_records` / `usage_sync_state`), and dashboard rollups (`usage.summary`).

use std::collections::{BTreeSet, HashMap};

use chrono::{Datelike, Duration as ChronoDuration, Local, LocalResult, TimeZone};
use pigcode_protocol::{
    AgentLocalUsageSummary, AgentModelUsageSummary, RunId, ThreadId, UsageBucketSlice,
    UsageInstanceBreakdown, UsageKpiSummary, UsageLogEntry, UsageModelBreakdown, UsageRange,
    UsageTimeBucket,
};
use pigcode_protocol::methods::{UsageSummaryParams, UsageSummaryResult};
use rusqlite::{Connection, TransactionBehavior, params};

use super::StorageError;

/// Rolling 24-hour window in milliseconds for `today_*` rollups.
pub const ROLLING_DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Rolling 7-day window in milliseconds for `week_*` rollups.
pub const ROLLING_WEEK_MS: i64 = 7 * ROLLING_DAY_MS;

/// Maximum number of per-model summaries returned in [`AgentLocalUsageSummary::by_model`].
pub const MAX_BY_MODEL_SUMMARY: usize = 5;

/// Maximum number of recent invocation rows returned in [`UsageSummaryResult::recent_logs`].
pub const MAX_RECENT_USAGE_LOGS: usize = 100;

/// Single completed-run token/cost record persisted into SQLite `run_usage`.
#[derive(Debug, Clone, PartialEq)]
pub struct NewRunUsage {
    pub run_id: RunId,
    pub thread_id: ThreadId,
    pub instance_id: String,
    pub agent_id: String,
    pub model_id: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub cost_usd: Option<f64>,
    pub created_at_ms: i64,
}

/// Single cached external CLI usage record (Claude JSONL, OpenCode SQLite, Codex JSONL).
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalUsageRecord {
    pub record_key: String,
    pub instance_id: String,
    pub provider_kind: String,
    pub model_id: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub cost_usd: Option<f64>,
    pub created_at_ms: i64,
}

/// Incremental scan watermark stored in `usage_sync_state`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageSyncWatermark {
    pub sync_key: String,
    pub last_mtime_ns: i64,
    pub last_offset: i64,
    pub updated_at_ms: i64,
}

/// Known instance metadata supplied to `query_usage_summary` for labels, brands, and accent colors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageInstanceMeta {
    pub instance_id: String,
    pub display_name: String,
    pub provider_kind: String,
    pub accent_color: Option<String>,
}

/// Inserts or replaces a single run's token/cost usage row.
pub(crate) fn record_run_usage_conn(
    conn: &Connection,
    record: &NewRunUsage,
) -> Result<(), StorageError> {
    let instance_id = record.instance_id.trim();
    if instance_id.is_empty() {
        return Err(StorageError::InvalidInput(
            "run_usage instance_id must not be empty".to_owned(),
        ));
    }
    let clean_model = record
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let clean_cost = record.cost_usd.filter(|c| c.is_finite() && *c >= 0.0);

    conn.execute(
        "INSERT OR REPLACE INTO run_usage (
            run_id, thread_id, instance_id, agent_id, model_id,
            input_tokens, output_tokens, cached_input_tokens, cost_usd, created_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            record.run_id.0,
            record.thread_id.0,
            instance_id,
            record.agent_id.trim(),
            clean_model,
            i64::try_from(record.input_tokens).unwrap_or(i64::MAX),
            i64::try_from(record.output_tokens).unwrap_or(i64::MAX),
            i64::try_from(record.cached_input_tokens).unwrap_or(i64::MAX),
            clean_cost,
            record.created_at_ms,
        ],
    )?;
    Ok(())
}

/// Aggregates `today` (last 24h), `week` (last 7d), `total`, and top-5 per-model token/cost stats
/// for a single `instance_id` as of `now_ms`.
pub(crate) fn summarize_instance_usage_conn(
    conn: &Connection,
    instance_id: &str,
    now_ms: i64,
) -> Result<AgentLocalUsageSummary, StorageError> {
    let day_cutoff = now_ms.saturating_sub(ROLLING_DAY_MS);
    let week_cutoff = now_ms.saturating_sub(ROLLING_WEEK_MS);

    let mut stmt = conn.prepare(
        "SELECT model_id, input_tokens, output_tokens, cached_input_tokens, cost_usd, created_at_ms
         FROM run_usage
         WHERE instance_id = ?1",
    )?;

    let mut summary = AgentLocalUsageSummary::default();
    let mut today_cost_sum = 0.0_f64;
    let mut today_has_cost = false;
    let mut week_cost_sum = 0.0_f64;
    let mut week_has_cost = false;
    let mut total_cost_sum = 0.0_f64;
    let mut total_has_cost = false;

    // model_id -> (total_tokens, turns, cost_sum, has_cost)
    let mut by_model_map: HashMap<String, (u64, u64, f64, bool)> = HashMap::new();

    let rows = stmt.query_map(params![instance_id.trim()], |row| {
        let model_id: Option<String> = row.get(0)?;
        let input_tokens: i64 = row.get(1)?;
        let output_tokens: i64 = row.get(2)?;
        let cached_tokens: i64 = row.get(3)?;
        let cost_usd: Option<f64> = row.get(4)?;
        let created_at_ms: i64 = row.get(5)?;
        Ok((
            model_id,
            u64::try_from(input_tokens.max(0)).unwrap_or(0),
            u64::try_from(output_tokens.max(0)).unwrap_or(0),
            u64::try_from(cached_tokens.max(0)).unwrap_or(0),
            cost_usd.filter(|c| c.is_finite() && *c >= 0.0),
            created_at_ms,
        ))
    })?;

    for row in rows {
        let (model_id, input, output, cached, cost, created_at_ms) = row?;
        let row_tokens = input.saturating_add(output).saturating_add(cached);

        summary.total_tokens = summary.total_tokens.saturating_add(row_tokens);
        if let Some(c) = cost {
            total_cost_sum += c;
            total_has_cost = true;
        }

        if created_at_ms >= week_cutoff {
            summary.week_tokens = summary.week_tokens.saturating_add(row_tokens);
            summary.week_turns = summary.week_turns.saturating_add(1);
            if let Some(c) = cost {
                week_cost_sum += c;
                week_has_cost = true;
            }
        }

        if created_at_ms >= day_cutoff {
            summary.today_input_tokens = summary.today_input_tokens.saturating_add(input);
            summary.today_output_tokens = summary.today_output_tokens.saturating_add(output);
            summary.today_cached_tokens = summary.today_cached_tokens.saturating_add(cached);
            summary.today_tokens = summary.today_tokens.saturating_add(row_tokens);
            summary.today_turns = summary.today_turns.saturating_add(1);
            if let Some(c) = cost {
                today_cost_sum += c;
                today_has_cost = true;
            }
        }

        if let Some(model) = model_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let entry = by_model_map
                .entry(model.to_owned())
                .or_insert((0, 0, 0.0, false));
            entry.0 = entry.0.saturating_add(row_tokens);
            entry.1 = entry.1.saturating_add(1);
            if let Some(c) = cost {
                entry.2 += c;
                entry.3 = true;
            }
        }
    }

    summary.today_cost_usd = today_has_cost.then(|| round_usd(today_cost_sum));
    summary.week_cost_usd = week_has_cost.then(|| round_usd(week_cost_sum));
    summary.total_cost_usd = total_has_cost.then(|| round_usd(total_cost_sum));

    let mut models: Vec<AgentModelUsageSummary> = by_model_map
        .into_iter()
        .map(
            |(model_id, (total_tokens, turns, cost_sum, has_cost))| AgentModelUsageSummary {
                model_id,
                total_tokens,
                cost_usd: has_cost.then(|| round_usd(cost_sum)),
                turns,
            },
        )
        .collect();
    models.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| b.turns.cmp(&a.turns))
            .then_with(|| a.model_id.cmp(&b.model_id))
    });
    models.truncate(MAX_BY_MODEL_SUMMARY);
    summary.by_model = models;

    Ok(summary)
}

#[must_use]
pub(crate) fn round_usd(val: f64) -> f64 {
    (val * 1_000_000.0).round() / 1_000_000.0
}

#[must_use]
fn round_rate(val: f64) -> f64 {
    if !val.is_finite() {
        return 0.0;
    }
    (val.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0
}

#[must_use]
fn round_pct1(val: f64) -> f64 {
    if !val.is_finite() {
        return 0.0;
    }
    (val.clamp(0.0, 100.0) * 10.0).round() / 10.0
}

/// Loads all stored incremental scan watermarks from `usage_sync_state`.
pub(crate) fn load_usage_sync_states_conn(
    conn: &Connection,
) -> Result<HashMap<String, (i64, i64)>, StorageError> {
    let mut stmt =
        conn.prepare("SELECT sync_key, last_mtime_ns, last_offset FROM usage_sync_state")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    let mut map = HashMap::new();
    for row in rows {
        let (key, mtime, offset) = row?;
        map.insert(key, (mtime, offset));
    }
    Ok(map)
}

/// Atomically upserts a batch of external CLI usage records and sync watermarks inside a single
/// `IMMEDIATE` transaction. When `replace_all` is true, existing cached rows and watermarks are
/// cleared inside the same transaction (used on one-time scanner schema-version upgrades).
pub(crate) fn apply_external_usage_batch_conn(
    conn: &mut Connection,
    records: &[ExternalUsageRecord],
    watermarks: &[UsageSyncWatermark],
    replace_all: bool,
) -> Result<usize, StorageError> {
    if !replace_all && records.is_empty() && watermarks.is_empty() {
        return Ok(0);
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if replace_all {
        tx.execute("DELETE FROM external_usage_records", [])?;
        tx.execute("DELETE FROM usage_sync_state", [])?;
    }
    let mut written = 0usize;
    if !records.is_empty() {
        let mut stmt = tx.prepare(
            "INSERT OR REPLACE INTO external_usage_records (
                record_key, instance_id, provider_kind, model_id,
                input_tokens, output_tokens, cached_input_tokens, cost_usd, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        for rec in records {
            let clean_cost = rec.cost_usd.filter(|c| c.is_finite() && *c >= 0.0);
            stmt.execute(params![
                rec.record_key,
                rec.instance_id,
                rec.provider_kind,
                rec.model_id,
                i64::try_from(rec.input_tokens).unwrap_or(i64::MAX),
                i64::try_from(rec.output_tokens).unwrap_or(i64::MAX),
                i64::try_from(rec.cached_input_tokens).unwrap_or(i64::MAX),
                clean_cost,
                rec.created_at_ms,
            ])?;
            written += 1;
        }
    }

    if !watermarks.is_empty() {
        let mut stmt = tx.prepare(
            "INSERT OR REPLACE INTO usage_sync_state (
                sync_key, last_mtime_ns, last_offset, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4)",
        )?;
        for wm in watermarks {
            stmt.execute(params![
                wm.sync_key,
                wm.last_mtime_ns,
                wm.last_offset,
                wm.updated_at_ms,
            ])?;
        }
    }

    tx.commit()?;
    Ok(written)
}

struct MergedUsageRow {
    id: String,
    instance_id: String,
    provider_kind: String,
    model_id: String,
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
    cost_usd: Option<f64>,
    created_at_ms: i64,
}

impl MergedUsageRow {
    fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cached_input_tokens)
    }
}

fn infer_provider_kind_fallback(instance_id: &str, agent_id: &str) -> String {
    let lower_inst = instance_id.to_ascii_lowercase();
    let lower_agent = agent_id.to_ascii_lowercase();
    if lower_agent == "claude" || lower_inst.contains("claude") {
        "claude".to_owned()
    } else if lower_inst.contains("codex") {
        "codex".to_owned()
    } else if lower_inst.contains("opencode") {
        "opencode".to_owned()
    } else if lower_inst.contains("antigravity") || lower_inst.contains("agy") {
        "antigravity".to_owned()
    } else {
        "other".to_owned()
    }
}

fn normalize_model_for_dedup(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    lower
        .rsplit('/')
        .next()
        .unwrap_or(&lower)
        .to_owned()
}

fn local_day_start_ms(now_ms: i64, offset_days: i64) -> i64 {
    let dt = Local
        .timestamp_millis_opt(now_ms)
        .single()
        .unwrap_or_else(Local::now);
    let target_date = dt.date_naive() + ChronoDuration::days(offset_days);
    let naive_midnight = target_date
        .and_hms_opt(0, 0, 0)
        .unwrap_or_else(|| dt.naive_local());
    match Local.from_local_datetime(&naive_midnight) {
        LocalResult::Single(t) => t.timestamp_millis(),
        LocalResult::Ambiguous(t, _) => t.timestamp_millis(),
        LocalResult::None => now_ms.saturating_add(offset_days.saturating_mul(ROLLING_DAY_MS)),
    }
}

type BucketSpec = (i64, i64, String);
type TimeBucketWindow = (Option<i64>, Option<i64>, Vec<BucketSpec>);

fn build_time_buckets(range: UsageRange, now_ms: i64, min_row_ms: Option<i64>) -> TimeBucketWindow {
    let today_start = local_day_start_ms(now_ms, 0);
    let tomorrow_start = local_day_start_ms(now_ms, 1);

    match range {
        UsageRange::Today => {
            let mut specs = Vec::with_capacity(24);
            let hour_ms = 60 * 60 * 1000_i64;
            for h in 0..24_i64 {
                let start = today_start + h * hour_ms;
                let end = start + hour_ms;
                specs.push((start, end, format!("{h:02}:00")));
            }
            (Some(today_start), Some(tomorrow_start), specs)
        }
        UsageRange::Last7Days => {
            let mut specs = Vec::with_capacity(7);
            for d in -6..=0_i64 {
                let start = local_day_start_ms(now_ms, d);
                let end = local_day_start_ms(now_ms, d + 1);
                let dt = Local
                    .timestamp_millis_opt(start)
                    .single()
                    .unwrap_or_else(Local::now);
                specs.push((start, end, format!("{:02}-{:02}", dt.month(), dt.day())));
            }
            let range_start = specs.first().map(|s| s.0);
            (range_start, Some(tomorrow_start), specs)
        }
        UsageRange::Last30Days => {
            let mut specs = Vec::with_capacity(30);
            for d in -29..=0_i64 {
                let start = local_day_start_ms(now_ms, d);
                let end = local_day_start_ms(now_ms, d + 1);
                let dt = Local
                    .timestamp_millis_opt(start)
                    .single()
                    .unwrap_or_else(Local::now);
                specs.push((start, end, format!("{:02}-{:02}", dt.month(), dt.day())));
            }
            let range_start = specs.first().map(|s| s.0);
            (range_start, Some(tomorrow_start), specs)
        }
        UsageRange::All => {
            let Some(earliest) = min_row_ms.filter(|t| *t > 0) else {
                return (None, None, Vec::new());
            };
            let earliest_day_start = local_day_start_ms(earliest, 0);
            let span_days = ((tomorrow_start - earliest_day_start) / ROLLING_DAY_MS).max(1);
            let step_days = if span_days <= 45 {
                1
            } else {
                ((span_days + 39) / 40).max(7)
            };
            let mut specs = Vec::new();
            let mut cursor = earliest_day_start;
            while cursor < tomorrow_start && specs.len() < 48 {
                let next = (cursor + step_days * ROLLING_DAY_MS).min(tomorrow_start);
                let dt = Local
                    .timestamp_millis_opt(cursor)
                    .single()
                    .unwrap_or_else(Local::now);
                let label = if span_days > 365 {
                    format!("{}-{:02}", dt.year(), dt.month())
                } else {
                    format!("{:02}-{:02}", dt.month(), dt.day())
                };
                specs.push((cursor, next, label));
                if next <= cursor {
                    break;
                }
                cursor = next;
            }
            (None, None, specs)
        }
    }
}

/// Queries merged (`run_usage` + `external_usage_records` deduplicated) dashboard summary,
/// time-series buckets, per-instance & per-model rollups, and recent invocation logs.
pub(crate) fn query_usage_summary_conn(
    conn: &Connection,
    params: &UsageSummaryParams,
    instances: &[UsageInstanceMeta],
    now_ms: i64,
    synced_at_ms: i64,
) -> Result<UsageSummaryResult, StorageError> {
    let meta_by_id: HashMap<&str, &UsageInstanceMeta> = instances
        .iter()
        .map(|m| (m.instance_id.as_str(), m))
        .collect();

    let (range_start_ms, range_end_ms, _) = build_time_buckets(params.range, now_ms, None);
    let min_ts = range_start_ms.unwrap_or(0);
    let max_ts = range_end_ms.unwrap_or(i64::MAX);

    // 1. Load Pigcode-native `run_usage` rows in window.
    let mut run_rows: Vec<MergedUsageRow> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT run_id, instance_id, agent_id, model_id,
                    input_tokens, output_tokens, cached_input_tokens, cost_usd, created_at_ms
             FROM run_usage
             WHERE created_at_ms >= ?1 AND created_at_ms < ?2",
        )?;
        let rows = stmt.query_map(params![min_ts, max_ts], |row| {
            let run_id: String = row.get(0)?;
            let instance_id: String = row.get(1)?;
            let agent_id: String = row.get(2)?;
            let model_id: Option<String> = row.get(3)?;
            let input_tokens: i64 = row.get(4)?;
            let output_tokens: i64 = row.get(5)?;
            let cached_tokens: i64 = row.get(6)?;
            let cost_usd: Option<f64> = row.get(7)?;
            let created_at_ms: i64 = row.get(8)?;
            Ok((
                run_id,
                instance_id,
                agent_id,
                model_id,
                u64::try_from(input_tokens.max(0)).unwrap_or(0),
                u64::try_from(output_tokens.max(0)).unwrap_or(0),
                u64::try_from(cached_tokens.max(0)).unwrap_or(0),
                cost_usd.filter(|c| c.is_finite() && *c >= 0.0),
                created_at_ms,
            ))
        })?;
        for row in rows {
            let (run_id, instance_id, agent_id, model_id, input, output, cached, cost, ts) = row?;
            let provider_kind = meta_by_id
                .get(instance_id.as_str())
                .map(|m| m.provider_kind.clone())
                .unwrap_or_else(|| infer_provider_kind_fallback(&instance_id, &agent_id));
            run_rows.push(MergedUsageRow {
                id: format!("run:{run_id}"),
                instance_id,
                provider_kind,
                model_id: model_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown")
                    .to_owned(),
                input_tokens: input,
                output_tokens: output,
                cached_input_tokens: cached,
                cost_usd: cost,
                created_at_ms: ts,
            });
        }
    }

    // Build deduplication index from `run_usage`: (instance_id, total_tokens) -> Vec<(norm_model, ts, consumed)>
    type RunDedupEntry = (String, i64, bool);
    let mut run_dedup: HashMap<(String, u64), Vec<RunDedupEntry>> = HashMap::new();
    for r in &run_rows {
        run_dedup
            .entry((r.instance_id.clone(), r.total_tokens()))
            .or_default()
            .push((normalize_model_for_dedup(&r.model_id), r.created_at_ms, false));
    }

    // 2. Load cached `external_usage_records` in window and deduplicate against `run_usage`.
    let mut merged: Vec<MergedUsageRow> = run_rows;
    {
        let mut stmt = conn.prepare(
            "SELECT record_key, instance_id, provider_kind, model_id,
                    input_tokens, output_tokens, cached_input_tokens, cost_usd, created_at_ms
             FROM external_usage_records
             WHERE created_at_ms >= ?1 AND created_at_ms < ?2",
        )?;
        let rows = stmt.query_map(params![min_ts, max_ts], |row| {
            let key: String = row.get(0)?;
            let instance_id: String = row.get(1)?;
            let provider_kind: String = row.get(2)?;
            let model_id: String = row.get(3)?;
            let input_tokens: i64 = row.get(4)?;
            let output_tokens: i64 = row.get(5)?;
            let cached_tokens: i64 = row.get(6)?;
            let cost_usd: Option<f64> = row.get(7)?;
            let created_at_ms: i64 = row.get(8)?;
            Ok(MergedUsageRow {
                id: key,
                instance_id,
                provider_kind,
                model_id: if model_id.trim().is_empty() {
                    "unknown".to_owned()
                } else {
                    model_id.trim().to_owned()
                },
                input_tokens: u64::try_from(input_tokens.max(0)).unwrap_or(0),
                output_tokens: u64::try_from(output_tokens.max(0)).unwrap_or(0),
                cached_input_tokens: u64::try_from(cached_tokens.max(0)).unwrap_or(0),
                cost_usd: cost_usd.filter(|c| c.is_finite() && *c >= 0.0),
                created_at_ms,
            })
        })?;

        for row in rows {
            let ext = row?;
            let total = ext.total_tokens();
            let norm_model = normalize_model_for_dedup(&ext.model_id);
            let mut is_dup = false;
            if let Some(candidates) = run_dedup.get_mut(&(ext.instance_id.clone(), total)) {
                for (run_model, run_ts, consumed) in candidates.iter_mut() {
                    if *consumed {
                        continue;
                    }
                    let model_ok = *run_model == "unknown"
                        || norm_model == "unknown"
                        || *run_model == norm_model;
                    if model_ok && (*run_ts - ext.created_at_ms).abs() <= 120_000 {
                        *consumed = true;
                        is_dup = true;
                        break;
                    }
                }
            }
            if !is_dup {
                merged.push(ext);
            }
        }
    }

    // 3. Filter by provider_kind & instance_id -> collect `available_models`.
    let provider_filter = params
        .provider_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .map(str::to_ascii_lowercase);
    let instance_filter = params
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));
    let model_filter = params
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));

    let mut available_models_set: BTreeSet<String> = BTreeSet::new();
    let mut filtered: Vec<&MergedUsageRow> = Vec::new();
    for row in &merged {
        if let Some(ref pf) = provider_filter
            && !row.provider_kind.eq_ignore_ascii_case(pf)
        {
            continue;
        }
        if let Some(inst_f) = instance_filter
            && row.instance_id != inst_f
        {
            continue;
        }
        if row.model_id != "unknown" {
            available_models_set.insert(row.model_id.clone());
        }
        if let Some(mf) = model_filter
            && row.model_id != mf
        {
            continue;
        }
        filtered.push(row);
    }
    if let Some(mf) = model_filter {
        available_models_set.insert(mf.to_owned());
    }
    let available_models: Vec<String> = available_models_set.into_iter().collect();

    // 4. Compute Hero KPIs, time buckets, per-instance, per-model, and recent logs.
    let min_row_ms = filtered.iter().map(|r| r.created_at_ms).min();
    let (_, _, bucket_specs) = build_time_buckets(params.range, now_ms, min_row_ms);

    let mut kpis = UsageKpiSummary::default();
    let mut kpi_cost = 0.0_f64;
    let mut kpi_has_cost = false;

    // bucket_idx -> (total_tokens, cost, turns, inst_id -> (provider, tokens, cost))
    type BucketAcc = (u64, f64, u64, HashMap<String, (String, u64, f64)>);
    let mut bucket_acc: Vec<BucketAcc> = vec![(0, 0.0, 0, HashMap::new()); bucket_specs.len()];

    // instance_id -> (provider, input, output, cached, turns, cost, has_cost)
    type InstUsageAcc = (String, u64, u64, u64, u64, f64, bool);
    let mut inst_map: HashMap<String, InstUsageAcc> = HashMap::new();
    // model_id -> (input, output, cached, turns, cost, has_cost)
    type ModelUsageAcc = (u64, u64, u64, u64, f64, bool);
    let mut model_map: HashMap<String, ModelUsageAcc> = HashMap::new();

    for row in &filtered {
        let total = row.total_tokens();
        kpis.input_tokens = kpis.input_tokens.saturating_add(row.input_tokens);
        kpis.output_tokens = kpis.output_tokens.saturating_add(row.output_tokens);
        kpis.cached_input_tokens = kpis
            .cached_input_tokens
            .saturating_add(row.cached_input_tokens);
        kpis.total_tokens = kpis.total_tokens.saturating_add(total);
        kpis.total_turns = kpis.total_turns.saturating_add(1);
        if let Some(c) = row.cost_usd {
            kpi_cost += c;
            kpi_has_cost = true;
        }

        // Time bucket placement
        if !bucket_specs.is_empty() {
            let idx = bucket_specs
                .partition_point(|spec| spec.1 <= row.created_at_ms)
                .min(bucket_specs.len() - 1);
            let spec = &bucket_specs[idx];
            if row.created_at_ms >= spec.0 && row.created_at_ms < spec.1 {
                let acc = &mut bucket_acc[idx];
                acc.0 = acc.0.saturating_add(total);
                acc.1 += row.cost_usd.unwrap_or(0.0);
                acc.2 = acc.2.saturating_add(1);
                let slice = acc
                    .3
                    .entry(row.instance_id.clone())
                    .or_insert_with(|| (row.provider_kind.clone(), 0, 0.0));
                slice.1 = slice.1.saturating_add(total);
                slice.2 += row.cost_usd.unwrap_or(0.0);
            }
        }

        // Per-instance rollup
        let ie = inst_map
            .entry(row.instance_id.clone())
            .or_insert_with(|| (row.provider_kind.clone(), 0, 0, 0, 0, 0.0, false));
        ie.1 = ie.1.saturating_add(row.input_tokens);
        ie.2 = ie.2.saturating_add(row.output_tokens);
        ie.3 = ie.3.saturating_add(row.cached_input_tokens);
        ie.4 = ie.4.saturating_add(1);
        if let Some(c) = row.cost_usd {
            ie.5 += c;
            ie.6 = true;
        }

        // Per-model rollup
        let me = model_map
            .entry(row.model_id.clone())
            .or_insert((0, 0, 0, 0, 0.0, false));
        me.0 = me.0.saturating_add(row.input_tokens);
        me.1 = me.1.saturating_add(row.output_tokens);
        me.2 = me.2.saturating_add(row.cached_input_tokens);
        me.3 = me.3.saturating_add(1);
        if let Some(c) = row.cost_usd {
            me.4 += c;
            me.5 = true;
        }
    }

    let kpi_cache_denom = kpis.input_tokens.saturating_add(kpis.cached_input_tokens);
    kpis.cache_hit_rate = if kpi_cache_denom > 0 {
        round_rate(kpis.cached_input_tokens as f64 / kpi_cache_denom as f64)
    } else {
        0.0
    };
    kpis.estimated_cost_usd = kpi_has_cost.then(|| round_usd(kpi_cost));

    let buckets: Vec<UsageTimeBucket> = bucket_specs
        .into_iter()
        .zip(bucket_acc)
        .map(|((start_ms, end_ms, label), (tot, cost, turns, slices))| {
            let mut by_instance: Vec<UsageBucketSlice> = slices
                .into_iter()
                .map(|(instance_id, (provider_kind, total_tokens, cost_usd))| {
                    UsageBucketSlice {
                        instance_id,
                        provider_kind,
                        total_tokens,
                        cost_usd: round_usd(cost_usd),
                    }
                })
                .collect();
            by_instance.sort_by(|a, b| {
                b.total_tokens
                    .cmp(&a.total_tokens)
                    .then_with(|| a.instance_id.cmp(&b.instance_id))
            });
            UsageTimeBucket {
                start_ms,
                end_ms,
                label,
                total_tokens: tot,
                cost_usd: round_usd(cost),
                turns,
                by_instance,
            }
        })
        .collect();

    let mut by_instance: Vec<UsageInstanceBreakdown> = inst_map
        .into_iter()
        .map(
            |(instance_id, (provider_kind, input, output, cached, turns, cost, has_cost))| {
                let total = input.saturating_add(output).saturating_add(cached);
                let cache_denom = input.saturating_add(cached);
                let cache_hit_rate = if cache_denom > 0 {
                    round_rate(cached as f64 / cache_denom as f64)
                } else {
                    0.0
                };
                let share_percent = if kpis.total_tokens > 0 {
                    round_pct1((total as f64 / kpis.total_tokens as f64) * 100.0)
                } else {
                    0.0
                };
                let meta = meta_by_id.get(instance_id.as_str()).copied();
                UsageInstanceBreakdown {
                    display_name: meta
                        .map(|m| m.display_name.clone())
                        .unwrap_or_else(|| instance_id.clone()),
                    accent_color: meta.and_then(|m| m.accent_color.clone()),
                    instance_id,
                    provider_kind,
                    input_tokens: input,
                    output_tokens: output,
                    cached_input_tokens: cached,
                    total_tokens: total,
                    cache_hit_rate,
                    cost_usd: has_cost.then(|| round_usd(cost)),
                    turns,
                    share_percent,
                }
            },
        )
        .collect();
    by_instance.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| b.turns.cmp(&a.turns))
            .then_with(|| a.instance_id.cmp(&b.instance_id))
    });

    let mut by_model: Vec<UsageModelBreakdown> = model_map
        .into_iter()
        .map(|(model_id, (input, output, cached, turns, cost, has_cost))| {
            let total = input.saturating_add(output).saturating_add(cached);
            UsageModelBreakdown {
                model_id,
                input_tokens: input,
                output_tokens: output,
                cached_input_tokens: cached,
                total_tokens: total,
                cost_usd: has_cost.then(|| round_usd(cost)),
                turns,
            }
        })
        .collect();
    by_model.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| b.turns.cmp(&a.turns))
            .then_with(|| a.model_id.cmp(&b.model_id))
    });

    filtered.sort_by(|a, b| {
        b.created_at_ms
            .cmp(&a.created_at_ms)
            .then_with(|| b.id.cmp(&a.id))
    });
    let recent_logs: Vec<UsageLogEntry> = filtered
        .into_iter()
        .take(MAX_RECENT_USAGE_LOGS)
        .map(|row| {
            let display_name = meta_by_id
                .get(row.instance_id.as_str())
                .map(|m| m.display_name.clone())
                .unwrap_or_else(|| row.instance_id.clone());
            UsageLogEntry {
                id: row.id.clone(),
                instance_id: row.instance_id.clone(),
                display_name,
                provider_kind: row.provider_kind.clone(),
                model_id: row.model_id.clone(),
                input_tokens: row.input_tokens,
                output_tokens: row.output_tokens,
                cached_input_tokens: row.cached_input_tokens,
                cost_usd: row.cost_usd.map(round_usd),
                created_at_ms: row.created_at_ms,
            }
        })
        .collect();

    Ok(UsageSummaryResult {
        range: params.range,
        kpis,
        buckets,
        by_instance,
        by_model,
        recent_logs,
        available_models,
        synced_at_ms,
    })
}
