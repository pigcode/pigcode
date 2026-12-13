//! Per-run token & cost telemetry persistence (`run_usage` table), cached external CLI usage
//! records (`external_usage_records` / `usage_sync_state`), and dashboard rollups (`usage.summary`).

use std::collections::{BTreeSet, HashMap};

use chrono::{Datelike, Duration as ChronoDuration, Local, LocalResult, TimeZone, Timelike};
use pigcode_protocol::methods::{UsageSummaryParams, UsageSummaryResult};
use pigcode_protocol::{
    AgentLocalUsageSummary, AgentModelUsageSummary, RunId, ThreadContextUsage,
    ThreadContextUsageSource, ThreadId, UsageBucketSlice, UsageInstanceBreakdown, UsageKpiSummary,
    UsageLogEntry, UsageLogSortBy, UsageModelBreakdown, UsageRange, UsageTimeBucket,
};
use rusqlite::{Connection, TransactionBehavior, params};

use super::StorageError;

/// Rolling 24-hour window in milliseconds for `today_*` rollups.
pub const ROLLING_DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Rolling 7-day window in milliseconds for `week_*` rollups.
pub const ROLLING_WEEK_MS: i64 = 7 * ROLLING_DAY_MS;

/// Maximum number of per-model summaries returned in [`AgentLocalUsageSummary::by_model`].
pub const MAX_BY_MODEL_SUMMARY: usize = 5;

/// Default page size for paginated invocation logs returned in [`UsageSummaryResult::recent_logs`].
pub const DEFAULT_USAGE_PAGE_SIZE: u32 = 25;

/// Hard upper bound per page for [`UsageSummaryParams::page_size`].
pub const MAX_USAGE_PAGE_SIZE: u32 = 100;

/// The v1 Claude and ACP adapters store cache reads and writes together in
/// run_usage.cached_input_tokens. All other adapters store only cache reads.
/// Decode at the storage boundary, before summing tokens or matching CLI logs.
fn run_cache_reads(agent_id: &str, cached: u64, writes: u64) -> u64 {
    match agent_id {
        "claude" | "acp" => cached.saturating_sub(writes),
        _ => cached,
    }
}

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
    pub cache_creation_tokens: u64,
    pub reasoning_tokens: u64,
    pub context_used_tokens: Option<u64>,
    pub context_window: Option<u64>,
    pub last_input_tokens: Option<u64>,
    pub last_cache_read_tokens: Option<u64>,
    pub last_cache_creation_tokens: Option<u64>,
    pub last_output_tokens: Option<u64>,
    pub last_reasoning_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub created_at_ms: i64,
}

/// Single cached external CLI usage record (Claude JSONL, OpenCode SQLite, Codex JSONL/.zst, Antigravity DB).
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalUsageRecord {
    pub record_key: String,
    pub instance_id: String,
    pub provider_kind: String,
    pub model_id: String,
    /// Fresh (uncached, non-cache-write) input tokens.
    pub input_tokens: u64,
    /// Output tokens (inclusive of reasoning/thinking tokens where reported).
    pub output_tokens: u64,
    /// Cache read tokens.
    pub cached_input_tokens: u64,
    /// Cache creation (write) tokens.
    pub cache_creation_tokens: u64,
    /// Reasoning / thinking tokens (subset of `output_tokens`).
    pub reasoning_tokens: u64,
    pub cost_usd: Option<f64>,
    pub input_cost_usd: Option<f64>,
    pub output_cost_usd: Option<f64>,
    pub cache_read_cost_usd: Option<f64>,
    pub cache_creation_cost_usd: Option<f64>,
    pub latency_ms: Option<u64>,
    pub first_token_ms: Option<u64>,
    pub output_tps: Option<f64>,
    pub session_id: Option<String>,
    pub data_source: Option<String>,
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

    let opt_u64 = |v: Option<u64>| v.map(|n| i64::try_from(n).unwrap_or(i64::MAX));
    conn.execute(
        "INSERT OR REPLACE INTO run_usage (
            run_id, thread_id, instance_id, agent_id, model_id,
            input_tokens, output_tokens, cached_input_tokens,
            cache_creation_tokens, reasoning_tokens,
            context_used_tokens, context_window,
            last_input_tokens, last_cache_read_tokens, last_cache_creation_tokens,
            last_output_tokens, last_reasoning_tokens,
            cost_usd, created_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
        params![
            record.run_id.0,
            record.thread_id.0,
            instance_id,
            record.agent_id.trim(),
            clean_model,
            i64::try_from(record.input_tokens).unwrap_or(i64::MAX),
            i64::try_from(record.output_tokens).unwrap_or(i64::MAX),
            i64::try_from(record.cached_input_tokens).unwrap_or(i64::MAX),
            i64::try_from(record.cache_creation_tokens).unwrap_or(i64::MAX),
            i64::try_from(record.reasoning_tokens).unwrap_or(i64::MAX),
            opt_u64(record.context_used_tokens),
            opt_u64(record.context_window),
            opt_u64(record.last_input_tokens),
            opt_u64(record.last_cache_read_tokens),
            opt_u64(record.last_cache_creation_tokens),
            opt_u64(record.last_output_tokens),
            opt_u64(record.last_reasoning_tokens),
            clean_cost,
            record.created_at_ms,
        ],
    )?;
    Ok(())
}

/// Infers a well-known model's context window size (in tokens) from its identifier when the
/// adapter or model catalog did not supply one explicitly.
#[must_use]
pub fn infer_model_context_window(model_id: &str) -> Option<u64> {
    let raw = model_id.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }
    let m = raw.rsplit('/').next().unwrap_or(&raw);
    if m.contains("[1m]") || m.ends_with("-1m") || m.contains("1000k") {
        return Some(1_000_000);
    }
    if m.contains("claude") {
        if m.contains("1m")
            || m.contains("claude-opus-5")
            || m.contains("claude-sonnet-5")
            || m.contains("claude-haiku-5")
            || m.contains("claude-fable-5")
        {
            return Some(1_000_000);
        }
        return Some(200_000);
    }
    if m.contains("gemini") {
        if m.contains("1.5-pro") {
            return Some(2_000_000);
        }
        return Some(1_000_000);
    }
    if m.contains("gpt-6") || m.contains("gpt-5.5") || m.contains("gpt-5.6") {
        return Some(1_050_000);
    }
    if m.contains("gpt-4.1") {
        return Some(1_047_576);
    }
    if m.contains("gpt-5") {
        return Some(400_000);
    }
    if m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
        || m.contains("-o3")
        || m.contains("-o4")
    {
        return Some(200_000);
    }
    if m.contains("gpt-4o") || m.contains("gpt-4-turbo") || m.contains("chatgpt-4o") {
        return Some(128_000);
    }
    if m.contains("deepseek") {
        if m.contains("deepseek-v4") || m.contains("deepseek-flash") {
            return Some(1_048_576);
        }
        return Some(128_000);
    }
    if m.contains("qwen") {
        if m.contains("qwen3.7") || m.contains("qwen3.8") {
            return Some(1_000_000);
        }
        if m.contains("qwen3-coder")
            || m.contains("qwen3.5")
            || m.contains("qwen3.6")
            || m.contains("256k")
        {
            return Some(262_144);
        }
        return Some(131_072);
    }
    if m.contains("glm") {
        if m.contains("glm-5.2") || m.contains("glm-5.3") || m.contains("glm-5.4") {
            return Some(1_000_000);
        }
        if m.contains("glm-5")
            || m.contains("glm-4.5")
            || m.contains("glm-4.6")
            || m.contains("glm-4.7")
        {
            return Some(200_000);
        }
        return Some(128_000);
    }
    if m.contains("kimi") || m.contains("moonshot") {
        if m.contains("k3") {
            return Some(1_048_576);
        }
        if m.contains("k2") {
            return Some(262_144);
        }
        return Some(128_000);
    }
    if m.contains("minimax") {
        if m.contains("m2") {
            return Some(204_800);
        }
        return Some(1_000_000);
    }
    if m.contains("grok-4.6") || m.contains("grok-4.7") {
        return Some(500_000);
    }
    if m.contains("grok-4") {
        return Some(256_000);
    }
    if m.contains("grok-3") {
        return Some(131_072);
    }
    if m.contains("llama-4") || m.contains("llama4") {
        return Some(1_000_000);
    }
    if m.contains("llama-3") || m.contains("llama3") {
        return Some(128_000);
    }
    if m.contains("step-5")
        || m.contains("longcat-2")
        || m.starts_with("beam-")
        || m.starts_with("hy4")
        || m.contains("mimo-v2-pro")
        || m.contains("mimo-v2.5-pro")
        || m.contains("mimo-v2.6")
    {
        return Some(1_048_576);
    }
    if m.contains("flint-40b")
        || m.starts_with("iceman")
        || m.starts_with("hy3")
        || m.contains("mimo-v2")
    {
        return Some(262_144);
    }
    if m == "big-pickle" {
        return Some(200_000);
    }
    None
}

