//! Per-run token & cost telemetry persistence (`run_usage` table) and per-instance rollups.

use std::collections::HashMap;

use pigcode_protocol::{AgentLocalUsageSummary, AgentModelUsageSummary, RunId, ThreadId};
use rusqlite::{Connection, params};

use super::StorageError;

/// Rolling 24-hour window in milliseconds for `today_*` rollups.
pub const ROLLING_DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Rolling 7-day window in milliseconds for `week_*` rollups.
pub const ROLLING_WEEK_MS: i64 = 7 * ROLLING_DAY_MS;

/// Maximum number of per-model summaries returned in [`AgentLocalUsageSummary::by_model`].
pub const MAX_BY_MODEL_SUMMARY: usize = 5;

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
