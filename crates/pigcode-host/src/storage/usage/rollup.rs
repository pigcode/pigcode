//! Aggregate in one pass over the matching rows. Only the requested prefix of
//! the log ordering needs request-level details, not the entire history.
use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Totals {
    pub(super) input: u64,
    pub(super) output: u64,
    pub(super) cached: u64,
    pub(super) cache_creation: u64,
    pub(super) turns: u64,
    pub(super) cost: f64,
    pub(super) has_cost: bool,
    reasoning: u64,
    latency: Average,
    ttft: Average,
    tps: Average,
}

#[derive(Default)]
struct Average {
    sum: f64,
    count: u64,
}

impl Average {
    fn add(&mut self, value: Option<f64>) {
        if let Some(value) = value {
            self.sum += value;
            self.count += 1;
        }
    }

    fn value(&self) -> Option<f64> {
        (self.count > 0).then(|| round_1dp(self.sum / self.count as f64))
    }
}

impl Totals {
    pub(super) fn add(&mut self, row: &MergedUsageRow) {
        self.input = self.input.saturating_add(row.input_tokens);
        self.output = self.output.saturating_add(row.output_tokens);
        self.cached = self.cached.saturating_add(row.cached_input_tokens);
        self.cache_creation = self
            .cache_creation
            .saturating_add(row.cache_creation_tokens);
        self.reasoning = self.reasoning.saturating_add(row.reasoning_tokens);
        self.turns += 1;
        if let Some(cost) = row.cost_usd {
            self.cost += cost;
            self.has_cost = true;
        }
        self.latency.add(row.latency_ms.map(|ms| ms as f64));
        self.ttft.add(row.first_token_ms.map(|ms| ms as f64));
        self.tps.add(row.output_tps);
    }

    fn all_input(&self) -> u64 {
        self.input
            .saturating_add(self.cached)
            .saturating_add(self.cache_creation)
    }

    pub(super) fn tokens(&self) -> u64 {
        self.all_input().saturating_add(self.output)
    }

    pub(super) fn hit_rate(&self) -> f64 {
        round_rate(self.cached as f64 / self.all_input().max(1) as f64)
    }

    pub(super) fn avg_tps(&self) -> Option<f64> {
        self.tps.value()
    }
    pub(super) fn avg_latency(&self) -> Option<f64> {
        self.latency.value()
    }
    pub(super) fn kpis(&self) -> UsageKpiSummary {
        UsageKpiSummary {
            input_tokens: self.input,
            output_tokens: self.output,
            cached_input_tokens: self.cached,
            cache_creation_tokens: self.cache_creation,
            reasoning_tokens: self.reasoning,
            total_tokens: self.tokens(),
            cache_hit_rate: self.hit_rate(),
            estimated_cost_usd: self.has_cost.then(|| round_usd(self.cost)),
            total_turns: self.turns,
            avg_latency_ms: self.avg_latency(),
            avg_first_token_ms: self.ttft.value(),
            avg_output_tps: self.avg_tps(),
        }
    }
}