struct RunUsageThreadRow {
    model_id: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
    cache_creation_tokens: u64,
    reasoning_tokens: u64,
    context_used_tokens: Option<u64>,
    context_window: Option<u64>,
    last_input_tokens: Option<u64>,
    last_cache_read_tokens: Option<u64>,
    last_cache_creation_tokens: Option<u64>,
    last_output_tokens: Option<u64>,
    last_reasoning_tokens: Option<u64>,
    cost_usd: Option<f64>,
    created_at_ms: i64,
}

struct ExternalSessionRow {
    provider_kind: String,
    model_id: String,
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
    cache_creation_tokens: u64,
    reasoning_tokens: u64,
    cost_usd: Option<f64>,
    created_at_ms: i64,
}

/// Computes current context window occupancy and cumulative token/cost totals for a single thread.
///
/// Prefers persisted Pigcode `run_usage` rows when they are at least as recent as locally indexed
/// `external_usage_records` for the thread's native agent session(s); otherwise backfills from
/// `external_usage_records` so existing historical threads and ACP agents without live `usage_update`
/// show accurate real token details immediately.
pub(crate) fn get_thread_context_usage_conn(
    conn: &Connection,
    thread_id: &ThreadId,
) -> Result<Option<ThreadContextUsage>, StorageError> {
    let to_u64 = |v: i64| u64::try_from(v.max(0)).unwrap_or(0);
    let opt_u64 = |v: Option<i64>| v.and_then(|n| (n >= 0).then_some(n as u64));

    let (thread_model_id, thread_agent_hint): (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT last_model_id, COALESCE(last_agent_id, default_agent_id)
             FROM threads WHERE id = ?1",
            params![thread_id.0],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .ok()
        .map_or((None, None), |(m, a)| {
            (
                m.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
                a.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
            )
        });

    let mut run_stmt = conn.prepare(
        "SELECT model_id, input_tokens, output_tokens, cached_input_tokens,
                cache_creation_tokens, reasoning_tokens,
                context_used_tokens, context_window,
                last_input_tokens, last_cache_read_tokens, last_cache_creation_tokens,
                last_output_tokens, last_reasoning_tokens,
                cost_usd, created_at_ms, agent_id
         FROM run_usage
         WHERE thread_id = ?1
         ORDER BY created_at_ms ASC",
    )?;
    let run_rows: Vec<RunUsageThreadRow> = run_stmt
        .query_map(params![thread_id.0], |row| {
            let writes = to_u64(row.get(4)?);
            Ok(RunUsageThreadRow {
                model_id: row.get::<_, Option<String>>(0)?,
                input_tokens: to_u64(row.get::<_, i64>(1)?),
                output_tokens: to_u64(row.get::<_, i64>(2)?),
                cached_input_tokens: run_cache_reads(
                    &row.get::<_, String>(15)?,
                    to_u64(row.get(3)?),
                    writes,
                ),
                cache_creation_tokens: writes,
                reasoning_tokens: to_u64(row.get::<_, i64>(5)?),
                context_used_tokens: opt_u64(row.get::<_, Option<i64>>(6)?),
                context_window: opt_u64(row.get::<_, Option<i64>>(7)?),
                last_input_tokens: opt_u64(row.get::<_, Option<i64>>(8)?),
                last_cache_read_tokens: opt_u64(row.get::<_, Option<i64>>(9)?),
                last_cache_creation_tokens: opt_u64(row.get::<_, Option<i64>>(10)?),
                last_output_tokens: opt_u64(row.get::<_, Option<i64>>(11)?),
                last_reasoning_tokens: opt_u64(row.get::<_, Option<i64>>(12)?),
                cost_usd: row
                    .get::<_, Option<f64>>(13)?
                    .filter(|c| c.is_finite() && *c >= 0.0),
                created_at_ms: row.get::<_, i64>(14)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut sess_stmt = conn.prepare(
        "SELECT DISTINCT native_session_id
         FROM agent_sessions
         WHERE thread_id = ?1
           AND native_session_id IS NOT NULL
           AND TRIM(native_session_id) != ''",
    )?;
    let session_ids: Vec<String> = sess_stmt
        .query_map(params![thread_id.0], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;

    let mut ext_rows: Vec<ExternalSessionRow> = Vec::new();
    if !session_ids.is_empty() {
        let mut ext_stmt = conn.prepare(
            "SELECT provider_kind, model_id, input_tokens, output_tokens, cached_input_tokens,
                    cache_creation_tokens, reasoning_tokens, cost_usd, created_at_ms
             FROM external_usage_records
             WHERE session_id = ?1
             ORDER BY created_at_ms ASC",
        )?;
        for sid in &session_ids {
            let mut rows = ext_stmt
                .query_map(params![sid], |row| {
                    Ok(ExternalSessionRow {
                        provider_kind: row.get::<_, String>(0)?,
                        model_id: row.get::<_, String>(1)?,
                        input_tokens: to_u64(row.get::<_, i64>(2)?),
                        output_tokens: to_u64(row.get::<_, i64>(3)?),
                        cached_input_tokens: to_u64(row.get::<_, i64>(4)?),
                        cache_creation_tokens: to_u64(row.get::<_, i64>(5)?),
                        reasoning_tokens: to_u64(row.get::<_, i64>(6)?),
                        cost_usd: row
                            .get::<_, Option<f64>>(7)?
                            .filter(|c| c.is_finite() && *c >= 0.0),
                        created_at_ms: row.get::<_, i64>(8)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            ext_rows.append(&mut rows);
        }
        ext_rows.sort_by_key(|r| r.created_at_ms);
    }

    let use_run_usage = match (run_rows.last(), ext_rows.last()) {
        (Some(run_last), Some(ext_last)) => {
            run_last.created_at_ms >= ext_last.created_at_ms.saturating_sub(5_000)
        }
        (Some(_), None) => true,
        (None, _) => false,
    };

    if use_run_usage && let Some(last) = run_rows.last() {
        let mut last_input = last.last_input_tokens.unwrap_or(last.input_tokens);
        let mut last_cache_creation = last
            .last_cache_creation_tokens
            .unwrap_or(last.cache_creation_tokens);
        let mut last_cache_read = last
            .last_cache_read_tokens
            .unwrap_or(last.cached_input_tokens);
        let mut last_output = last.last_output_tokens.unwrap_or(last.output_tokens);
        let mut last_reasoning = last.last_reasoning_tokens.unwrap_or(last.reasoning_tokens);
        let mut context_used = last.context_used_tokens.unwrap_or_else(|| {
            last_input
                .saturating_add(last_cache_read)
                .saturating_add(last_cache_creation)
        });

        // Self-heal legacy Claude multi-call rows (or multi-call rows with unknown stream context)
        // where `run_usage` previously fell back to storing the cumulative sum across all tool
        // roundtrips instead of the final single-request window occupancy.
        let looks_like_legacy_cumulative = last.last_cache_creation_tokens.is_none()
            && last.last_input_tokens == Some(last.input_tokens)
            && last.last_cache_read_tokens == Some(last.cached_input_tokens)
            && context_used > 0;
        let missing_single_call_context =
            last.context_used_tokens.is_none() && last.last_input_tokens.is_none();
        if (looks_like_legacy_cumulative || missing_single_call_context) && !session_ids.is_empty()
        {
            let ext_candidate = ext_rows.last().and_then(|ext| {
                let ext_ctx = ext
                    .input_tokens
                    .saturating_add(ext.cached_input_tokens)
                    .saturating_add(ext.cache_creation_tokens);
                (ext_ctx > 0 && (missing_single_call_context || ext_ctx < context_used)).then_some(
                    (
                        ext_ctx,
                        ext.input_tokens,
                        ext.cached_input_tokens,
                        ext.cache_creation_tokens,
                        ext.output_tokens,
                        ext.reasoning_tokens,
                    ),
                )
            });
            if let Some((ctx, inp, cr, cc, out, reas)) = ext_candidate {
                context_used = ctx;
                last_input = inp;
                last_cache_read = cr;
                last_cache_creation = cc;
                last_output = out;
                last_reasoning = reas;
            } else if let Some(recovered) = session_ids.iter().rev().find_map(|sid| {
                crate::agents::claude::normalize::read_last_claude_session_context_usage(sid)
            }) && let Some(rec_ctx) = recovered.context_used_tokens.filter(|&v| v > 0)
                && (missing_single_call_context || rec_ctx < context_used)
            {
                context_used = rec_ctx;
                last_input = recovered.last_input_tokens.unwrap_or(0);
                last_cache_read = recovered.last_cache_read_tokens.unwrap_or(0);
                last_cache_creation = recovered.last_cache_creation_tokens.unwrap_or(0);
                last_output = recovered.last_output_tokens.unwrap_or(last_output);
            }
        }

        let mut total_input = 0_u64;
        let mut total_output = 0_u64;
        let mut cost_sum = 0.0_f64;
        let mut has_cost = false;
        for r in &run_rows {
            total_input = total_input
                .saturating_add(r.input_tokens)
                .saturating_add(r.cached_input_tokens)
                .saturating_add(r.cache_creation_tokens);
            total_output = total_output.saturating_add(r.output_tokens);
            if let Some(c) = r.cost_usd {
                cost_sum += c;
                has_cost = true;
            }
        }

        let run_model_id = last
            .model_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let model_id = run_model_id.clone().or_else(|| thread_model_id.clone());
        let context_window = last.context_window.filter(|&w| w > 0).or_else(|| {
            let mut candidates: Vec<&str> = Vec::with_capacity(2);
            // Prefer provider-qualified thread model ID when run row recorded only a bare model name.
            if let Some(ref tm) = thread_model_id
                && tm.contains('/')
            {
                candidates.push(tm.as_str());
            }
            if let Some(ref m) = model_id
                && !candidates.contains(&m.as_str())
            {
                candidates.push(m.as_str());
            }
            super::model_limits::resolve_thread_model_context_window(
                &candidates,
                thread_agent_hint.as_deref(),
                None,
            )
        });

        return Ok(Some(ThreadContextUsage {
            prompt_cache_expires_at_ms: None,
            context_used_tokens: context_used,
            context_window,
            last_input_tokens: last_input,
            last_cache_read_tokens: last_cache_read,
            last_cache_creation_tokens: last_cache_creation,
            last_output_tokens: last_output,
            last_reasoning_tokens: last_reasoning,
            turn_count: u32::try_from(run_rows.len()).unwrap_or(u32::MAX),
            total_input_tokens: total_input,
            total_output_tokens: total_output,
            total_cost_usd: has_cost.then_some(cost_sum),
            model_id,
            source: ThreadContextUsageSource::RunUsage,
            updated_at_ms: Some(last.created_at_ms),
        }));
    }

    if let Some(last) = ext_rows.last() {
        let context_used = last
            .input_tokens
            .saturating_add(last.cached_input_tokens)
            .saturating_add(last.cache_creation_tokens);

        let mut total_input = 0_u64;
        let mut total_output = 0_u64;
        let mut cost_sum = 0.0_f64;
        let mut has_cost = false;
        for r in &ext_rows {
            total_input = total_input
                .saturating_add(r.input_tokens)
                .saturating_add(r.cached_input_tokens)
                .saturating_add(r.cache_creation_tokens);
            total_output = total_output.saturating_add(r.output_tokens);
            if let Some(c) = r.cost_usd {
                cost_sum += c;
                has_cost = true;
            }
        }

        let ext_model_id = Some(last.model_id.trim())
            .filter(|s| !s.is_empty() && *s != "unknown")
            .map(ToOwned::to_owned);
        let model_id = ext_model_id.clone().or_else(|| thread_model_id.clone());
        let mut candidates: Vec<&str> = Vec::with_capacity(2);
        if let Some(ref tm) = thread_model_id
            && tm.contains('/')
        {
            candidates.push(tm.as_str());
        }
        if let Some(ref m) = model_id
            && !candidates.contains(&m.as_str())
        {
            candidates.push(m.as_str());
        }
        let provider_hint = Some(last.provider_kind.trim())
            .filter(|s| !s.is_empty())
            .or(thread_agent_hint.as_deref());
        let context_window = super::model_limits::resolve_thread_model_context_window(
            &candidates,
            provider_hint,
            None,
        );

        return Ok(Some(ThreadContextUsage {
            prompt_cache_expires_at_ms: None,
            context_used_tokens: context_used,
            context_window,
            last_input_tokens: last.input_tokens,
            last_cache_read_tokens: last.cached_input_tokens,
            last_cache_creation_tokens: last.cache_creation_tokens,
            last_output_tokens: last.output_tokens,
            last_reasoning_tokens: last.reasoning_tokens,
            turn_count: u32::try_from(ext_rows.len()).unwrap_or(u32::MAX),
            total_input_tokens: total_input,
            total_output_tokens: total_output,
            total_cost_usd: has_cost.then_some(cost_sum),
            model_id,
            source: ThreadContextUsageSource::SessionLog,
            updated_at_ms: Some(last.created_at_ms),
        }));
    }

    Ok(None)
}

/// Aggregates `today` (last 24h), `week` (last 7d), `total`, and top-5 per-model token/cost stats
/// for a single `instance_id` as of `now_ms`.
pub(crate) fn summarize_instance_usage_conn(
    conn: &Connection,
    instance_id: &str,
    now_ms: i64,
) -> Result<AgentLocalUsageSummary, StorageError> {
    let iid = instance_id.trim();
    let day_cutoff = now_ms.saturating_sub(ROLLING_DAY_MS);
    let week_cutoff = now_ms.saturating_sub(ROLLING_WEEK_MS);

    let mut summary = AgentLocalUsageSummary::default();
    let mut today_cost_sum = 0.0_f64;
    let mut today_has_cost = false;
    let mut week_cost_sum = 0.0_f64;
    let mut week_has_cost = false;
    let mut total_cost_sum = 0.0_f64;
    let mut total_has_cost = false;

    // model_id -> (total_tokens, turns, cost_sum, has_cost)
    let mut by_model_map: HashMap<String, (u64, u64, f64, bool)> = HashMap::new();
    // Dedup index from `run_usage`: total_tokens -> Vec<(norm_model, ts, consumed)>
    let mut run_dedup: HashMap<u64, Vec<(String, i64, bool)>> = HashMap::new();

    let mut accumulate = |model_id: Option<&str>,
                          input: u64,
                          output: u64,
                          cached: u64,
                          cache_create: u64,
                          cost: Option<f64>,
                          created_at_ms: i64| {
        let row_tokens = input
            .saturating_add(output)
            .saturating_add(cached)
            .saturating_add(cache_create);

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
            summary.today_cached_tokens = summary
                .today_cached_tokens
                .saturating_add(cached)
                .saturating_add(cache_create);
            summary.today_tokens = summary.today_tokens.saturating_add(row_tokens);
            summary.today_turns = summary.today_turns.saturating_add(1);
            if let Some(c) = cost {
                today_cost_sum += c;
                today_has_cost = true;
            }
        }

        if let Some(model) = model_id.map(str::trim).filter(|s| !s.is_empty()) {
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
    };

    // 1. Pigcode-native `run_usage` rows for this instance.
    {
        let mut stmt = conn.prepare(
            "SELECT model_id, input_tokens, output_tokens, cached_input_tokens,
                    cache_creation_tokens, cost_usd, created_at_ms, agent_id
             FROM run_usage
             WHERE instance_id = ?1",
        )?;
        let rows = stmt.query_map(params![iid], |row| {
            let model_id: Option<String> = row.get(0)?;
            let input_tokens: i64 = row.get(1)?;
            let output_tokens: i64 = row.get(2)?;
            let cached_tokens: i64 = row.get(3)?;
            let cache_creation: i64 = row.get(4)?;
            let cost_usd: Option<f64> = row.get(5)?;
            let created_at_ms: i64 = row.get(6)?;
            Ok((
                model_id,
                u64::try_from(input_tokens.max(0)).unwrap_or(0),
                u64::try_from(output_tokens.max(0)).unwrap_or(0),
                run_cache_reads(
                    &row.get::<_, String>(7)?,
                    cached_tokens.max(0) as u64,
                    cache_creation.max(0) as u64,
                ),
                u64::try_from(cache_creation.max(0)).unwrap_or(0),
                cost_usd.filter(|c| c.is_finite() && *c >= 0.0),
                created_at_ms,
            ))
        })?;
        for row in rows {
            let (model_id, input, output, cached, cache_create, cost, created_at_ms) = row?;
            let total = input
                .saturating_add(output)
                .saturating_add(cached)
                .saturating_add(cache_create);
            let norm = model_id
                .as_deref()
                .map(normalize_model_for_dedup)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".to_owned());
            run_dedup
                .entry(total)
                .or_default()
                .push((norm, created_at_ms, false));
            accumulate(
                model_id.as_deref(),
                input,
                output,
                cached,
                cache_create,
                cost,
                created_at_ms,
            );
        }
    }

    // 2. Synced `external_usage_records` for this instance (deduplicated against `run_usage`).
    {
        let mut stmt = conn.prepare(
            "SELECT model_id, input_tokens, output_tokens, cached_input_tokens,
                    cache_creation_tokens, cost_usd, created_at_ms
             FROM external_usage_records
             WHERE instance_id = ?1",
        )?;
        let rows = stmt.query_map(params![iid], |row| {
            let model_id: String = row.get(0)?;
            let input_tokens: i64 = row.get(1)?;
            let output_tokens: i64 = row.get(2)?;
            let cached_tokens: i64 = row.get(3)?;
            let cache_creation: i64 = row.get(4)?;
            let cost_usd: Option<f64> = row.get(5)?;
            let created_at_ms: i64 = row.get(6)?;
            Ok((
                model_id,
                u64::try_from(input_tokens.max(0)).unwrap_or(0),
                u64::try_from(output_tokens.max(0)).unwrap_or(0),
                u64::try_from(cached_tokens.max(0)).unwrap_or(0),
                u64::try_from(cache_creation.max(0)).unwrap_or(0),
                cost_usd.filter(|c| c.is_finite() && *c >= 0.0),
                created_at_ms,
            ))
        })?;
        for row in rows {
            let (model_id, input, output, cached, cache_create, cost, created_at_ms) = row?;
            let total = input
                .saturating_add(output)
                .saturating_add(cached)
                .saturating_add(cache_create);
            let norm = normalize_model_for_dedup(&model_id);
            let mut is_dup = false;
            if let Some(candidates) = run_dedup.get_mut(&total) {
                for (run_model, run_ts, consumed) in candidates.iter_mut() {
                    if *consumed {
                        continue;
                    }
                    let model_ok = *run_model == "unknown"
                        || norm == "unknown"
                        || norm.is_empty()
                        || *run_model == norm;
                    if model_ok && (*run_ts - created_at_ms).abs() <= 120_000 {
                        *consumed = true;
                        is_dup = true;
                        break;
                    }
                }
            }
            if !is_dup {
                accumulate(
                    Some(model_id.as_str()),
                    input,
                    output,
                    cached,
                    cache_create,
                    cost,
                    created_at_ms,
                );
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

#[must_use]
fn round_1dp(val: f64) -> f64 {
    if !val.is_finite() {
        return 0.0;
    }
    (val * 10.0).round() / 10.0
}

fn clean_opt_nonneg(val: Option<f64>) -> Option<f64> {
    val.filter(|c| c.is_finite() && *c >= 0.0)
}

fn clean_opt_pos(val: Option<f64>) -> Option<f64> {
    val.filter(|c| c.is_finite() && *c > 0.0)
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
                input_tokens, output_tokens, cached_input_tokens,
                cache_creation_tokens, reasoning_tokens,
                cost_usd, input_cost_usd, output_cost_usd,
                cache_read_cost_usd, cache_creation_cost_usd,
                latency_ms, first_token_ms, output_tps,
                session_id, data_source, created_at_ms
             ) VALUES (
                ?1, ?2, ?3, ?4,
                ?5, ?6, ?7,
                ?8, ?9,
                ?10, ?11, ?12,
                ?13, ?14,
                ?15, ?16, ?17,
                ?18, ?19, ?20
             )",
        )?;
        for rec in records {
            stmt.execute(params![
                rec.record_key,
                rec.instance_id,
                rec.provider_kind,
                rec.model_id,
                i64::try_from(rec.input_tokens).unwrap_or(i64::MAX),
                i64::try_from(rec.output_tokens).unwrap_or(i64::MAX),
                i64::try_from(rec.cached_input_tokens).unwrap_or(i64::MAX),
                i64::try_from(rec.cache_creation_tokens).unwrap_or(i64::MAX),
                i64::try_from(rec.reasoning_tokens).unwrap_or(i64::MAX),
                clean_opt_nonneg(rec.cost_usd),
                clean_opt_nonneg(rec.input_cost_usd),
                clean_opt_nonneg(rec.output_cost_usd),
                clean_opt_nonneg(rec.cache_read_cost_usd),
                clean_opt_nonneg(rec.cache_creation_cost_usd),
                rec.latency_ms.and_then(|v| i64::try_from(v).ok()),
                rec.first_token_ms.and_then(|v| i64::try_from(v).ok()),
                clean_opt_pos(rec.output_tps),
                rec.session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                rec.data_source
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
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
    cache_creation_tokens: u64,
    reasoning_tokens: u64,
    cost_usd: Option<f64>,
    input_cost_usd: Option<f64>,
    output_cost_usd: Option<f64>,
    cache_read_cost_usd: Option<f64>,
    cache_creation_cost_usd: Option<f64>,
    latency_ms: Option<u64>,
    first_token_ms: Option<u64>,
    output_tps: Option<f64>,
    session_id: Option<String>,
    data_source: Option<String>,
    created_at_ms: i64,
}

impl MergedUsageRow {
    fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cached_input_tokens)
            .saturating_add(self.cache_creation_tokens)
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
    lower.rsplit('/').next().unwrap_or(&lower).to_owned()
}

fn local_day_start_ms(now_ms: i64, offset_days: i64) -> i64 {
    let dt = Local
        .timestamp_millis_opt(now_ms)
        .single()
        .unwrap_or_else(Local::now);
    let Some(target_date) = dt
        .date_naive()
        .checked_add_signed(ChronoDuration::days(offset_days))
    else {
        return now_ms.saturating_add(offset_days.saturating_mul(ROLLING_DAY_MS));
    };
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

fn build_hourly_buckets(start_ms: i64, end_ms: i64, multi_day: bool) -> Vec<BucketSpec> {
    let hour_ms = 60 * 60 * 1000_i64;
    let mut specs = Vec::new();
    let mut cursor = start_ms;
    while cursor < end_ms && specs.len() < 48 {
        let next = cursor.saturating_add(hour_ms).min(end_ms);
        let dt = Local
            .timestamp_millis_opt(cursor)
            .single()
            .unwrap_or_else(Local::now);
        let label = if multi_day {
            format!(
                "{:02}-{:02} {:02}:{:02}",
                dt.month(),
                dt.day(),
                dt.hour(),
                dt.minute()
            )
        } else {
            format!("{:02}:{:02}", dt.hour(), dt.minute())
        };
        specs.push((cursor, next, label));
        if next <= cursor {
            break;
        }
        cursor = next;
    }
    specs
}

fn build_day_span_buckets(start_ms: i64, end_ms: i64) -> Vec<BucketSpec> {
    let first_day = local_day_start_ms(start_ms, 0);
    let span_days = ((end_ms - first_day + ROLLING_DAY_MS - 1) / ROLLING_DAY_MS).max(1);
    let step_days = if span_days <= 45 {
        1
    } else {
        ((span_days + 39) / 40).max(7)
    };
    let mut specs = Vec::new();
    let mut cursor = first_day;
    while cursor < end_ms && specs.len() < 48 {
        // Local days can be 23 or 25 hours across a daylight-saving transition.
        let next = local_day_start_ms(cursor, step_days).min(end_ms);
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
    specs
}

fn build_recent_days_window(now_ms: i64, days: i64) -> TimeBucketWindow {
    let tomorrow_start = local_day_start_ms(now_ms, 1);
    let mut specs = Vec::with_capacity(usize::try_from(days).unwrap_or(7));
    for d in -(days - 1)..=0_i64 {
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

fn build_time_buckets(
    range: UsageRange,
    custom_start_ms: Option<i64>,
    custom_end_ms: Option<i64>,
    now_ms: i64,
    min_row_ms: Option<i64>,
) -> TimeBucketWindow {
    let today_start = local_day_start_ms(now_ms, 0);
    let tomorrow_start = local_day_start_ms(now_ms, 1);

    match range {
        UsageRange::Today => {
            let specs = build_hourly_buckets(today_start, tomorrow_start, false);
            (Some(today_start), Some(tomorrow_start), specs)
        }
        UsageRange::Last24Hours => {
            // Anchor all 24 intervals to the same rolling boundary as the SQL
            // query. Extend the last exclusive bound to include the sample at now.
            let start = now_ms.saturating_sub(ROLLING_DAY_MS);
            let end = now_ms.saturating_add(1);
            let mut specs = build_hourly_buckets(start, now_ms, false);
            if let Some(last) = specs.last_mut() {
                last.1 = end;
            }
            (Some(start), Some(end), specs)
        }
        UsageRange::Last7Days => build_recent_days_window(now_ms, 7),
        UsageRange::Last14Days => build_recent_days_window(now_ms, 14),
        UsageRange::Last30Days => build_recent_days_window(now_ms, 30),
        UsageRange::Custom => {
            let start_ms = custom_start_ms.unwrap_or(today_start);
            let end_ms = custom_end_ms.unwrap_or_else(|| now_ms.saturating_add(1));
            let span_ms = end_ms.saturating_sub(start_ms);
            let specs = if span_ms <= 36 * 60 * 60 * 1000_i64 {
                let hour_ms = 60 * 60 * 1000_i64;
                let aligned_start = start_ms.div_euclid(hour_ms) * hour_ms;
                let multi_day = local_day_start_ms(start_ms, 0)
                    != local_day_start_ms(end_ms.saturating_sub(1), 0);
                build_hourly_buckets(aligned_start, end_ms, multi_day)
            } else {
                build_day_span_buckets(start_ms, end_ms)
            };
            (Some(start_ms), Some(end_ms), specs)
        }
        UsageRange::All => {
            let Some(earliest) = min_row_ms else {
                return (None, None, Vec::new());
            };
            let specs = build_day_span_buckets(earliest, tomorrow_start);
            (None, None, specs)
        }
    }
}

#[derive(Default)]
struct BucketAcc {
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
    cache_creation_tokens: u64,
    total_tokens: u64,
    cost_usd: f64,
    turns: u64,
    slices: HashMap<String, (String, u64, f64)>,
}

#[derive(Default)]
struct InstUsageAcc {
    provider_kind: String,
    input: u64,
    output: u64,
    cached: u64,
    cache_creation: u64,
    turns: u64,
    cost: f64,
    has_cost: bool,
    latency_sum: f64,
    latency_count: u64,
    tps_sum: f64,
    tps_count: u64,
}

#[derive(Default)]
struct ModelUsageAcc {
    input: u64,
    output: u64,
    cached: u64,
    cache_creation: u64,
    turns: u64,
    cost: f64,
    has_cost: bool,
    latency_sum: f64,
    latency_count: u64,
    tps_sum: f64,
    tps_count: u64,
}

/// Queries merged (`run_usage` + `external_usage_records` deduplicated) dashboard summary,
/// time-series buckets, per-instance & per-model rollups, and sorted/paginated invocation logs.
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

    if params.range == UsageRange::Custom {
        let start = params
            .start_ms
            .unwrap_or_else(|| local_day_start_ms(now_ms, 0));
        let end = params.end_ms.unwrap_or_else(|| now_ms.saturating_add(1));
        if start < 0 || end <= start || chrono::DateTime::from_timestamp_millis(end).is_none() {
            return Err(StorageError::InvalidInput(
                "用量查询的时间范围无效，结束时间须晚于开始时间".into(),
            ));
        }
    }
    let (range_start_ms, range_end_ms, _) =
        build_time_buckets(params.range, params.start_ms, params.end_ms, now_ms, None);
    let min_ts = range_start_ms.unwrap_or(0);
    let max_ts = range_end_ms.unwrap_or(i64::MAX);

    // 1. Load Pigcode-native `run_usage` rows in window.
    let mut run_rows: Vec<MergedUsageRow> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT run_id, thread_id, instance_id, agent_id, model_id,
                    input_tokens, output_tokens, cached_input_tokens, cost_usd, created_at_ms,
                    cache_creation_tokens, reasoning_tokens
             FROM run_usage
             WHERE created_at_ms >= ?1 AND created_at_ms < ?2",
        )?;
        let rows = stmt.query_map(params![min_ts, max_ts], |row| {
            let run_id: String = row.get(0)?;
            let thread_id: String = row.get(1)?;
            let instance_id: String = row.get(2)?;
            let agent_id: String = row.get(3)?;
            let model_id: Option<String> = row.get(4)?;
            let input_tokens: i64 = row.get(5)?;
            let output_tokens: i64 = row.get(6)?;
            let cached_tokens: i64 = row.get(7)?;
            let cost_usd: Option<f64> = row.get(8)?;
            let created_at_ms: i64 = row.get(9)?;
            let writes = row.get::<_, i64>(10)?.max(0) as u64;
            let reasoning = row.get::<_, i64>(11)?.max(0) as u64;
            let provider_kind = meta_by_id
                .get(instance_id.as_str())
                .map(|m| m.provider_kind.clone())
                .unwrap_or_else(|| infer_provider_kind_fallback(&instance_id, &agent_id));
            Ok(MergedUsageRow {
                id: format!("run:{run_id}"),
                instance_id,
                provider_kind,
                model_id: model_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown")
                    .to_owned(),
                input_tokens: input_tokens.max(0) as u64,
                output_tokens: output_tokens.max(0) as u64,
                cached_input_tokens: run_cache_reads(
                    &agent_id,
                    cached_tokens.max(0) as u64,
                    writes,
                ),
                cache_creation_tokens: writes,
                reasoning_tokens: reasoning,
                cost_usd: clean_opt_nonneg(cost_usd),
                input_cost_usd: None,
                output_cost_usd: None,
                cache_read_cost_usd: None,
                cache_creation_cost_usd: None,
                latency_ms: None,
                first_token_ms: None,
                output_tps: None,
                session_id: (!thread_id.trim().is_empty()).then_some(thread_id),
                data_source: Some("pigcode_run".to_owned()),
                created_at_ms,
            })
        })?;
        for row in rows {
            run_rows.push(row?);
        }
    }

    // Build deduplication index from `run_usage`: (instance_id, total_tokens) -> Vec<(norm_model, ts, consumed)>
    type RunDedupEntry = (String, i64, bool);
    let mut run_dedup: HashMap<(String, u64), Vec<RunDedupEntry>> = HashMap::new();
    for r in &run_rows {
        run_dedup
            .entry((r.instance_id.clone(), r.total_tokens()))
            .or_default()
            .push((
                normalize_model_for_dedup(&r.model_id),
                r.created_at_ms,
                false,
            ));
    }

    // 2. Load cached `external_usage_records` in window and deduplicate against `run_usage`.
    let mut merged: Vec<MergedUsageRow> = run_rows;
    {
        let mut stmt = conn.prepare(
            "SELECT record_key, instance_id, provider_kind, model_id,
                    input_tokens, output_tokens, cached_input_tokens,
                    cache_creation_tokens, reasoning_tokens,
                    cost_usd, input_cost_usd, output_cost_usd,
                    cache_read_cost_usd, cache_creation_cost_usd,
                    latency_ms, first_token_ms, output_tps,
                    session_id, data_source, created_at_ms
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
            let cache_creation_tokens: i64 = row.get(7)?;
            let reasoning_tokens: i64 = row.get(8)?;
            let cost_usd: Option<f64> = row.get(9)?;
            let input_cost_usd: Option<f64> = row.get(10)?;
            let output_cost_usd: Option<f64> = row.get(11)?;
            let cache_read_cost_usd: Option<f64> = row.get(12)?;
            let cache_creation_cost_usd: Option<f64> = row.get(13)?;
            let latency_ms: Option<i64> = row.get(14)?;
            let first_token_ms: Option<i64> = row.get(15)?;
            let output_tps: Option<f64> = row.get(16)?;
            let session_id: Option<String> = row.get(17)?;
            let data_source: Option<String> = row.get(18)?;
            let created_at_ms: i64 = row.get(19)?;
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
                cache_creation_tokens: u64::try_from(cache_creation_tokens.max(0)).unwrap_or(0),
                reasoning_tokens: u64::try_from(reasoning_tokens.max(0)).unwrap_or(0),
                cost_usd: clean_opt_nonneg(cost_usd),
                input_cost_usd: clean_opt_nonneg(input_cost_usd),
                output_cost_usd: clean_opt_nonneg(output_cost_usd),
                cache_read_cost_usd: clean_opt_nonneg(cache_read_cost_usd),
                cache_creation_cost_usd: clean_opt_nonneg(cache_creation_cost_usd),
                latency_ms: latency_ms.and_then(|v| (v > 0).then_some(v as u64)),
                first_token_ms: first_token_ms.and_then(|v| (v > 0).then_some(v as u64)),
                output_tps: clean_opt_pos(output_tps),
                session_id: session_id
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
                data_source: data_source
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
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

    // 3. Filter by provider_kind, instance_id, model_id, and optional search query.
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
    let query_filter = params
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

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
        if let Some(ref q) = query_filter {
            let display_name = meta_by_id
                .get(row.instance_id.as_str())
                .map(|m| m.display_name.as_str())
                .unwrap_or(row.instance_id.as_str());
            let matched = row.model_id.to_ascii_lowercase().contains(q)
                || row.id.to_ascii_lowercase().contains(q)
                || row.instance_id.to_ascii_lowercase().contains(q)
                || display_name.to_ascii_lowercase().contains(q)
                || row
                    .session_id
                    .as_deref()
                    .is_some_and(|sid| sid.to_ascii_lowercase().contains(q));
            if !matched {
                continue;
            }
        }
        filtered.push(row);
    }
    if let Some(mf) = model_filter {
        available_models_set.insert(mf.to_owned());
    }
    let available_models: Vec<String> = available_models_set.into_iter().collect();

    // 4. Compute Hero KPIs, time buckets, per-instance & per-model rollups.
    let min_row_ms = filtered.iter().map(|r| r.created_at_ms).min();
    let (_, _, bucket_specs) = build_time_buckets(
        params.range,
        params.start_ms,
        params.end_ms,
        now_ms,
        min_row_ms,
    );

    let mut kpis = UsageKpiSummary::default();
    let mut kpi_cost = 0.0_f64;
    let mut kpi_has_cost = false;
    let mut kpi_lat_sum = 0.0_f64;
    let mut kpi_lat_count = 0u64;
    let mut kpi_ttft_sum = 0.0_f64;
    let mut kpi_ttft_count = 0u64;
    let mut kpi_tps_sum = 0.0_f64;
    let mut kpi_tps_count = 0u64;

    let mut bucket_acc: Vec<BucketAcc> = (0..bucket_specs.len())
        .map(|_| BucketAcc::default())
        .collect();
    let mut inst_map: HashMap<String, InstUsageAcc> = HashMap::new();
    let mut model_map: HashMap<String, ModelUsageAcc> = HashMap::new();

    for row in &filtered {
        let total = row.total_tokens();
        kpis.input_tokens = kpis.input_tokens.saturating_add(row.input_tokens);
        kpis.output_tokens = kpis.output_tokens.saturating_add(row.output_tokens);
        kpis.cached_input_tokens = kpis
            .cached_input_tokens
            .saturating_add(row.cached_input_tokens);
        kpis.cache_creation_tokens = kpis
            .cache_creation_tokens
            .saturating_add(row.cache_creation_tokens);
        kpis.reasoning_tokens = kpis.reasoning_tokens.saturating_add(row.reasoning_tokens);
        kpis.total_tokens = kpis.total_tokens.saturating_add(total);
        kpis.total_turns = kpis.total_turns.saturating_add(1);
        if let Some(c) = row.cost_usd {
            kpi_cost += c;
            kpi_has_cost = true;
        }
        if let Some(lat) = row.latency_ms {
            kpi_lat_sum += lat as f64;
            kpi_lat_count += 1;
        }
        if let Some(ttft) = row.first_token_ms {
            kpi_ttft_sum += ttft as f64;
            kpi_ttft_count += 1;
        }
        if let Some(tps) = row.output_tps {
            kpi_tps_sum += tps;
            kpi_tps_count += 1;
        }

        // Time bucket placement
        if !bucket_specs.is_empty() {
            let idx = bucket_specs
                .partition_point(|spec| spec.1 <= row.created_at_ms)
                .min(bucket_specs.len() - 1);
            let spec = &bucket_specs[idx];
            if row.created_at_ms >= spec.0 && row.created_at_ms < spec.1 {
                let acc = &mut bucket_acc[idx];
                acc.input_tokens = acc.input_tokens.saturating_add(row.input_tokens);
                acc.output_tokens = acc.output_tokens.saturating_add(row.output_tokens);
                acc.cached_input_tokens = acc
                    .cached_input_tokens
                    .saturating_add(row.cached_input_tokens);
                acc.cache_creation_tokens = acc
                    .cache_creation_tokens
                    .saturating_add(row.cache_creation_tokens);
                acc.total_tokens = acc.total_tokens.saturating_add(total);
                acc.cost_usd += row.cost_usd.unwrap_or(0.0);
                acc.turns = acc.turns.saturating_add(1);
                let slice = acc
                    .slices
                    .entry(row.instance_id.clone())
                    .or_insert_with(|| (row.provider_kind.clone(), 0, 0.0));
                slice.1 = slice.1.saturating_add(total);
                slice.2 += row.cost_usd.unwrap_or(0.0);
            }
        }

        // Per-instance rollup
        let ie = inst_map
            .entry(row.instance_id.clone())
            .or_insert_with(|| InstUsageAcc {
                provider_kind: row.provider_kind.clone(),
                ..InstUsageAcc::default()
            });
        ie.input = ie.input.saturating_add(row.input_tokens);
        ie.output = ie.output.saturating_add(row.output_tokens);
        ie.cached = ie.cached.saturating_add(row.cached_input_tokens);
        ie.cache_creation = ie.cache_creation.saturating_add(row.cache_creation_tokens);
        ie.turns = ie.turns.saturating_add(1);
        if let Some(c) = row.cost_usd {
            ie.cost += c;
            ie.has_cost = true;
        }
        if let Some(lat) = row.latency_ms {
            ie.latency_sum += lat as f64;
            ie.latency_count += 1;
        }
        if let Some(tps) = row.output_tps {
            ie.tps_sum += tps;
            ie.tps_count += 1;
        }

        // Per-model rollup
        let me = model_map.entry(row.model_id.clone()).or_default();
        me.input = me.input.saturating_add(row.input_tokens);
        me.output = me.output.saturating_add(row.output_tokens);
        me.cached = me.cached.saturating_add(row.cached_input_tokens);
        me.cache_creation = me.cache_creation.saturating_add(row.cache_creation_tokens);
        me.turns = me.turns.saturating_add(1);
        if let Some(c) = row.cost_usd {
            me.cost += c;
            me.has_cost = true;
        }
        if let Some(lat) = row.latency_ms {
            me.latency_sum += lat as f64;
            me.latency_count += 1;
        }
        if let Some(tps) = row.output_tps {
            me.tps_sum += tps;
            me.tps_count += 1;
        }
    }

    let kpi_cache_denom = kpis
        .input_tokens
        .saturating_add(kpis.cache_creation_tokens)
        .saturating_add(kpis.cached_input_tokens);
    kpis.cache_hit_rate = if kpi_cache_denom > 0 {
        round_rate(kpis.cached_input_tokens as f64 / kpi_cache_denom as f64)
    } else {
        0.0
    };
    kpis.estimated_cost_usd = kpi_has_cost.then(|| round_usd(kpi_cost));
    kpis.avg_latency_ms =
        (kpi_lat_count > 0).then(|| round_1dp(kpi_lat_sum / kpi_lat_count as f64));
    kpis.avg_first_token_ms =
        (kpi_ttft_count > 0).then(|| round_1dp(kpi_ttft_sum / kpi_ttft_count as f64));
    kpis.avg_output_tps =
        (kpi_tps_count > 0).then(|| round_1dp(kpi_tps_sum / kpi_tps_count as f64));

    let buckets: Vec<UsageTimeBucket> = bucket_specs
        .into_iter()
        .zip(bucket_acc)
        .map(|((start_ms, end_ms, label), acc)| {
            let mut by_instance: Vec<UsageBucketSlice> = acc
                .slices
                .into_iter()
                .map(
                    |(instance_id, (provider_kind, total_tokens, cost_usd))| UsageBucketSlice {
                        instance_id,
                        provider_kind,
                        total_tokens,
                        cost_usd: round_usd(cost_usd),
                    },
                )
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
                input_tokens: acc.input_tokens,
                output_tokens: acc.output_tokens,
                cached_input_tokens: acc.cached_input_tokens,
                cache_creation_tokens: acc.cache_creation_tokens,
                total_tokens: acc.total_tokens,
                cost_usd: round_usd(acc.cost_usd),
                turns: acc.turns,
                by_instance,
            }
        })
        .collect();

    let mut by_instance: Vec<UsageInstanceBreakdown> = inst_map
        .into_iter()
        .map(|(instance_id, acc)| {
            let total = acc
                .input
                .saturating_add(acc.output)
                .saturating_add(acc.cached)
                .saturating_add(acc.cache_creation);
            let cache_denom = acc
                .input
                .saturating_add(acc.cache_creation)
                .saturating_add(acc.cached);
            let cache_hit_rate = if cache_denom > 0 {
                round_rate(acc.cached as f64 / cache_denom as f64)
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
                provider_kind: acc.provider_kind,
                input_tokens: acc.input,
                output_tokens: acc.output,
                cached_input_tokens: acc.cached,
                cache_creation_tokens: acc.cache_creation,
                total_tokens: total,
                cache_hit_rate,
                cost_usd: acc.has_cost.then(|| round_usd(acc.cost)),
                turns: acc.turns,
                share_percent,
                avg_output_tps: (acc.tps_count > 0)
                    .then(|| round_1dp(acc.tps_sum / acc.tps_count as f64)),
                avg_latency_ms: (acc.latency_count > 0)
                    .then(|| round_1dp(acc.latency_sum / acc.latency_count as f64)),
            }
        })
        .collect();
    by_instance.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| b.turns.cmp(&a.turns))
            .then_with(|| a.instance_id.cmp(&b.instance_id))
    });

    let mut by_model: Vec<UsageModelBreakdown> = model_map
        .into_iter()
        .map(|(model_id, acc)| {
            let total = acc
                .input
                .saturating_add(acc.output)
                .saturating_add(acc.cached)
                .saturating_add(acc.cache_creation);
            UsageModelBreakdown {
                model_id,
                input_tokens: acc.input,
                output_tokens: acc.output,
                cached_input_tokens: acc.cached,
                cache_creation_tokens: acc.cache_creation,
                total_tokens: total,
                cost_usd: acc.has_cost.then(|| round_usd(acc.cost)),
                turns: acc.turns,
                avg_output_tps: (acc.tps_count > 0)
                    .then(|| round_1dp(acc.tps_sum / acc.tps_count as f64)),
                avg_latency_ms: (acc.latency_count > 0)
                    .then(|| round_1dp(acc.latency_sum / acc.latency_count as f64)),
            }
        })
        .collect();
    by_model.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| b.turns.cmp(&a.turns))
            .then_with(|| a.model_id.cmp(&b.model_id))
    });

    // 5. Sort & paginate individual invocation logs.
    filtered.sort_by(|a, b| {
        match params.sort_by {
            UsageLogSortBy::TimeDesc => std::cmp::Ordering::Equal,
            UsageLogSortBy::CostDesc => b
                .cost_usd
                .unwrap_or(-1.0)
                .total_cmp(&a.cost_usd.unwrap_or(-1.0)),
            UsageLogSortBy::TokensDesc => b.total_tokens().cmp(&a.total_tokens()),
            UsageLogSortBy::LatencyDesc => {
                b.latency_ms.unwrap_or(0).cmp(&a.latency_ms.unwrap_or(0))
            }
            UsageLogSortBy::SpeedDesc => b
                .output_tps
                .unwrap_or(-1.0)
                .total_cmp(&a.output_tps.unwrap_or(-1.0)),
        }
        .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
        .then_with(|| b.id.cmp(&a.id))
    });

    let total_log_count = filtered.len() as u64;
    let page_size = if params.page_size == 0 {
        DEFAULT_USAGE_PAGE_SIZE
    } else {
        params.page_size.clamp(1, MAX_USAGE_PAGE_SIZE)
    };
    let page_size_usize = page_size as usize;
    let total_pages = if filtered.is_empty() {
        1
    } else {
        filtered.len().div_ceil(page_size_usize)
    };
    let clamped_page = (params.page as usize).min(total_pages.saturating_sub(1));
    let start_idx = clamped_page.saturating_mul(page_size_usize);

    let recent_logs: Vec<UsageLogEntry> = filtered
        .into_iter()
        .skip(start_idx)
        .take(page_size_usize)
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
                cache_creation_tokens: row.cache_creation_tokens,
                reasoning_tokens: row.reasoning_tokens,
                cost_usd: row.cost_usd.map(round_usd),
                input_cost_usd: row.input_cost_usd.map(round_usd),
                output_cost_usd: row.output_cost_usd.map(round_usd),
                cache_read_cost_usd: row.cache_read_cost_usd.map(round_usd),
                cache_creation_cost_usd: row.cache_creation_cost_usd.map(round_usd),
                latency_ms: row.latency_ms,
                first_token_ms: row.first_token_ms,
                output_tps: row.output_tps.map(round_1dp),
                session_id: row.session_id.clone(),
                data_source: row.data_source.clone(),
                created_at_ms: row.created_at_ms,
            }
        })
        .collect();

    Ok(UsageSummaryResult {
        range: params.range,
        range_start_ms,
        range_end_ms,
        kpis,
        buckets,
        by_instance,
        by_model,
        recent_logs,
        total_log_count,
        page: clamped_page as u32,
        page_size,
        available_models,
        synced_at_ms,
    })
}

#[cfg(test)]
mod thread_context_usage_tests {
    use pigcode_protocol::{RunId, ThreadContextUsageSource, ThreadId};
    use rusqlite::Connection;

    use super::*;

    fn setup_mem_db() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory sqlite");
        conn.execute_batch(include_str!("schema.sql"))
            .expect("apply schema");
        conn
    }

    #[test]
    fn infers_known_model_context_windows_and_returns_none_for_unknown() {
        assert_eq!(
            infer_model_context_window("claude-sonnet-4-6"),
            Some(200_000)
        );
        assert_eq!(
            infer_model_context_window("claude-opus-4-6[1m]"),
            Some(1_000_000)
        );
        assert_eq!(
            infer_model_context_window("deepseek/deepseek-flash"),
            Some(1_048_576)
        );
        assert_eq!(
            infer_model_context_window("opencode-go/deepseek-v4.1-flash"),
            Some(1_048_576)
        );
        assert_eq!(
            infer_model_context_window("deepseek/deepseek-v3.2"),
            Some(128_000)
        );
        assert_eq!(
            infer_model_context_window("gemini-2.5-pro"),
            Some(1_000_000)
        );
        assert_eq!(
            infer_model_context_window("qwen3-coder-plus"),
            Some(262_144)
        );
        assert_eq!(infer_model_context_window("custom-private-v1"), None);
    }

    #[test]
    fn backfills_historical_thread_from_external_usage_records_and_prefers_newer_run_usage() {
        let conn = setup_mem_db();
        conn.execute(
            "INSERT INTO projects (id, name, root_path, created_at)
             VALUES ('p1', 'demo', '/tmp/demo', '2026-12-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, project_id, title, default_agent_id, last_model_id, permission_mode, created_at, updated_at)
             VALUES ('th_hist', 'p1', 'hist', 'acp', 'deepseek/deepseek-flash', 'default', '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agent_sessions (id, thread_id, agent_id, native_session_id, cwd, status, created_at)
             VALUES ('as_1', 'th_hist', 'acp', 'ses_native_1', '/tmp/demo', 'orphaned', '2026-12-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO external_usage_records (
                record_key, instance_id, provider_kind, model_id,
                input_tokens, output_tokens, cached_input_tokens, cache_creation_tokens, reasoning_tokens,
                cost_usd, session_id, created_at_ms
             ) VALUES
             ('k1', 'opencode', 'opencode', 'deepseek-flash', 8000, 100, 0, 0, 30, 0.001, 'ses_native_1', 10000),
             ('k2', 'opencode', 'opencode', 'deepseek-flash', 210, 350, 7936, 0, 91, 0.0005, 'ses_native_1', 20000)",
            [],
        )
        .unwrap();

        // 1. Historical thread with empty run_usage backfills cleanly from external_usage_records.
        let hist = get_thread_context_usage_conn(&conn, &ThreadId("th_hist".to_owned()))
            .unwrap()
            .expect("backfilled context usage");
        assert_eq!(hist.source, ThreadContextUsageSource::SessionLog);
        assert_eq!(hist.context_used_tokens, 8146);
        assert_eq!(hist.context_window, Some(1_048_576));
        assert_eq!(hist.last_input_tokens, 210);
        assert_eq!(hist.last_cache_read_tokens, 7936);
        assert_eq!(hist.last_output_tokens, 350);
        assert_eq!(hist.last_reasoning_tokens, 91);
        assert_eq!(hist.turn_count, 2);
        assert_eq!(hist.total_input_tokens, 16_146);
        assert_eq!(hist.total_output_tokens, 450);

        // 2. Newer persisted run_usage row takes priority over older external logs.
        record_run_usage_conn(
            &conn,
            &NewRunUsage {
                run_id: RunId("run_new".to_owned()),
                thread_id: ThreadId("th_hist".to_owned()),
                instance_id: "claude".to_owned(),
                agent_id: "claude".to_owned(),
                model_id: Some("claude-sonnet-4-6".to_owned()),
                input_tokens: 5000,
                output_tokens: 900,
                cached_input_tokens: 90_000,
                cache_creation_tokens: 2000,
                reasoning_tokens: 0,
                context_used_tokens: Some(32_000),
                context_window: Some(200_000),
                last_input_tokens: Some(1500),
                last_cache_read_tokens: Some(29_500),
                last_cache_creation_tokens: Some(1000),
                last_output_tokens: Some(420),
                last_reasoning_tokens: None,
                cost_usd: Some(0.024),
                created_at_ms: 30_000,
            },
        )
        .unwrap();

        let latest = get_thread_context_usage_conn(&conn, &ThreadId("th_hist".to_owned()))
            .unwrap()
            .expect("run_usage context");
        assert_eq!(latest.source, ThreadContextUsageSource::RunUsage);
        assert_eq!(latest.context_used_tokens, 32_000);
        assert_eq!(latest.context_window, Some(200_000));
        assert_eq!(latest.last_input_tokens, 1500);
        assert_eq!(latest.last_cache_read_tokens, 29_500);
        assert_eq!(latest.last_cache_creation_tokens, 1000);
        assert_eq!(latest.last_output_tokens, 420);
        assert_eq!(latest.turn_count, 1);
    }

    #[test]
    fn heals_legacy_cumulative_run_usage_using_per_call_external_records() {
        let conn = setup_mem_db();
        conn.execute(
            "INSERT INTO projects (id, name, root_path, created_at)
             VALUES ('p_heal', 'Heal', '/tmp/heal', '2026-12-06T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, project_id, title, default_agent_id, last_model_id, permission_mode, created_at, updated_at)
             VALUES ('th_heal', 'p_heal', 'Legacy', 'claude', 'opencode-go/deepseek-v4.1-flash', 'full-access', '2026-12-06T00:00:00Z', '2026-12-06T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agent_sessions (id, thread_id, agent_id, native_session_id, cwd, status, created_at)
             VALUES ('as_heal', 'th_heal', 'claude', 'ses_legacy_22calls', '/tmp/heal', 'active', '2026-12-06T00:00:00Z')",
            [],
        )
        .unwrap();
        // Per-call external records from the 22-step turn (last call = 60,397 tokens).
        conn.execute(
            "INSERT INTO external_usage_records (
                record_key, instance_id, provider_kind, model_id,
                input_tokens, output_tokens, cached_input_tokens, cache_creation_tokens, reasoning_tokens,
                cost_usd, session_id, created_at_ms
             ) VALUES
             ('c1', 'claude', 'claude', 'deepseek-v4.1-flash', 20000, 300, 10000, 0, 0, 0.05, 'ses_legacy_22calls', 40000),
             ('c22', 'claude', 'claude', 'deepseek-v4.1-flash', 749, 676, 59648, 0, 0, 0.04, 'ses_legacy_22calls', 49000)",
            [],
        )
        .unwrap();
        // Legacy corrupted run_usage row (last_cache_creation_tokens = NULL, last_input == input,
        // last_cache_read == cached_input, context_used == 1,007,128).
        record_run_usage_conn(
            &conn,
            &NewRunUsage {
                run_id: RunId("run_legacy".to_owned()),
                thread_id: ThreadId("th_heal".to_owned()),
                instance_id: "claude".to_owned(),
                agent_id: "claude".to_owned(),
                model_id: Some("deepseek-v4.1-flash".to_owned()),
                input_tokens: 80_152,
                output_tokens: 6_017,
                cached_input_tokens: 926_976,
                cache_creation_tokens: 0,
                reasoning_tokens: 0,
                context_used_tokens: Some(1_007_128),
                context_window: Some(1_000_000),
                last_input_tokens: Some(80_152),
                last_cache_read_tokens: Some(926_976),
                last_cache_creation_tokens: None,
                last_output_tokens: Some(6_017),
                last_reasoning_tokens: None,
                cost_usd: Some(1.01),
                created_at_ms: 50_000,
            },
        )
        .unwrap();

        let healed = get_thread_context_usage_conn(&conn, &ThreadId("th_heal".to_owned()))
            .unwrap()
            .expect("healed context usage");
        // Current window occupancy healed to last single request (60,397 / 1M = 6.0%)!
        assert_eq!(healed.context_used_tokens, 60_397);
        assert_eq!(healed.last_input_tokens, 749);
        assert_eq!(healed.last_cache_read_tokens, 59_648);
        assert_eq!(healed.last_output_tokens, 676);
        // Cumulative session billing stays exact (1,007,128 input + 6,017 output, $1.01)!
        assert_eq!(healed.total_input_tokens, 1_007_128);
        assert_eq!(healed.total_output_tokens, 6_017);
        assert_eq!(healed.total_cost_usd, Some(1.01));
    }
}

#[cfg(test)]
mod dashboard_tests;
