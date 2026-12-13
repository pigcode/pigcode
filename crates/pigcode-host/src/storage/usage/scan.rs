//! Stream both ledgers with the same time and instance constraints. Keep only
//! the native matching keys while reading the (usually much larger) CLI ledger.
use super::*;

#[derive(Default)]
pub(super) struct RunMatches {
    by_total: HashMap<u64, Vec<(String, i64)>>,
}

impl RunMatches {
    pub(super) fn add(&mut self, model_id: &str, total: u64, ts: i64) {
        self.by_total
            .entry(total)
            .or_default()
            .push((normalize_model_for_dedup(model_id), ts));
    }

    pub(super) fn consume(&mut self, model_id: &str, total: u64, ts: i64) -> bool {
        let Some(candidates) = self.by_total.get_mut(&total) else {
            return false;
        };
        let model = normalize_model_for_dedup(model_id);
        let Some(i) = candidates.iter().position(|(other, time)| {
            time.abs_diff(ts) <= 120_000
                && (other == "unknown" || model == "unknown" || *other == model)
        }) else {
            return false;
        };
        candidates.remove(i);
        if candidates.is_empty() {
            self.by_total.remove(&total);
        }
        true
    }
}

// Keep the two projections in the same order. A native run uses an adapter ID
// in place of the external provider and a thread ID in place of a CLI session.
const NATIVE: &str = "SELECT 'run:' || run_id, instance_id, agent_id, model_id,
    input_tokens, output_tokens, cached_input_tokens, cache_creation_tokens, reasoning_tokens,
    cost_usd, NULL, NULL, NULL, NULL, NULL, NULL, NULL, thread_id, 'pigcode_run', created_at_ms
    FROM run_usage WHERE created_at_ms >= ?1 AND created_at_ms < ?2";
const EXTERNAL: &str = "SELECT record_key, instance_id, provider_kind, model_id,
    input_tokens, output_tokens, cached_input_tokens, cache_creation_tokens, reasoning_tokens,
    cost_usd, input_cost_usd, output_cost_usd, cache_read_cost_usd, cache_creation_cost_usd,
    latency_ms, first_token_ms, output_tps, session_id, data_source, created_at_ms
    FROM external_usage_records WHERE created_at_ms >= ?1 AND created_at_ms < ?2";

pub(super) fn scan_usage(
    conn: &Connection,
    range: std::ops::Range<i64>,
    instance: Option<&str>,
    meta: &HashMap<&str, &UsageInstanceMeta>,
    mut visit: impl FnMut(MergedUsageRow),
) -> Result<(), StorageError> {
    let mut native_by_instance: HashMap<String, RunMatches> = HashMap::new();
    for (native, sql) in [(true, NATIVE), (false, EXTERNAL)] {
        // A nullable OR predicate would prevent SQLite using the existing
        // composite (instance_id, created_at_ms) indexes on filtered requests.
        let mut stmt = if instance.is_some() {
            conn.prepare(&format!("{sql} AND instance_id = ?3"))?
        } else {
            conn.prepare(sql)?
        };
        let mut rows = if let Some(id) = instance {
            stmt.query(params![range.start, range.end, id])?
        } else {
            stmt.query(params![range.start, range.end])?
        };
        while let Some(row) = rows.next()? {
            let tokens = |idx: usize| row.get::<_, i64>(idx).map(|n| n.max(0) as u64);
            let duration = |idx: usize| -> rusqlite::Result<_> {
                Ok(row
                    .get::<_, Option<i64>>(idx)?
                    .filter(|n| *n > 0)
                    .map(|n| n as u64))
            };
            let mut usage = MergedUsageRow {
                id: row.get(0)?,
                instance_id: row.get(1)?,
                provider_kind: row.get(2)?,
                model_id: trimmed_text(row, 3)?.unwrap_or_else(|| "unknown".into()),
                input_tokens: tokens(4)?,
                output_tokens: tokens(5)?,
                cached_input_tokens: tokens(6)?,
                cache_creation_tokens: tokens(7)?,
                reasoning_tokens: tokens(8)?,
                cost_usd: clean_opt_nonneg(row.get(9)?),
                input_cost_usd: clean_opt_nonneg(row.get(10)?),
                output_cost_usd: clean_opt_nonneg(row.get(11)?),
                cache_read_cost_usd: clean_opt_nonneg(row.get(12)?),
                cache_creation_cost_usd: clean_opt_nonneg(row.get(13)?),
                latency_ms: duration(14)?,
                first_token_ms: duration(15)?,
                output_tps: clean_opt_pos(row.get(16)?),
                session_id: trimmed_text(row, 17)?,
                data_source: trimmed_text(row, 18)?,
                created_at_ms: row.get(19)?,
            };
            if native {
                let agent_id = &usage.provider_kind;
                usage.cached_input_tokens = run_cache_reads(
                    agent_id,
                    usage.cached_input_tokens,
                    usage.cache_creation_tokens,
                );
                usage.provider_kind = meta
                    .get(usage.instance_id.as_str())
                    .map(|m| m.provider_kind.clone())
                    .unwrap_or_else(|| infer_provider_kind_fallback(&usage.instance_id, agent_id));
                native_by_instance
                    .entry(usage.instance_id.clone())
                    .or_default()
                    .add(&usage.model_id, usage.total_tokens(), usage.created_at_ms);
            } else if let Some(matches) = native_by_instance.get_mut(&usage.instance_id)
                && matches.consume(&usage.model_id, usage.total_tokens(), usage.created_at_ms)
            {
                continue;
            }
            visit(usage);
        }
    }
    Ok(())
}

fn trimmed_text(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Option<String>> {
    Ok(row.get::<_, Option<String>>(index)?.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else if trimmed.len() == value.len() {
            Some(value)
        } else {
            Some(trimmed.to_owned())
        }
    }))
}
