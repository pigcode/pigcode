use super::*;
use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
use crate::state::{PrimaryNav, sample_usage_summary};
use pigcode_protocol::HostId;
use std::time::{Duration, Instant};

fn live_dashboard() -> (
    DesktopState,
    tokio::sync::mpsc::UnboundedReceiver<BridgeCommand>,
) {
    let (bridge, rx) = HostBridge::mock_channel();
    let mut s = DesktopState::new_live();
    s.attach_host_bridge(bridge);
    s.local_host_id = Some(HostId("first".into()));
    s.nav = PrimaryNav::Usage;
    (s, rx)
}

fn receive_request(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<BridgeCommand>,
) -> (HostId, u64, pigcode_protocol::methods::UsageSummaryParams) {
    loop {
        if let BridgeCommand::UsageSummary {
            host_id,
            request_id,
            params,
        } = rx.try_recv().unwrap()
        {
            return (host_id, request_id, params);
        }
    }
}

#[test]
fn latest_query_owns_results_and_loading_even_when_replies_arrive_out_of_order() {
    let (mut s, mut rx) = live_dashboard();
    s.request_usage_summary(false);
    let (host_id, old, _) = receive_request(&mut rx);
    s.set_usage_range(UsageRange::Last24Hours);
    let (_, middle, _) = receive_request(&mut rx);
    s.set_usage_range(UsageRange::All);
    let (_, current, p) = receive_request(&mut rx);
    assert_eq!(p.range, UsageRange::All);
    s.apply_bridge_event(BridgeEvent::UsageSummaryLoaded {
        host_id: host_id.clone(),
        request_id: middle,
        result: Err("late".into()),
    });
    assert!(s.usage.loading);
    assert!(s.usage.error.is_none());
    s.apply_bridge_event(BridgeEvent::UsageSummaryLoaded {
        host_id: host_id.clone(),
        request_id: current,
        result: Ok(sample_usage_summary(UsageRange::All)),
    });
    assert!(!s.usage.loading);
    s.apply_bridge_event(BridgeEvent::UsageSummaryLoaded {
        host_id,
        request_id: old,
        result: Ok(sample_usage_summary(UsageRange::Last7Days)),
    });
    assert_eq!(s.usage.summary.as_ref().unwrap().range, UsageRange::All);
}

#[test]
fn host_switch_clears_previous_query_before_dispatch_and_drops_previous_response() {
    let (mut s, mut rx) = live_dashboard();
    s.set_usage_search_query_immediate("session-on-first");
    let (host_id, request_id, _) = receive_request(&mut rx);
    s.usage.instance_filter = Some("work".into());
    s.usage.selected_log_id = Some("log".into());
    s.usage.summary = Some(sample_usage_summary(UsageRange::Last7Days));
    s.local_host_id = Some(HostId("second".into()));
    assert!(s.poll_usage_dashboard());
    let (next, _, p) = receive_request(&mut rx);
    assert_eq!(next.0, "second");
    assert_eq!(p.instance_id, None);
    assert_eq!(p.query, None);
    assert!(s.usage.search_edit.text.is_empty());
    assert!(s.usage.selected_log_id.is_none());
    assert!(s.usage.summary.is_none());
    s.apply_bridge_event(BridgeEvent::UsageSummaryLoaded {
        host_id,
        request_id,
        result: Ok(sample_usage_summary(UsageRange::All)),
    });
    assert!(s.usage.summary.is_none() && s.usage.loading);
}

#[test]
fn cancelling_calendar_edits_preserves_the_committed_end_and_live_uses_host_time() {
    let (mut s, mut rx) = live_dashboard();
    s.toggle_usage_date_picker();
    s.usage.custom_live_end = false;
    s.usage.start_date_edit.replace_text("2026-08-07");
    s.usage.end_date_edit.replace_text("2026-08-08");
    s.apply_usage_custom_range();
    let (_, _, first) = receive_request(&mut rx);
    assert!(first.end_ms.is_some());
    let label = active_range_button_label(&s);
    s.toggle_usage_date_picker();
    s.usage.custom_live_end = true;
    s.usage.open_dropdown = None;
    s.request_usage_summary(false);
    let (_, _, after_cancel) = receive_request(&mut rx);
    assert_eq!(after_cancel, first);
    assert_eq!(active_range_button_label(&s), label);
    s.toggle_usage_date_picker();
    assert!(!s.usage.custom_live_end);
    s.usage.custom_live_end = true;
    s.apply_usage_custom_range();
    let (_, _, live) = receive_request(&mut rx);
    assert!(live.end_ms.is_none());
    assert!(active_range_button_label(&s).ends_with("至今"));
}