impl BucketAcc {
    fn add(&mut self, row: &MergedUsageRow) {
        let total = row.total_tokens();
        let cost = row.cost_usd.unwrap_or_default();
        self.input_tokens = self.input_tokens.saturating_add(row.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(row.output_tokens);
        self.cached_input_tokens = self
            .cached_input_tokens
            .saturating_add(row.cached_input_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(row.cache_creation_tokens);
        self.total_tokens = self.total_tokens.saturating_add(total);
        self.cost_usd += cost;
        self.turns += 1;
        let slice = self
            .slices
            .entry(row.instance_id.clone())
            .or_insert_with(|| (row.provider_kind.clone(), 0, 0.0));
        slice.1 = slice.1.saturating_add(total);
        slice.2 += cost;
    }

    fn merge(&mut self, day: Self) {
        self.input_tokens = self.input_tokens.saturating_add(day.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(day.output_tokens);
        self.cached_input_tokens = self
            .cached_input_tokens
            .saturating_add(day.cached_input_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(day.cache_creation_tokens);
        self.total_tokens = self.total_tokens.saturating_add(day.total_tokens);
        self.cost_usd += day.cost_usd;
        self.turns += day.turns;
        for (id, (kind, tokens, cost)) in day.slices {
            let slice = self.slices.entry(id).or_insert((kind, 0, 0.0));
            slice.1 = slice.1.saturating_add(tokens);
            slice.2 += cost;
        }
    }
}

pub(super) struct Series {
    buckets: Vec<(BucketSpec, BucketAcc)>,
    history: BTreeMap<i64, (i64, BucketAcc)>,
}

impl Series {
    pub(super) fn new(specs: Vec<BucketSpec>) -> Self {
        Self {
            buckets: specs
                .into_iter()
                .map(|s| (s, BucketAcc::default()))
                .collect(),
            history: BTreeMap::new(),
        }
    }

    pub(super) fn add(&mut self, row: &MergedUsageRow) {
        let ts = row.created_at_ms;
        if !self.buckets.is_empty() {
            let i = self.buckets.partition_point(|(spec, _)| spec.1 <= ts);
            if let Some((_, bucket)) = self.buckets.get_mut(i) {
                bucket.add(row);
            }
            return;
        }
        // "All" starts at the earliest *matching* request. Its final bucket
        // width is unknown until filtering finishes, so keep one entry/day.
        if let Some((_, (end, day))) = self.history.range_mut(..=ts).next_back()
            && ts < *end
        {
            day.add(row);
            return;
        }
        let start = local_day_start_ms(ts, 0);
        self.history
            .entry(start)
            .or_insert_with(|| (local_day_start_ms(ts, 1), BucketAcc::default()))
            .1
            .add(row);
    }

    pub(super) fn finish(mut self, now_ms: i64) -> Vec<(BucketSpec, BucketAcc)> {
        if let Some((&first, _)) = self.history.first_key_value() {
            let mut end = local_day_start_ms(now_ms, 1);
            if let Some((_, (last_end, _))) = self.history.last_key_value() {
                end = end.max(*last_end);
            }
            self.buckets = Self::new(build_day_span_buckets(first, end)).buckets;
            for (start, (_, day)) in self.history {
                let i = self.buckets.partition_point(|(spec, _)| spec.1 <= start);
                if let Some((_, bucket)) = self.buckets.get_mut(i) {
                    bucket.merge(day);
                }
            }
        }
        self.buckets
    }
}

pub(super) struct LogPage {
    size: u32,
    limit: usize,
    sort: UsageLogSortBy,
    rows: Vec<MergedUsageRow>,
}

impl LogPage {
    pub(super) fn new(params: &UsageSummaryParams) -> Self {
        let size = match params.page_size {
            0 => DEFAULT_USAGE_PAGE_SIZE,
            n => n.min(MAX_USAGE_PAGE_SIZE),
        };
        // Do not preallocate from an arbitrary client page number.
        let limit = (params.page as usize)
            .saturating_add(1)
            .saturating_mul(size as usize);
        Self {
            size,
            limit,
            sort: params.sort_by,
            rows: Vec::new(),
        }
    }

    pub(super) fn add(&mut self, row: MergedUsageRow) {
        self.rows.push(row);
        // Amortize selection over a page-sized batch. Later records can only
        // push a discarded record further down the order, never onto the page.
        if self.rows.len() >= self.limit.saturating_mul(2) {
            self.rows
                .select_nth_unstable_by(self.limit, |a, b| compare(self.sort, a, b));
            self.rows.truncate(self.limit);
        }
    }

    pub(super) fn finish(mut self, requested: u32) -> (u32, u32, Vec<MergedUsageRow>) {
        let size = self.size as usize;
        let last = self.rows.len().saturating_sub(1) / size;
        let page = (requested as usize).min(last);
        let cmp = |a: &MergedUsageRow, b: &MergedUsageRow| compare(self.sort, a, b);
        if self.rows.len() > self.limit {
            self.rows.select_nth_unstable_by(self.limit, cmp);
            self.rows.truncate(self.limit);
        }
        let start = page * size;
        if start > 0 {
            self.rows.select_nth_unstable_by(start, cmp);
            self.rows.drain(..start);
        }
        self.rows.sort_unstable_by(cmp);
        (page as u32, self.size, self.rows)
    }
}

fn compare(sort: UsageLogSortBy, a: &MergedUsageRow, b: &MergedUsageRow) -> std::cmp::Ordering {
    match sort {
        UsageLogSortBy::TimeDesc => std::cmp::Ordering::Equal,
        UsageLogSortBy::CostDesc => b
            .cost_usd
            .unwrap_or(-1.0)
            .total_cmp(&a.cost_usd.unwrap_or(-1.0)),
        UsageLogSortBy::TokensDesc => b.total_tokens().cmp(&a.total_tokens()),
        UsageLogSortBy::LatencyDesc => b.latency_ms.unwrap_or(0).cmp(&a.latency_ms.unwrap_or(0)),
        UsageLogSortBy::SpeedDesc => b
            .output_tps
            .unwrap_or(-1.0)
            .total_cmp(&a.output_tps.unwrap_or(-1.0)),
    }
    .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
    .then_with(|| b.id.cmp(&a.id))
}
