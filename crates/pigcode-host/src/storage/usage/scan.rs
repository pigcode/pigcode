//! Stream the two ledgers in event order. Only native runs inside the CLI
//! record's matching window need to stay in memory, including for "All".
use std::collections::VecDeque;

use super::*;

const MATCH_MS: i64 = 120_000;

// The shared columns cover both account totals and per-request details.
// Keep the native adapter ID separate from the external provider family.
const NATIVE: &str = "SELECT instance_id, model_id, input_tokens, output_tokens,
    cached_input_tokens, cache_creation_tokens, cost_usd, created_at_ms, agent_id,
    reasoning_tokens, run_id, thread_id FROM run_usage";
const EXTERNAL: &str = "SELECT instance_id, model_id, input_tokens, output_tokens,
    cached_input_tokens, cache_creation_tokens, cost_usd, created_at_ms, provider_kind,
    reasoning_tokens, record_key, session_id, data_source, input_cost_usd, output_cost_usd,
    cache_read_cost_usd, cache_creation_cost_usd, latency_ms, first_token_ms, output_tps
    FROM external_usage_records";

pub(super) fn scan_usage(
    conn: &Connection,
    range: std::ops::Range<i64>,
    instance: Option<&str>,
    // Account totals don't need names, message IDs, or performance fields.
    meta: Option<&HashMap<&str, &UsageInstanceMeta>>,
    mut visit: impl FnMut(MergedUsageRow),
) -> Result<(), StorageError> {
    // Avoid nullable OR predicates so SQLite can seek the composite
    // (instance_id, created_at_ms) indexes for a single instance.
    let filter = if instance.is_some() {
        " AND instance_id = ?3"
    } else {
        ""
    };
    let prepare = |select: &str| {
        conn.prepare(&format!(
            "{select} WHERE created_at_ms >= ?1 AND created_at_ms < ?2{filter}
         ORDER BY created_at_ms, rowid"
        ))
    };
    let mut runs = prepare(NATIVE)?;
    let mut cli = prepare(EXTERNAL)?;
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![&range.start, &range.end];
    if instance.is_some() {
        args.push(&instance);
    }
    let mut native = runs.query_map(args.as_slice(), |r| native_row(r, meta))?;
    let external = cli.query_map(args.as_slice(), |r| external_row(r, meta.is_some()))?;
    let mut upcoming = native.next().transpose()?;
    let mut candidates: VecDeque<MergedUsageRow> = VecDeque::new();
    for row in external {
        let ext = row?;
        let earliest = ext.created_at_ms.saturating_sub(MATCH_MS);
        let latest = ext.created_at_ms.saturating_add(MATCH_MS);
        while let Some(old) = candidates.pop_front_if(|r| r.created_at_ms < earliest) {
            visit(old);
        }
        while let Some(run) = upcoming.take_if(|r| r.created_at_ms <= latest) {
            if run.created_at_ms < earliest {
                visit(run);
            } else {
                candidates.push_back(run);
            }
            upcoming = native.next().transpose()?;
        }
        // Consume the earliest compatible run once. Using whichever row an
        // index returned first can change the count when a filter is applied.
        if let Some(mut run) = candidates
            .iter()
            .position(|r| r.matches_cli(&ext))
            .and_then(|i| candidates.remove(i))
        {
            run.fill_from_cli(ext);
            visit(run);
        } else {
            visit(ext);
        }
    }
    for row in candidates.into_iter().chain(upcoming) {
        visit(row);
    }
    for row in native {
        visit(row?);
    }
    Ok(())
}

impl MergedUsageRow {
    fn matches_cli(&self, other: &Self) -> bool {
        if self.instance_id != other.instance_id || self.total_tokens() != other.total_tokens() {
            return false;
        }
        let a = self.model_id.rsplit('/').next().unwrap_or_default();
        let b = other.model_id.rsplit('/').next().unwrap_or_default();
        a.eq_ignore_ascii_case(b)
            || a.eq_ignore_ascii_case("unknown")
            || b.eq_ignore_ascii_case("unknown")
    }