#[test]
fn search_waits_for_the_last_edit_and_instance_drill_down_drops_old_session() {
    let (mut s, mut rx) = live_dashboard();
    s.request_usage_summary(false);
    let _ = receive_request(&mut rx);
    let past = Instant::now() - Duration::from_secs(1);
    s.usage.pending_search = "first".into();
    s.usage.last_search_edit_at = Some(past);
    s.usage.search_edit.replace_text("second");
    assert!(!s.poll_usage_dashboard());
    assert!(rx.try_recv().is_err());
    s.usage.last_search_edit_at = Some(past);
    assert!(s.poll_usage_dashboard());
    let (_, _, request) = receive_request(&mut rx);
    assert_eq!(request.query.as_deref(), Some("second"));
    s.open_usage_analytics_for_instance("work".into(), None);
    let (_, _, request) = receive_request(&mut rx);
    assert_eq!(request.instance_id.as_deref(), Some("work"));
    assert_eq!(request.query, None);
}

#[test]
fn explicit_driver_precedes_an_unrelated_provider_name_in_the_id() {
    let mut opt = DesktopState::default().usage_host_agents().remove(0);
    opt.id = "claude_backup".into();
    opt.agent_id = "acp".into();
    for (driver, kind) in [
        ("antigravity", "antigravity"),
        ("cursor", "cursor"),
        ("claudeAgent", "claude"),
        ("codex", "codex"),
        ("local", "other"),
    ] {
        opt.driver_kind = Some(driver.into());
        assert_eq!(DesktopState::provider_kind_for_agent(&opt), kind);
    }
}

#[test]
fn request_inspector_never_covers_filters_metrics_or_costs_when_resizing() {
    use rune::{Env, Runtime};
    let mut state = DesktopState::default();
    crate::scene_usage_detail_drawer_light(&mut state);
    let mut rt = Runtime::new(state, crate::view, (1360.0, 860.0), Env::new(false, 1.0));
    for (width, rail, font, full) in [
        (1360.0, 48.0, 13, false),
        (960.0, 48.0, 13, false),
        (960.0, 176.0, 18, true),
        (1100.0, 176.0, 15, false),
        (1600.0, 48.0, 13, true),
    ] {
        rt.update(|s, _| {
            s.rail_width = rail;
            s.appearance.ui_font_size = font;
            s.appearance.full_width_page = full;
        });
        rt.set_viewport((width, 620.0), 1.0);
        for _ in 0..4 {
            rt.frame(0.1);
        }
        rt.settle_all();
        rt.frame(0.0);
        let bounds = |key: &str| {
            rt.presented(key)
                .unwrap_or_else(|| panic!("missing {key}"))
                .0
        };
        let drawer = bounds("usage-detail-drawer");
        let column = bounds("usage-content-column");
        for key in [
            "usage-top-tabs",
            "usage-refresh-btn",
            "usage-search-input",
            "usage-filter-model-dd",
            "usage-total",
            "usage-cost",
            "usage-speed",
            "usage-turns",
            "usage-metric-tabs",
            "usage-log-cost-0",
            "usage-pagination-bar",
        ] {
            let r = bounds(key);
            assert!(
                r[2] > 0.0
                    && r[0] >= column[0] - 0.51
                    && r[0] + r[2] <= column[0] + column[2] + 0.51
                    && r[0] + r[2] < drawer[0],
                "{key} {r:?} escapes {column:?} at {width} rail {rail} font {font}"
            );
        }
        let a = bounds("usage-total");
        let b = bounds("usage-cost");
        assert!(a[0] + a[2] < b[0], "{a:?} vs {b:?}");
        assert!(drawer[0] + drawer[2] <= width && drawer[1] + drawer[3] <= 620.0);
        let close = bounds("usage-detail-drawer-close");
        assert!(close[0] > drawer[0] && close[0] + close[2] < width);
    }
}

#[test]
fn reselecting_an_active_filter_dismisses_without_another_query() {
    let (mut s, mut rx) = live_dashboard();
    s.usage.open_dropdown = Some(UsageDropdownKind::Model);
    s.set_usage_model_filter(None);
    assert!(s.usage.open_dropdown.is_none());
    s.usage.open_dropdown = Some(UsageDropdownKind::Instance);
    s.set_usage_instance_filter(None);
    assert!(s.usage.open_dropdown.is_none());
    assert!(rx.try_recv().is_err());
}

