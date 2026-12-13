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
    s.usage.draft_live_end = false;
    s.usage.start_date_edit.replace_text("2026-08-07");
    s.usage.end_date_edit.replace_text("2026-08-08");
    s.apply_usage_custom_range();
    let (_, _, first) = receive_request(&mut rx);
    assert!(first.end_ms.is_some());
    let label = active_range_button_label(&s);
    s.toggle_usage_date_picker();
    s.usage.draft_live_end = true;
    s.usage.open_dropdown = None;
    s.request_usage_summary(false);
    let (_, _, after_cancel) = receive_request(&mut rx);
    assert_eq!(after_cancel, first);
    assert_eq!(active_range_button_label(&s), label);
    s.toggle_usage_date_picker();
    assert!(!s.usage.draft_live_end);
    s.usage.draft_live_end = true;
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
    s.usage.pending_search = Some(("first".into(), past));
    s.usage.search_edit.replace_text("second");
    assert!(!s.poll_usage_dashboard());
    assert!(rx.try_recv().is_err());
    s.usage.pending_search.as_mut().unwrap().1 = past;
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