    fn fill_from_cli(&mut self, other: Self) {
        if self.model_id == "unknown" {
            self.model_id = other.model_id;
        }
        if self.session_id.is_none() {
            self.session_id = other.session_id;
        }
        if self.reasoning_tokens == 0 {
            self.reasoning_tokens = other.reasoning_tokens.min(self.output_tokens);
        }
        // Never attach an estimate's component prices to a conflicting billed total.
        if self.cost_usd.is_none() || self.cost_usd.map(round_usd) == other.cost_usd.map(round_usd)
        {
            self.cost_usd = self.cost_usd.or(other.cost_usd);
            self.input_cost_usd = other.input_cost_usd;
            self.output_cost_usd = other.output_cost_usd;
            self.cache_read_cost_usd = other.cache_read_cost_usd;
            self.cache_creation_cost_usd = other.cache_creation_cost_usd;
        }
        self.latency_ms = other.latency_ms;
        self.first_token_ms = other.first_token_ms;
        self.output_tps = other.output_tps;
    }
}

fn common_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MergedUsageRow> {
    let tokens = |idx: usize| row.get::<_, i64>(idx).map(|n| n.max(0) as u64);
    Ok(MergedUsageRow {
        instance_id: row.get(0)?,
        model_id: trimmed_text(row, 1)?.unwrap_or_else(|| "unknown".into()),
        input_tokens: tokens(2)?,
        output_tokens: tokens(3)?,
        cached_input_tokens: tokens(4)?,
        cache_creation_tokens: tokens(5)?,
        cost_usd: clean_opt_nonneg(row.get(6)?),
        created_at_ms: row.get(7)?,
        ..Default::default()
    })
}

fn native_row(
    row: &rusqlite::Row<'_>,
    meta: Option<&HashMap<&str, &UsageInstanceMeta>>,
) -> rusqlite::Result<MergedUsageRow> {
    let mut r = common_row(row)?;
    let agent_id: String = row.get(8)?;
    r.cached_input_tokens =
        run_cache_reads(&agent_id, r.cached_input_tokens, r.cache_creation_tokens);
    if let Some(meta) = meta {
        r.provider_kind = meta
            .get(r.instance_id.as_str())
            .map(|m| m.provider_kind.clone())
            .unwrap_or_else(|| infer_provider_kind_fallback(&r.instance_id, &agent_id));
        r.reasoning_tokens = row.get::<_, i64>(9)?.max(0) as u64;
        r.id = format!("run:{}", row.get::<_, String>(10)?);
        r.session_id = trimmed_text(row, 11)?;
        r.data_source = Some("pigcode_run".to_owned());
    }
    Ok(r)
}

fn external_row(row: &rusqlite::Row<'_>, detail: bool) -> rusqlite::Result<MergedUsageRow> {
    let mut r = common_row(row)?;
    if detail {
        let duration = |idx: usize| -> rusqlite::Result<_> {
            Ok(row
                .get::<_, Option<i64>>(idx)?
                .filter(|n| *n > 0)
                .map(|n| n as u64))
        };
        r.provider_kind = row.get(8)?;
        r.reasoning_tokens = row.get::<_, i64>(9)?.max(0) as u64;
        r.id = row.get(10)?;
        r.session_id = trimmed_text(row, 11)?;
        r.data_source = trimmed_text(row, 12)?;
        r.input_cost_usd = clean_opt_nonneg(row.get(13)?);
        r.output_cost_usd = clean_opt_nonneg(row.get(14)?);
        r.cache_read_cost_usd = clean_opt_nonneg(row.get(15)?);
        r.cache_creation_cost_usd = clean_opt_nonneg(row.get(16)?);
        r.latency_ms = duration(17)?;
        r.first_token_ms = duration(18)?;
        r.output_tps = clean_opt_pos(row.get(19)?);
    }
    Ok(r)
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