#[test]
fn calendar_clamps_whole_months_and_blank_end_includes_the_last_second() {
    use chrono::{Local, TimeZone};
    let (mut s, mut rx) = live_dashboard();
    s.usage.cal_year = 2020;
    s.usage.cal_month = 1;
    s.shift_usage_calendar_month(-1);
    assert_eq!((s.usage.cal_year, s.usage.cal_month), (2020, 1));
    s.shift_usage_calendar_month(i32::MAX);
    assert_eq!((s.usage.cal_year, s.usage.cal_month), (2099, 12));
    s.usage.start_date_edit.replace_text("2025-01-06");
    s.usage.end_date_edit.replace_text("2025-01-06");
    s.usage.start_time_edit.replace_text("");
    s.usage.end_time_edit.replace_text("");
    s.usage.custom_live_end = false;
    s.apply_usage_custom_range();
    let (_, _, request) = receive_request(&mut rx);
    let midnight = Local.with_ymd_and_hms(2025, 1, 7, 0, 0, 0).unwrap();
    assert_eq!(request.end_ms, Some(midnight.timestamp_millis()));
}

#[test]
fn narrow_layout_is_ready_before_the_first_measurement_callback() {
    use rune::{Env, Runtime};
    let mut state = DesktopState::default();
    crate::scene_usage_detail_drawer_light(&mut state);
    let mut rt = Runtime::new(state, crate::view, (960.0, 620.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let (cost, _) = rt.presented("usage-log-cost-0").unwrap();
    let (drawer, _) = rt.presented("usage-detail-drawer").unwrap();
    assert!(cost[0] + cost[2] < drawer[0], "{cost:?} vs {drawer:?}");
    let (total, _) = rt.presented("usage-total").unwrap();
    let (speed, _) = rt.presented("usage-speed").unwrap();
    assert!(total[1] + total[3] < speed[1]);
}

#[test]
fn six_week_calendar_keeps_validation_and_actions_in_view() {
    use rune::{Env, Runtime};
    let mut state = DesktopState::default();
    crate::scene_usage_detail_drawer_dark(&mut state);
    state.appearance.ui_font_size = 18;
    state.toggle_usage_date_picker();
    state.usage.cal_year = 2026;
    state.usage.cal_month = 11;
    state.pick_usage_calendar_day(2026, 11, 30);
    state.pick_usage_calendar_day(2026, 11, 1);
    state.apply_usage_custom_range();
    assert!(state.usage.date_error.is_some());
    let mut rt = Runtime::new(state, crate::view, (960.0, 620.0), Env::new(true, 1.0));
    for _ in 0..4 {
        rt.frame(0.1);
    }
    rt.settle_all();
    rt.frame(0.0);
    for key in [
        "usage-cal-day-2026-11-30",
        "usage-custom-range-apply",
        "usage-custom-range-cancel",
    ] {
        let (r, _) = rt.presented(key).unwrap();
        assert!(r[1] > 0.0 && r[1] + r[3] < 620.0, "{key}: {r:?}");
    }
}

#[test]
fn quota_refresh_is_per_host_even_with_auto_refresh_disabled() {
    let (mut s, mut rx) = live_dashboard();
    s.usage.refresh_interval_secs = 0;
    s.open_usage_page();
    let (first, _, _) = receive_request(&mut rx);
    assert!(
        matches!(rx.try_recv().unwrap(),BridgeCommand::AgentUsageCheck{host_id,instance_id:None,..} if host_id==first)
    );
    s.local_host_id = Some(HostId("second".into()));
    assert!(s.poll_usage_dashboard());
    let (second, _, _) = receive_request(&mut rx);
    assert!(
        matches!(rx.try_recv().unwrap(),BridgeCommand::AgentUsageCheck{host_id,instance_id:None,..} if host_id==second)
    );
    s.apply_bridge_event(BridgeEvent::AgentUsageChecked {
        force_refresh: false,
        host_id: first,
        instance_id: None,
        result: Err("first failed".into()),
    });
    assert!(s.usage_quotas_pending());
    s.apply_bridge_event(BridgeEvent::AgentUsageChecked {
        force_refresh: false,
        host_id: second,
        instance_id: None,
        result: Err("second failed".into()),
    });
    assert!(!s.usage_quotas_pending());
}

#[test]
fn paging_and_sorting_preserve_table_height_and_restore_previous_page_on_failure() {
    let (mut state, mut rx) = live_dashboard();
    state.request_usage_summary(false);
    let (host_id, request_id, query) = receive_request(&mut rx);
    let mut page = sample_usage_summary(query.range);
    page.total_log_count = 49;
    page.page_size = 25;
    state.apply_bridge_event(BridgeEvent::UsageSummaryLoaded {
        host_id: host_id.clone(),
        request_id,
        result: Ok(page.clone()),
    });
    state.set_usage_page(1);
    let (_, next, sent) = receive_request(&mut rx);
    assert_eq!(sent.page, 1);
    assert_eq!(state.usage.summary.as_ref(), Some(&page));
    assert_eq!(state.usage_total_pages(), 2);
    state.apply_bridge_event(BridgeEvent::UsageSummaryLoaded {
        host_id: host_id.clone(),
        request_id: next,
        result: Err("offline".into()),
    });
    assert_eq!(state.usage.page, 0);
    assert_eq!(state.usage.summary.as_ref(), Some(&page));
    state.set_usage_page(1);
    let (_, retry, _) = receive_request(&mut rx);
    page.page = 1;
    state.apply_bridge_event(BridgeEvent::UsageSummaryLoaded {
        host_id: host_id.clone(),
        request_id: retry,
        result: Ok(page.clone()),
    });
    state.set_usage_log_sort(UsageLogSortBy::CostDesc);
    let (_, sort, sent) = receive_request(&mut rx);
    assert_eq!(sent.page, 0);
    assert_eq!(state.usage.summary.as_ref(), Some(&page));
    assert_eq!(state.usage.query.as_ref().unwrap().sort_by, query.sort_by);
    state.apply_bridge_event(BridgeEvent::UsageSummaryLoaded {
        host_id,
        request_id: sort,
        result: Err("offline".into()),
    });
    assert_eq!(state.usage.page, 1);
    assert_eq!(state.usage.sort_by, query.sort_by);
    state.set_usage_model_filter(Some("new-model".into()));
    assert!(state.usage.summary.is_none());
}

#[test]
fn errors_can_retain_data_only_for_the_exact_same_filters() {
    let (mut s, mut rx) = live_dashboard();
    s.request_usage_summary(false);
    let (host_id, request_id, query) = receive_request(&mut rx);
    s.apply_bridge_event(BridgeEvent::UsageSummaryLoaded {
        host_id,
        request_id,
        result: Ok(sample_usage_summary(query.range)),
    });
    s.request_usage_summary(true);
    let (host_id, request_id, _) = receive_request(&mut rx);
    s.apply_bridge_event(BridgeEvent::UsageSummaryLoaded {
        host_id,
        request_id,
        result: Err("refresh failed".into()),
    });
    assert!(s.usage.summary.is_some() && s.usage.error.is_some());
    s.set_usage_range(UsageRange::Today);
    assert!(s.usage.summary.is_none());
    let (host_id, request_id, _) = receive_request(&mut rx);
    s.apply_bridge_event(BridgeEvent::UsageSummaryLoaded {
        host_id,
        request_id,
        result: Err("new range failed".into()),
    });
    assert!(s.usage.summary.is_none() && s.usage.error.is_some());
}

#[test]
fn offline_background_checks_do_not_send_rpcs_or_displace_action_feedback() {
    let (mut s, mut rx) = live_dashboard();
    let host = HostId("offline-peer".into());
    s.store.register_host(pigcode_protocol::HostSummary {
        id: host.clone(),
        name: "离线工作站".into(),
        is_local: false,
        protocol_version: 1,
    });
    s.settings.active_host_id = host.0.clone();
    s.show_toast("输入已保留");
    s.check_agent_versions(None, false);
    assert!(!s.settings.agent_version_checking);
    assert!(!s.settings.agent_version_checked_hosts.contains(&host.0));
    s.check_agent_usage(None, false);
    assert!(rx.try_recv().is_err());
    assert!(!s.settings.agent_usage_checking);
    assert!(!s.settings.agent_usage_checked_hosts.contains(&host.0));
    s.apply_bridge_event(BridgeEvent::AgentUsageChecked {
        host_id: host.clone(),
        force_refresh: false,
        instance_id: None,
        result: Err("offline".into()),
    });
    assert_eq!(s.toast_message.as_deref(), Some("输入已保留"));
    s.check_agent_usage(None, true);
    assert!(s.toast_message.as_deref().unwrap().contains("主机当前离线"));
    assert!(!s.usage.pending_quota_hosts.contains(&host));
    assert!(rx.try_recv().is_err());
}
