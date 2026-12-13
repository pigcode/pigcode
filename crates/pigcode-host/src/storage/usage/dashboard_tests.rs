use super::*;

const NOW: i64 = 1_797_204_600_000; // Deliberately off the hour.

fn db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(include_str!("../schema.sql")).unwrap();
    conn
}

fn summary(conn: &Connection, params: UsageSummaryParams) -> UsageSummaryResult {
    query_usage_summary_conn(conn, &params, &[], NOW, NOW).unwrap()
}

#[test]
fn native_usage_and_matching_cli_record_count_each_channel_once() {
    // v1 Claude/ACP persisted reads + writes in cached_input_tokens. The other
    // adapters and external CLI records stored only reads in that column.
    for (agent, cached) in [("claude", 130), ("acp", 130), ("codex", 100), ("pi", 100)] {
        let conn = db();
        conn.execute(
            "INSERT INTO run_usage (run_id, thread_id, instance_id, agent_id, model_id,
             input_tokens, output_tokens, cached_input_tokens, cache_creation_tokens,
             reasoning_tokens, cost_usd, created_at_ms)
             VALUES ('turn', 'thread', 'work', ?1, 'acme/model', 20, 50, ?2, 30, 15, 0.125, ?3)",
            params![agent, cached, NOW],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO external_usage_records
             (record_key, instance_id, provider_kind, model_id, input_tokens, output_tokens,
              cached_input_tokens, cache_creation_tokens, reasoning_tokens, cost_usd, created_at_ms)
             VALUES ('dup', 'work', ?1, 'model', 20, 50, 100, 30, 15, 0.125, ?2)",
            params![agent, NOW - 1_000],
        )
        .unwrap();

        let s = summary(
            &conn,
            UsageSummaryParams {
                range: UsageRange::All,
                ..Default::default()
            },
        );
        assert_eq!(s.total_log_count, 1, "{agent}");
        assert_eq!(s.kpis.total_tokens, 200, "{agent}");
        assert_eq!(s.kpis.reasoning_tokens, 15, "{agent}");
        assert_eq!(s.kpis.cached_input_tokens, 100);
        assert_eq!(s.kpis.cache_creation_tokens, 30);
        assert_eq!(s.kpis.estimated_cost_usd, Some(0.125));
        assert_eq!(s.recent_logs[0].id, "run:turn");
        assert_eq!(s.recent_logs[0].cache_creation_tokens, 30);
        assert_eq!(s.recent_logs[0].reasoning_tokens, 15);
        assert_eq!(s.by_instance[0].total_tokens, 200);
        assert_eq!(s.by_model[0].total_tokens, 200);
        assert_eq!(s.buckets[0].total_tokens, 200);
        let local = summarize_instance_usage_conn(&conn, "work", NOW).unwrap();
        assert_eq!(local.today_turns, 1);
        assert_eq!(local.today_tokens, 200);
        assert_eq!(local.today_cached_tokens, 130);
        let ctx = get_thread_context_usage_conn(&conn, &ThreadId("thread".into()))
            .unwrap()
            .unwrap();
        assert_eq!(ctx.total_input_tokens, 150);
        assert_eq!(ctx.last_cache_read_tokens, 100);
        assert_eq!(ctx.context_used_tokens, 150);
    }
}

#[test]
fn rolling_day_includes_both_boundary_requests_in_chart_and_log() {
    let conn = db();
    let start = NOW - ROLLING_DAY_MS;
    for (i, ts) in [start - 1, start, start + 1, NOW, NOW + 1]
        .into_iter()
        .enumerate()
    {
        conn.execute(
            "INSERT INTO run_usage (run_id, thread_id, instance_id, agent_id, input_tokens, created_at_ms)
             VALUES (?1,'thread','work','codex',1,?2)",params![i.to_string(), ts],
        ).unwrap();
    }
    let s = summary(
        &conn,
        UsageSummaryParams {
            range: UsageRange::Last24Hours,
            ..Default::default()
        },
    );
    assert_eq!(s.total_log_count, 3);
    assert_eq!(s.buckets.len(), 24);
    assert_eq!(s.buckets[0].turns, 2);
    assert_eq!(s.buckets.last().unwrap().turns, 1);
    assert_eq!(s.buckets[0].start_ms, start);
    assert_eq!(s.buckets.last().unwrap().end_ms, NOW + 1);
    assert!(s.buckets.windows(2).all(|w| w[0].end_ms == w[1].start_ms));
    assert_eq!(
        s.buckets.iter().map(|b| b.total_tokens).sum::<u64>(),
        s.kpis.total_tokens
    );
}

#[test]
fn invalid_custom_ranges_return_errors_instead_of_using_a_different_window() {
    let conn = db();
    for (start, end) in [
        (NOW, NOW - 1),
        (NOW, NOW),
        (0, i64::MAX),
        (i64::MAX, i64::MAX),
    ] {
        let p = UsageSummaryParams {
            range: UsageRange::Custom,
            start_ms: Some(start),
            end_ms: Some(end),
            ..Default::default()
        };
        assert!(matches!(
            query_usage_summary_conn(&conn, &p, &[], NOW, NOW),
            Err(StorageError::InvalidInput(_))
        ));
    }
}

#[test]
fn pagination_is_deterministic_on_ties_and_keeps_global_rollups() {
    let conn = db();
    for i in 0..63 {
        conn.execute(
            "INSERT INTO external_usage_records
             (record_key, instance_id, provider_kind, model_id, input_tokens, created_at_ms)
             VALUES (?1, ?2, 'claude', ?3, 1, ?4)",
            params![
                format!("id-{i:02}"),
                if i % 2 == 0 { "work" } else { "home" },
                format!("model-{}", i % 3),
                NOW
            ],
        )
        .unwrap();
    }
    for sort_by in [
        UsageLogSortBy::TimeDesc,
        UsageLogSortBy::CostDesc,
        UsageLogSortBy::TokensDesc,
        UsageLogSortBy::LatencyDesc,
        UsageLogSortBy::SpeedDesc,
    ] {
        let mut seen = Vec::new();
        for page in [0, 1, u32::MAX] {
            let s = summary(
                &conn,
                UsageSummaryParams {
                    range: UsageRange::Last7Days,
                    instance_id: Some("work".into()),
                    sort_by,
                    page,
                    page_size: 12,
                    ..Default::default()
                },
            );
            assert_eq!(s.total_log_count, 32);
            assert_eq!(s.page, page.min(2));
            assert_eq!(s.kpis.total_tokens, 32);
            assert_eq!(s.available_models.len(), 3);
            seen.extend(s.recent_logs.into_iter().map(|l| l.id));
        }
        assert_eq!(
            seen,
            (0..32)
                .rev()
                .map(|i| format!("id-{:02}", 2 * i))
                .collect::<Vec<_>>(),
            "{sort_by:?}"
        );
    }
}
