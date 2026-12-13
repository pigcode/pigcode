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

#[test]
fn large_history_keeps_the_filtered_calendar_and_exact_pages_in_every_order() {
    let conn = db();
    // Shuffled timestamps, ties, mixed priced/unpriced rows and a model that
    // must be available for selection even though it does not match the query.
    for i in 0..327_i64 {
        conn.execute(
            "INSERT INTO external_usage_records
             (record_key, instance_id, provider_kind, model_id, input_tokens, output_tokens,
              cached_input_tokens, cache_creation_tokens, cost_usd, latency_ms, output_tps,
              session_id, created_at_ms)
             VALUES (?1,'work','claude',?2,?3,7,31,22,?4,?5,?6,?7,?8)",
            params![
                format!("log-{i:03}"),
                if i == 0 { "old" } else { "current" },
                i % 11,
                (i % 3 != 0).then_some((i % 7) as f64),
                i % 17,
                (i % 13) as f64,
                if i == 0 { "unrelated" } else { "Pilot" },
                NOW - if i == 0 { 520 } else { (i * 89) % 125 } * ROLLING_DAY_MS,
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
        let p = UsageSummaryParams {
            range: UsageRange::All,
            sort_by,
            query: Some("PILOT".into()),
            page_size: 9,
            ..Default::default()
        };
        let mut rows = Vec::new();
        for page in 0..=36 {
            let s = summary(&conn, UsageSummaryParams { page, ..p.clone() });
            assert_eq!(s.total_log_count, 326);
            assert_eq!(s.available_models, ["current", "old"]);
            assert_eq!(
                s.buckets[0].start_ms,
                local_day_start_ms(NOW - 124 * ROLLING_DAY_MS, 0)
            );
            assert!(s.buckets.len() <= 45);
            assert_eq!(
                s.buckets.iter().map(|b| b.turns).sum::<u64>(),
                s.kpis.total_turns
            );
            assert_eq!(
                s.buckets.iter().map(|b| b.total_tokens).sum::<u64>(),
                s.kpis.total_tokens
            );
            assert_eq!(s.by_model[0].total_tokens, s.kpis.total_tokens);
            rows.extend(s.recent_logs);
        }
        assert_eq!(rows.len(), 326);
        let key = |r: &UsageLogEntry| match sort_by {
            UsageLogSortBy::TimeDesc => 0.0,
            UsageLogSortBy::CostDesc => r.cost_usd.unwrap_or(-1.0),
            UsageLogSortBy::TokensDesc => r.input_tokens as f64,
            UsageLogSortBy::LatencyDesc => r.latency_ms.unwrap_or(0) as f64,
            UsageLogSortBy::SpeedDesc => r.output_tps.unwrap_or(-1.0),
        };
        assert!(
            rows.windows(2).all(|w| {
                let [a, b] = w else { unreachable!() };
                (key(a), a.created_at_ms, &a.id) > (key(b), b.created_at_ms, &b.id)
            }),
            "{sort_by:?}"
        );
    }
}

#[test]
fn cli_match_is_one_to_one_and_never_crosses_instances() {
    let conn = db();
    conn.execute(
        "INSERT INTO run_usage (run_id,thread_id,instance_id,agent_id,input_tokens,created_at_ms)
         VALUES ('run','thread','work','codex',1,?1)",
        [NOW],
    )
    .unwrap();
    for (key, instance, ts) in [
        ("one", "work", NOW - 120_000),
        ("two", "work", NOW - 1_000),
        ("old", "work", NOW - 120_001),
        ("other", "home", NOW),
    ] {
        conn.execute(
            "INSERT INTO external_usage_records
             (record_key,instance_id,provider_kind,model_id,input_tokens,created_at_ms)
             VALUES (?1,?2,'codex','model',1,?3)",
            params![key, instance, ts],
        )
        .unwrap();
    }
    let s = summary(
        &conn,
        UsageSummaryParams {
            range: UsageRange::All,
            ..Default::default()
        },
    );
    assert_eq!(s.total_log_count, 4);
    assert!(s.recent_logs.iter().any(|l| l.id == "other"));
    assert!(s.recent_logs.iter().any(|l| l.id == "old"));
    let work = summary(
        &conn,
        UsageSummaryParams {
            range: UsageRange::All,
            instance_id: Some("work".into()),
            ..Default::default()
        },
    );
    assert_eq!(work.total_log_count, 3);
    assert_eq!(
        work.kpis.total_tokens,
        summarize_instance_usage_conn(&conn, "work", NOW)
            .unwrap()
            .total_tokens
    );
}
