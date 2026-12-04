//! Dedicated full-width「用量」dashboard v2 (`PrimaryNav::Usage`):
//! - Top-level dual-tab architecture: `用量分析` (Analytics) vs `账号额度` (Account Quotas)
//! - Single-row header with auto-refresh selector, `cc-switch`-inspired date-range & calendar
//!   popover (presets + interactive month grid + start/end date/time + 「实时至今」), and refresh
//! - Compact 1-line filter bar (active brands + cascading instance/model dropdowns + search + reset)
//! - 5-column flat hairline Hero KPI strip + dominant `rune::canvas_with` stacked trend chart
//!   (`Token | 费用 | 请求数`)
//! - Master-Detail table (`请求明细 | 按模型 | 按实例`, server-side sorting & pagination) paired
//!   with a flat hairline `360px` right-hand Request Detail Drawer (`↑`/`↓`/`Esc` navigation,
//!   output `tok/s`, total latency, TTFT, decode time, 4-segment token breakdown, 6dp 4-channel
//!   cost breakdown, and clickable `session_id` filter)
//! - Strict adherence to `agents/desktop-settings-style.md` (ChatGPT flat hairline style, zero
//!   outer bordered cards, uniform font weight across states, zero double hover, instant transitions).

use std::collections::HashMap;

use chrono::{Datelike, Local, NaiveDate, TimeZone};
use pigcode_protocol::methods::UsageSummaryResult;
use pigcode_protocol::{
    AgentInstanceOption, AgentUsageUnavailableReason, AgentUsageWindow, UsageInstanceBreakdown,
    UsageLogEntry, UsageLogSortBy, UsageModelBreakdown, UsageRange,
};
use rune::{
    Color, El, ScrollSpec, Shape, Tx, canvas_with, col, el, hairline, icon, row, text,
};
use rune_kit::{Placement, Switch, TextInput, popover, scrim};

use crate::host_bridge::format_relative_timestamp;
use crate::state::{
    DesktopState, UsageAggSortBy, UsageChartMetric, UsageDateField, UsageDetailTab,
    UsageDropdownKind, UsageTopTab,
};
use crate::ui::icons;
use crate::ui::settings::{
    instant_interactive, pill_secondary_btn, quiet_badge, settings_group_header,
};
use crate::ui::settings_agents::{
    format_compact_tokens, format_cost_usd, format_remaining_percent, format_reset_countdown,
};
use crate::ui::theme::{PigcodeTheme, hex_rgb, parse_hex_rgb};

/// Color thresholds for T3-aligned **remaining** quota percentage (`0.0..=100.0`).
#[must_use]
pub fn remaining_quota_color(remaining_pct: f64, t: &PigcodeTheme) -> Color {
    if remaining_pct <= 10.0 {
        t.danger
    } else if remaining_pct <= 25.0 {
        t.warning
    } else {
        t.primary_bg
    }
}

/// Computes T3-style linear pacing fraction (`time_left / window_duration`) in `0.02..=0.98`.
/// When `remaining_frac > pacing_frac`, spending is slower than linear pace; when below, faster.
#[must_use]
pub fn compute_pacing_fraction(win: &AgentUsageWindow, now_ms: i64) -> Option<f32> {
    let mins = win.window_duration_mins.filter(|&m| m > 0)?;
    let resets_at = win.resets_at_ms.filter(|&r| r > now_ms)?;
    let total_ms = (mins as f64) * 60_000.0;
    let time_left_ms = (resets_at - now_ms) as f64;
    let frac = (time_left_ms / total_ms).clamp(0.0, 1.0) as f32;
    (0.02..=0.98).contains(&frac).then_some(frac)
}

/// Vector remaining-quota progress bar with optional 1px vertical linear-pacing tick (`rune::canvas_with`).
pub fn build_remaining_quota_bar(
    remaining_pct: f32,
    pacing_frac: Option<f32>,
    bar_color: Color,
    track_color: Color,
    tick_color: Color,
    height: f32,
) -> El {
    let clamped = remaining_pct.clamp(0.0, 100.0);
    canvas_with(move |size, _scale| {
        let w = size[0].max(1.0);
        let h = size[1].max(1.0);
        let r = h * 0.5;
        let mut shape = Shape::new().rounded_rect([0.0, 0.0, w, h], r, track_color);
        let fill_w = (w * (clamped / 100.0)).clamp(0.0, w);
        if fill_w > 0.5 {
            shape = shape.rounded_rect([0.0, 0.0, fill_w.max(h.min(w)), h], r, bar_color);
        }
        if let Some(p) = pacing_frac {
            let tick_w = 1.25;
            let tick_x = (w * p - tick_w * 0.5).clamp(1.0, (w - tick_w - 1.0).max(1.0));
            shape = shape.rect([tick_x, 0.0, tick_w, h], tick_color);
        }
        shape
    })
    .w_full()
    .h(height)
    .a11y_hidden()
}

/// Entry point for the full-width dedicated「用量」page (`PrimaryNav::Usage`).
pub fn build_usage_main(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let selected_log = resolve_selected_log(state);
    let drawer_open = selected_log.is_some();

    let header = build_header(state, t, layer);
    let mut page_col = col()
        .key("usage-content-column")
        .w_full()
        .min_w(0.0)
        .pb(36.0)
        .gap(20.0)
        .child(header);

    match state.usage.top_tab {
        UsageTopTab::Analytics => {
            page_col = page_col
                .child(build_filter_bar(state, t, layer))
                .child(build_hero_kpi_strip(state, t))
                .child(build_trend_chart_section(state, t))
                .child(build_detail_section(state, t, layer, drawer_open));
        }
        UsageTopTab::Quotas => {
            page_col = page_col.child(build_quotas_tab_body(state, t));
        }
    }

    if !state.appearance.full_width_page && !drawer_open {
        page_col = page_col.max_w(1160.0);
    }

    let h_pad = if drawer_open { 24.0 } else { 32.0 };
    let main_scroll = col()
        .key("usage-main-scroll")
        .grow(1.0)
        .shrink()
        .min_w(340.0)
        .h_full()
        .px(h_pad)
        .py(24.0)
        .items_center()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(page_col);

    let mut shell = row()
        .key("usage-page-shell")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.content_bg)
        .child(main_scroll);

    if let Some((log, idx, total_in_page)) = selected_log {
        shell = shell
            .child(el().w(0.5).h_full().fill(t.hairline))
            .child(build_request_detail_drawer(log, idx, total_in_page, t));
    }

    shell
}

fn resolve_selected_log(state: &DesktopState) -> Option<(&UsageLogEntry, usize, usize)> {
    if state.usage.top_tab != UsageTopTab::Analytics
        || state.usage.detail_tab != UsageDetailTab::RecentLogs
    {
        return None;
    }
    let sel_id = state.usage.selected_log_id.as_deref()?;
    let logs = &state.usage.summary.as_ref()?.recent_logs;
    let idx = logs.iter().position(|l| l.id == sel_id)?;
    Some((&logs[idx], idx, logs.len()))
}

// ============================================================================
// 1. Single-Row Header (Title + Top Tabs + Contextual Controls)
// ============================================================================

fn build_header(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let agents = state.usage_host_agents();
    let host_label = state
        .hosts
        .iter()
        .find(|h| h.id == state.usage_host_id().0)
        .map_or_else(|| "本机".to_owned(), |h| h.name.clone());

    let synced_caption = state
        .usage
        .summary
        .as_ref()
        .filter(|s| s.synced_at_ms > 0)
        .map(|s| format!("最近同步：{}", format_relative_ms(s.synced_at_ms)))
        .unwrap_or_else(|| {
            if state.usage.loading {
                "正在同步本地记录（首次升级约需 10–15 秒）…".to_owned()
            } else {
                "准备同步本地记录".to_owned()
            }
        });

    let source_count = active_brand_list(state, &agents).len();
    let subtitle = if let Some(ref err) = state.usage.error {
        err.clone()
    } else if source_count > 0 {
        format!("{host_label} · {synced_caption} · {source_count} 个数据源")
    } else {
        format!("{host_label} · {synced_caption}")
    };
    let subtitle_color = if state.usage.error.is_some() {
        t.danger
    } else {
        t.text_muted
    };

    // Subtle 6px semantic dot on `账号额度` if any enabled account has remaining quota <= 25%.
    let lowest_remaining = lowest_remaining_quota_pct(&agents);
    let quota_alert_dot: Option<Color> = lowest_remaining.and_then(|pct| {
        if pct <= 10.0 {
            Some(t.danger)
        } else if pct <= 25.0 {
            Some(t.warning)
        } else {
            None
        }
    });

    // Top-level inline switcher: `用量分析 | 账号额度` (uniform `ty_caption` weight, zero jump).
    let mut top_tabs = row().key("usage-top-tabs").gap(4.0).center_y();
    let tab_specs: [(&'static str, &'static str, UsageTopTab, Option<Color>); 2] = [
        ("usage-top-tab-analytics", "用量分析", UsageTopTab::Analytics, None),
        ("usage-top-tab-quotas", "账号额度", UsageTopTab::Quotas, quota_alert_dot),
    ];
    for (el_key, label, tab, dot_color) in tab_specs {
        let active = state.usage.top_tab == tab;
        let mut btn = instant_interactive(
            row()
                .key(el_key)
                .role("tab")
                .label(label)
                .h(28.0)
                .px(11.0)
                .radius(8.0)
                .gap(6.0)
                .center_y()
                .cursor(t.interactive_cursor())
                .fill(if active { t.selected } else { Color::TRANSPARENT })
                .on_press(move |s: &mut DesktopState| s.set_usage_top_tab(tab)),
        );
        if !active {
            btn = btn.hover(t.hover).press(t.selected);
        }
        btn = btn.child(text(label).font(t.ty_caption).color(if active {
            t.text_primary
        } else {
            t.text_muted
        }));
        if let Some(dc) = dot_color {
            btn = btn.child(el().size(6.0, 6.0).radius(3.0).fill(dc));
        }
        top_tabs = top_tabs.child(btn);
    }

    let left_block = col()
        .gap(4.0)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .child(
            row()
                .gap(16.0)
                .center_y()
                .child(text("用量").font(t.ty_page_title).color(t.text_primary))
                .child(top_tabs),
        )
        .child(
            text(subtitle)
                .font(t.ty_caption)
                .color(subtitle_color)
                .truncate(),
        );

    let mut right_controls = row().gap(8.0).center_y();
    match state.usage.top_tab {
        UsageTopTab::Analytics => {
            right_controls = right_controls
                .child(build_auto_refresh_dropdown(state, t, layer))
                .child(build_date_range_trigger(state, t, layer));
        }
        UsageTopTab::Quotas => {
            right_controls =
                right_controls.child(build_ring_binding_dropdown(state, &agents, t, layer));
        }
    }

    let refresh_busy = state.usage.loading || state.settings.agent_usage_checking;
    let refresh_btn = pill_secondary_btn(
        "usage-refresh-btn",
        if refresh_busy { "同步中…" } else { "刷新" },
        Some(&icons::REFRESH),
        false,
        t,
        |s| s.refresh_usage_page(),
    );
    right_controls = right_controls.child(refresh_btn);

    col()
        .key("usage-page-header")
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(16.0)
                .center_y()
                .child(left_block)
                .child(right_controls),
        )
        .child(hairline(t.hairline))
}

fn build_auto_refresh_dropdown(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let open = state.usage.open_dropdown == Some(UsageDropdownKind::RefreshInterval);
    let label = match state.usage.refresh_interval_secs {
        0 => "自动：关".to_owned(),
        s => format!("每 {s}s"),
    };
    let mut trigger = instant_interactive(
        row()
            .key("usage-auto-refresh-dd")
            .role("button")
            .label("自动刷新间隔")
            .h(30.0)
            .px(10.0)
            .radius(15.0)
            .gap(5.0)
            .center_y()
            .fill(if open { t.selected } else { t.content_bg })
            .border(0.5, t.control_border)
            .cursor(t.interactive_cursor())
            .on_press(|s: &mut DesktopState| {
                s.usage.open_dropdown =
                    if s.usage.open_dropdown == Some(UsageDropdownKind::RefreshInterval) {
                        None
                    } else {
                        Some(UsageDropdownKind::RefreshInterval)
                    };
            }),
    );
    if !open {
        trigger = trigger.hover(t.hover).press(t.selected);
    }
    trigger = trigger
        .child(icon(&icons::CLOCK, 12.0).color(if state.usage.refresh_interval_secs > 0 {
            t.text_secondary
        } else {
            t.text_muted
        }))
        .child(text(label).font(t.ty_caption).color(t.text_primary))
        .child(icon(&icons::CHEVRON_DOWN, 11.0).color(t.text_muted));

    if open {
        let options: [(&'static str, u64); 5] = [
            ("关闭自动刷新", 0),
            ("每 5 秒", 5),
            ("每 10 秒", 10),
            ("每 30 秒", 30),
            ("每 60 秒", 60),
        ];
        let mut menu = col()
            .key("usage-auto-refresh-popover")
            .w(152.0)
            .padding(6.0)
            .gap(2.0);
        for (opt_label, secs) in options {
            let selected = state.usage.refresh_interval_secs == secs;
            menu = menu.child(build_dropdown_item(
                format!("usage-refresh-opt-{secs}"),
                opt_label,
                selected,
                None,
                t,
                move |s| s.set_usage_refresh_interval(secs),
            ));
        }
        mount_dropdown_surface(
            "usage-auto-refresh-dd",
            "usage-auto-refresh-scrim",
            Placement::BottomEnd,
            menu,
            t,
            layer,
        );
    }

    trigger
}

fn build_date_range_trigger(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let open = state.usage.open_dropdown == Some(UsageDropdownKind::DateRange);
    let label = active_range_button_label(state);
    let mut trigger = instant_interactive(
        row()
            .key("usage-date-range-trigger")
            .role("button")
            .label("选择时间范围")
            .h(30.0)
            .px(11.0)
            .radius(15.0)
            .gap(6.0)
            .center_y()
            .fill(if open { t.selected } else { t.content_bg })
            .border(0.5, t.control_border)
            .cursor(t.interactive_cursor())
            .on_press(|s: &mut DesktopState| s.toggle_usage_date_picker()),
    );
    if !open {
        trigger = trigger.hover(t.hover).press(t.selected);
    }
    trigger = trigger
        .child(icon(&icons::CALENDAR, 12.5).color(t.text_secondary))
        .child(text(label).font(t.ty_caption).color(t.text_primary))
        .child(icon(&icons::CHEVRON_DOWN, 11.0).color(t.text_muted));

    if open {
        let panel = build_date_range_popover(state, t);
        mount_dropdown_surface(
            "usage-date-range-trigger",
            "usage-date-range-scrim",
            Placement::BottomEnd,
            panel,
            t,
            layer,
        );
    }

    trigger
}

fn build_date_range_popover(state: &DesktopState, t: &PigcodeTheme) -> El {
    // Left quick-preset rail
    let presets: [(&'static str, &'static str, UsageRange); 6] = [
        ("today", "今日", UsageRange::Today),
        ("24h", "近 24 小时", UsageRange::Last24Hours),
        ("7d", "近 7 天", UsageRange::Last7Days),
        ("14d", "近 14 天", UsageRange::Last14Days),
        ("30d", "近 30 天", UsageRange::Last30Days),
        ("all", "全部历史", UsageRange::All),
    ];
    let mut left_col = col().w(120.0).padding(8.0).gap(2.0);
    left_col = left_col.child(
        el().px(8.0)
            .py(4.0)
            .child(text("快捷范围").font(t.ty_small).color(t.text_muted)),
    );
    for (slug, lbl, range) in presets {
        let active = state.usage.range == range;
        left_col = left_col.child(build_dropdown_item(
            format!("usage-range-preset-{slug}"),
            lbl,
            active,
            None,
            t,
            move |s| s.set_usage_range(range),
        ));
    }

    // Right interactive calendar + custom inputs
    let year = state.usage.cal_year;
    let month = state.usage.cal_month;
    let cal_header = row()
        .w_full()
        .center_y()
        .child(
            instant_interactive(
                el().key("usage-cal-prev-month")
                    .size(24.0, 24.0)
                    .radius(6.0)
                    .center()
                    .hover(t.hover)
                    .press(t.selected)
                    .cursor(t.interactive_cursor())
                    .on_press(|s: &mut DesktopState| s.shift_usage_calendar_month(-1)),
            )
            .child(icon(&icons::CHEVRON_LEFT, 13.0).color(t.text_secondary)),
        )
        .child(
            el().grow(1.0).center().child(
                text(format!("{year} 年 {month:02} 月"))
                    .font(t.ty_caption)
                    .color(t.text_primary),
            ),
        )
        .child(
            instant_interactive(
                el().key("usage-cal-next-month")
                    .size(24.0, 24.0)
                    .radius(6.0)
                    .center()
                    .hover(t.hover)
                    .press(t.selected)
                    .cursor(t.interactive_cursor())
                    .on_press(|s: &mut DesktopState| s.shift_usage_calendar_month(1)),
            )
            .child(icon(&icons::CHEVRON_RIGHT, 13.0).color(t.text_secondary)),
        );

    // Weekday header (Mon..Sun)
    let mut week_row = row().w_full().gap(2.0);
    for wd in ["一", "二", "三", "四", "五", "六", "日"] {
        week_row = week_row.child(
            el().grow(1.0)
                .h(20.0)
                .center()
                .child(text(wd).font(t.ty_small).color(t.text_muted)),
        );
    }

    // Parse draft start & end dates for range highlight
    let draft_start =
        NaiveDate::parse_from_str(state.usage.start_date_edit.text.trim(), "%Y-%m-%d").ok();
    let draft_end = if state.usage.custom_live_end {
        Some(Local::now().date_naive())
    } else {
        NaiveDate::parse_from_str(state.usage.end_date_edit.text.trim(), "%Y-%m-%d").ok()
    };
    let today = Local::now().date_naive();

    let first_of_month = NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(today);
    let leading_blanks = first_of_month.weekday().num_days_from_monday() as usize;
    let days_in_month = days_in_calendar_month(year, month);

    let mut grid = col().w_full().gap(2.0);
    let total_cells = leading_blanks + days_in_month as usize;
    let rows_needed = total_cells.div_ceil(7).max(5);
    for r in 0..rows_needed {
        let mut r_el = row().w_full().gap(2.0);
        for c in 0..7 {
            let idx = r * 7 + c;
            if idx < leading_blanks || idx >= total_cells {
                r_el = r_el.child(el().grow(1.0).h(26.0));
                continue;
            }
            let day = (idx - leading_blanks + 1) as u32;
            let cell_date = NaiveDate::from_ymd_opt(year, month, day);
            let is_endpoint =
                cell_date.is_some_and(|d| Some(d) == draft_start || Some(d) == draft_end);
            let is_in_range = match (cell_date, draft_start, draft_end) {
                (Some(d), Some(s), Some(e)) if s <= e => d > s && d < e,
                _ => false,
            };
            let is_today = cell_date == Some(today);

            let mut cell = instant_interactive(
                el().key(format!("usage-cal-day-{year}-{month}-{day}"))
                    .grow(1.0)
                    .h(26.0)
                    .radius(6.0)
                    .center()
                    .cursor(t.interactive_cursor())
                    .on_press(move |s: &mut DesktopState| {
                        s.pick_usage_calendar_day(year, month, day);
                    }),
            );

            let fg = if is_endpoint {
                cell = cell.fill(t.primary_bg);
                t.primary_fg
            } else if is_in_range {
                cell = cell.fill(t.selected);
                t.text_primary
            } else {
                cell = cell.hover(t.hover).press(t.selected);
                if is_today {
                    cell = cell.border(0.5, t.control_border);
                    t.text_primary
                } else {
                    t.text_secondary
                }
            };
            r_el = r_el.child(cell.child(text(format!("{day}")).font(t.ty_small).color(fg)));
        }
        grid = grid.child(r_el);
    }

    // Start / End input rows
    let start_active = state.usage.date_field == UsageDateField::Start;
    let end_active = state.usage.date_field == UsageDateField::End;

    let start_row = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(build_date_field_tag(
            "usage-cal-field-start",
            "开始",
            start_active,
            t,
            |s| {
                s.usage.date_field = UsageDateField::Start;
            },
        ))
        .child(build_compact_text_field(
            None,
            &state.usage.start_date_edit,
            "开始日期",
            "YYYY-MM-DD",
            t,
            |s| &mut s.usage.start_date_edit,
        ))
        .child(build_compact_text_field(
            Some(74.0),
            &state.usage.start_time_edit,
            "开始时间",
            "00:00",
            t,
            |s| &mut s.usage.start_time_edit,
        ));

    let end_row = if state.usage.custom_live_end {
        row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(build_date_field_tag(
                "usage-cal-field-end",
                "结束",
                end_active,
                t,
                |s| {
                    s.usage.date_field = UsageDateField::End;
                },
            ))
            .child(
                el().h(28.0)
                    .px(10.0)
                    .radius(8.0)
                    .grow(1.0)
                    .center_y()
                    .fill(t.selected)
                    .child(
                        text("实时至今（随刷新滚动）")
                            .font(t.ty_small)
                            .color(t.text_secondary),
                    ),
            )
    } else {
        row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(build_date_field_tag(
                "usage-cal-field-end",
                "结束",
                end_active,
                t,
                |s| {
                    s.usage.date_field = UsageDateField::End;
                },
            ))
            .child(build_compact_text_field(
                None,
                &state.usage.end_date_edit,
                "结束日期",
                "YYYY-MM-DD",
                t,
                |s| &mut s.usage.end_date_edit,
            ))
            .child(build_compact_text_field(
                Some(74.0),
                &state.usage.end_time_edit,
                "结束时间",
                "23:59",
                t,
                |s| &mut s.usage.end_time_edit,
            ))
    };

    let live_toggle_row = row()
        .w_full()
        .center_y()
        .child(
            text("结束时间实时至今")
                .font(t.ty_small)
                .color(t.text_secondary)
                .grow(1.0),
        )
        .child(
            Switch::new(state.usage.custom_live_end)
                .flat()
                .label("结束时间实时至今")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.usage.custom_live_end = !s.usage.custom_live_end;
                    s.usage.date_error = None;
                })
                .build(&t.kit),
        );

    let mut right_col = col()
        .w(292.0)
        .padding(12.0)
        .gap(10.0)
        .child(cal_header)
        .child(week_row)
        .child(grid)
        .child(hairline(t.hairline))
        .child(start_row)
        .child(end_row)
        .child(live_toggle_row);

    if let Some(ref err) = state.usage.date_error {
        right_col = right_col.child(text(err.clone()).font(t.ty_small).color(t.danger));
    }

    let footer = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(el().grow(1.0))
        .child(
            instant_interactive(
                el().key("usage-custom-range-cancel")
                    .h(28.0)
                    .px(10.0)
                    .radius(14.0)
                    .center()
                    .hover(t.hover)
                    .press(t.selected)
                    .cursor(t.interactive_cursor())
                    .on_press(|s: &mut DesktopState| {
                        s.usage.open_dropdown = None;
                        s.usage.date_error = None;
                    }),
            )
            .child(text("取消").font(t.ty_caption).color(t.text_secondary)),
        )
        .child(
            instant_interactive(
                el().key("usage-custom-range-apply")
                    .h(28.0)
                    .px(12.0)
                    .radius(14.0)
                    .center()
                    .fill(t.primary_bg)
                    .cursor(t.interactive_cursor())
                    .on_press(|s: &mut DesktopState| s.apply_usage_custom_range()),
            )
            .child(text("应用范围").font(t.ty_caption).color(t.primary_fg)),
        );
    right_col = right_col.child(footer);

    row()
        .key("usage-date-picker-popover")
        .child(left_col)
        .child(el().w(0.5).h_full().fill(t.hairline))
        .child(right_col)
}

fn build_date_field_tag(
    key: &'static str,
    label: &'static str,
    active: bool,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let mut tag = instant_interactive(
        el().key(key)
            .w(44.0)
            .h(28.0)
            .radius(6.0)
            .center()
            .fill(if active { t.selected } else { Color::TRANSPARENT })
            .cursor(t.interactive_cursor())
            .on_press(on_press),
    );
    if !active {
        tag = tag.hover(t.hover).press(t.selected);
    }
    tag.child(text(label).font(t.ty_small).color(if active {
        t.text_primary
    } else {
        t.text_muted
    }))
}

fn build_compact_text_field(
    width: Option<f32>,
    edit: &rune::TextEdit,
    label: &'static str,
    placeholder: &'static str,
    t: &PigcodeTheme,
    on_edit: impl Fn(&mut DesktopState) -> &mut rune::TextEdit + 'static,
) -> El {
    let input = TextInput::new(edit)
        .plain()
        .label(label)
        .placeholder(placeholder)
        .text_style(t.ty_small)
        .height(22.0)
        .width(None)
        .on_edit(on_edit)
        .on_submit(|s: &mut DesktopState, _| s.apply_usage_custom_range())
        .build(&t.kit);

    let wrap = el()
        .h(28.0)
        .px(8.0)
        .radius(8.0)
        .center_y()
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .child(input);
    match width {
        Some(w) => wrap.w(w),
        None => wrap.grow(1.0).shrink().min_w(0.0),
    }
}

fn build_ring_binding_dropdown(
    state: &DesktopState,
    agents: &[AgentInstanceOption],
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let ring = state.resolve_usage_ring_state();
    let ring_label = if ring.is_auto {
        "圆环：自动".to_owned()
    } else {
        format!("圆环：{}", ring.instance_name)
    };
    let ring_open = state.usage.open_dropdown == Some(UsageDropdownKind::Ring);
    let mut trigger = instant_interactive(
        row()
            .key("usage-ring-selector-dd")
            .role("button")
            .label("配置左下角圆环显示的账号")
            .h(30.0)
            .px(11.0)
            .radius(15.0)
            .gap(6.0)
            .center_y()
            .fill(if ring_open { t.selected } else { t.content_bg })
            .border(0.5, t.control_border)
            .cursor(t.interactive_cursor())
            .on_press(|s: &mut DesktopState| {
                s.usage.open_dropdown = if s.usage.open_dropdown == Some(UsageDropdownKind::Ring) {
                    None
                } else {
                    Some(UsageDropdownKind::Ring)
                };
            }),
    );
    if !ring_open {
        trigger = trigger.hover(t.hover).press(t.selected);
    }
    trigger = trigger
        .child(text(ring_label).font(t.ty_caption).color(t.text_primary))
        .child(icon(&icons::CHEVRON_DOWN, 11.0).color(t.text_muted));

    if ring_open {
        let mut menu = col()
            .key("usage-ring-popover")
            .w(232.0)
            .max_h(280.0)
            .padding(6.0)
            .gap(2.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        menu = menu.child(build_dropdown_item(
            "usage-ring-opt-auto".into(),
            "自动（当前或最低剩余）",
            state.usage_ring_instance_id.is_none(),
            None,
            t,
            |s| s.set_usage_ring_instance(None),
        ));
        for inst in agents {
            let iid = inst.id.clone();
            let selected = state.usage_ring_instance_id.as_deref() == Some(inst.id.as_str());
            let pct_hint = critical_used_pct(inst)
                .map(|used| format!("余 {}", format_remaining_percent(used)));
            menu = menu.child(build_dropdown_item(
                format!("usage-ring-opt-{}", inst.id),
                &inst.display_name,
                selected,
                pct_hint.as_deref(),
                t,
                move |s| s.set_usage_ring_instance(Some(iid.clone())),
            ));
        }
        mount_dropdown_surface(
            "usage-ring-selector-dd",
            "usage-ring-scrim",
            Placement::BottomEnd,
            menu,
            t,
            layer,
        );
    }

    trigger
}

// ============================================================================
// 2. Compact 1-Line Filter Bar (Active Brands + Instance + Model + Search + Reset)
// ============================================================================

fn build_filter_bar(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let agents = state.usage_host_agents();
    let active_brands = active_brand_list(state, &agents);

    let mut brand_row = row().key("usage-brand-filter").gap(2.0).center_y();
    brand_row = brand_row.child(build_inline_pill(
        "usage-brand-all",
        "全部",
        state.usage.provider_filter.is_none(),
        t,
        |s| s.set_usage_provider_filter(None),
    ));
    for (label, key_str) in active_brands {
        let active = state.usage.provider_filter.as_deref() == Some(key_str);
        let key_owned = key_str.to_owned();
        brand_row = brand_row.child(build_inline_pill(
            format!("usage-brand-{key_str}"),
            label,
            active,
            t,
            move |s| s.set_usage_provider_filter(Some(key_owned.clone())),
        ));
    }

    // Cascading Instance dropdown
    let filtered_agents: Vec<&AgentInstanceOption> = agents
        .iter()
        .filter(|a| {
            state
                .usage
                .provider_filter
                .as_deref()
                .is_none_or(|pf| DesktopState::provider_kind_for_agent(a) == pf)
        })
        .collect();
    let inst_label = state
        .usage
        .instance_filter
        .as_deref()
        .and_then(|id| agents.iter().find(|a| a.id == id))
        .map_or_else(|| "全部实例".to_owned(), |a| a.display_name.clone());
    let inst_open = state.usage.open_dropdown == Some(UsageDropdownKind::Instance);
    let mut inst_dd = instant_interactive(
        row()
            .key("usage-filter-instance-dd")
            .role("button")
            .label("按实例筛选")
            .h(28.0)
            .px(10.0)
            .radius(14.0)
            .gap(5.0)
            .center_y()
            .fill(if inst_open { t.selected } else { t.content_bg })
            .border(0.5, t.control_border)
            .cursor(t.interactive_cursor())
            .on_press(|s: &mut DesktopState| {
                s.usage.open_dropdown =
                    if s.usage.open_dropdown == Some(UsageDropdownKind::Instance) {
                        None
                    } else {
                        Some(UsageDropdownKind::Instance)
                    };
            }),
    );
    if !inst_open {
        inst_dd = inst_dd.hover(t.hover).press(t.selected);
    }
    inst_dd = inst_dd
        .child(
            text(inst_label)
                .font(t.ty_caption)
                .color(if state.usage.instance_filter.is_some() {
                    t.text_primary
                } else {
                    t.text_secondary
                }),
        )
        .child(icon(&icons::CHEVRON_DOWN, 11.0).color(t.text_muted));

    if inst_open {
        let mut menu = col()
            .key("usage-instance-popover")
            .w(212.0)
            .max_h(280.0)
            .padding(6.0)
            .gap(2.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        menu = menu.child(build_dropdown_item(
            "usage-inst-opt-all".into(),
            "全部实例",
            state.usage.instance_filter.is_none(),
            None,
            t,
            |s| s.set_usage_instance_filter(None),
        ));
        for inst in &filtered_agents {
            let iid = inst.id.clone();
            let selected = state.usage.instance_filter.as_deref() == Some(inst.id.as_str());
            menu = menu.child(build_dropdown_item(
                format!("usage-inst-opt-{}", inst.id),
                &inst.display_name,
                selected,
                None,
                t,
                move |s| s.set_usage_instance_filter(Some(iid.clone())),
            ));
        }
        mount_dropdown_surface(
            "usage-filter-instance-dd",
            "usage-instance-scrim",
            Placement::BottomStart,
            menu,
            t,
            layer,
        );
    }

    // Cascading Model dropdown
    let available_models: Vec<String> = state
        .usage
        .summary
        .as_ref()
        .map(|s| s.available_models.clone())
        .unwrap_or_default();
    let model_label = state
        .usage
        .model_filter
        .clone()
        .unwrap_or_else(|| "全部模型".to_owned());
    let model_open = state.usage.open_dropdown == Some(UsageDropdownKind::Model);
    let mut model_dd = instant_interactive(
        row()
            .key("usage-filter-model-dd")
            .role("button")
            .label("按模型筛选")
            .h(28.0)
            .max_w(204.0)
            .px(10.0)
            .radius(14.0)
            .gap(5.0)
            .center_y()
            .fill(if model_open { t.selected } else { t.content_bg })
            .border(0.5, t.control_border)
            .cursor(t.interactive_cursor())
            .on_press(|s: &mut DesktopState| {
                s.usage.open_dropdown = if s.usage.open_dropdown == Some(UsageDropdownKind::Model) {
                    None
                } else {
                    Some(UsageDropdownKind::Model)
                };
            }),
    );
    if !model_open {
        model_dd = model_dd.hover(t.hover).press(t.selected);
    }
    model_dd = model_dd
        .child(
            text(model_label)
                .font(t.ty_caption)
                .color(if state.usage.model_filter.is_some() {
                    t.text_primary
                } else {
                    t.text_secondary
                })
                .truncate()
                .shrink()
                .min_w(0.0),
        )
        .child(icon(&icons::CHEVRON_DOWN, 11.0).color(t.text_muted));

    if model_open {
        let mut menu_list = col()
            .key("usage-model-popover")
            .w(248.0)
            .max_h(320.0)
            .padding(6.0)
            .gap(2.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        menu_list = menu_list.child(build_dropdown_item(
            "usage-model-opt-all".into(),
            "全部模型",
            state.usage.model_filter.is_none(),
            None,
            t,
            |s| s.set_usage_model_filter(None),
        ));
        for m in &available_models {
            let m_clone = m.clone();
            let selected = state.usage.model_filter.as_deref() == Some(m.as_str());
            menu_list = menu_list.child(build_dropdown_item(
                format!("usage-model-opt-{m}"),
                m,
                selected,
                None,
                t,
                move |s| s.set_usage_model_filter(Some(m_clone.clone())),
            ));
        }
        mount_dropdown_surface(
            "usage-filter-model-dd",
            "usage-model-scrim",
            Placement::BottomStart,
            menu_list,
            t,
            layer,
        );
    }

    // Search input (`TextInput::plain`) + optional inline clear button
    let has_search_text = !state.usage.search_edit.text.trim().is_empty();
    let search_input = TextInput::new(&state.usage.search_edit)
        .plain()
        .label("搜索模型或会话 ID")
        .placeholder("搜索模型 / 会话 ID")
        .leading_icon(&icons::SEARCH)
        .text_style(t.ty_caption)
        .height(24.0)
        .width(None)
        .on_edit(|s: &mut DesktopState| &mut s.usage.search_edit)
        .on_submit(|s: &mut DesktopState, _| s.submit_usage_search())
        .build(&t.kit);

    let mut search_wrap = row()
        .key("usage-search-input")
        .w(208.0)
        .h(28.0)
        .px(9.0)
        .radius(14.0)
        .gap(4.0)
        .center_y()
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .child(el().grow(1.0).shrink().min_w(0.0).child(search_input));
    if has_search_text {
        search_wrap = search_wrap.child(
            instant_interactive(
                el().key("usage-search-clear")
                    .size(18.0, 18.0)
                    .radius(9.0)
                    .center()
                    .hover(t.hover)
                    .press(t.selected)
                    .cursor(t.interactive_cursor())
                    .on_press(|s: &mut DesktopState| s.set_usage_search_query_immediate("")),
            )
            .child(icon(&icons::CLOSE, 10.5).color(t.text_muted)),
        );
    }

    let mut bar = row()
        .key("usage-filter-bar")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(brand_row)
        .child(el().w(0.5).h(16.0).fill(t.hairline))
        .child(inst_dd)
        .child(model_dd)
        .child(el().grow(1.0).shrink().min_w(4.0))
        .child(search_wrap);

    if state.has_active_usage_filters() {
        bar = bar.child(
            instant_interactive(
                el().key("usage-reset-filters-btn")
                    .h(28.0)
                    .px(8.0)
                    .radius(6.0)
                    .center()
                    .hover(t.hover)
                    .press(t.selected)
                    .cursor(t.interactive_cursor())
                    .on_press(|s: &mut DesktopState| s.reset_usage_filters()),
            )
            .child(text("重置").font(t.ty_caption).color(t.text_secondary)),
        );
    }

    bar
}

// ============================================================================
// 3. Five-Column Flat Hairline Hero KPI Strip
// ============================================================================

fn build_hero_kpi_strip(state: &DesktopState, t: &PigcodeTheme) -> El {
    let summary = state.usage.summary.as_ref();
    let range_sub = active_range_button_label(state);

    let (
        total_tok_val,
        total_tok_sub,
        cost_val,
        cost_sub,
        cache_val,
        cache_sub,
        speed_val,
        speed_sub,
        turns_val,
        turns_sub,
    ) = if let Some(s) = summary {
        let k = &s.kpis;
        let tok_val = format_compact_tokens(k.total_tokens);
        let tok_sub = format!(
            "净输入 {} · 输出 {}",
            format_compact_tokens(k.input_tokens),
            format_compact_tokens(k.output_tokens),
        );
        let c_val = k
            .estimated_cost_usd
            .map_or_else(|| "—".to_owned(), format_cost_usd);
        let c_sub = match (k.estimated_cost_usd, k.total_turns) {
            (Some(c), n) if n > 0 => format!("均单次 {}", format_usd_4(c / n as f64)),
            _ => "按公开费率估算".to_owned(),
        };
        let cache_v = if k.input_tokens + k.cache_creation_tokens + k.cached_input_tokens > 0 {
            format!("{:.1}%", k.cache_hit_rate * 100.0)
        } else {
            "—".to_owned()
        };
        let cache_s = if k.cache_creation_tokens > 0 {
            format!(
                "读 {} · 写 {}",
                format_compact_tokens(k.cached_input_tokens),
                format_compact_tokens(k.cache_creation_tokens),
            )
        } else {
            format!("缓存读 {}", format_compact_tokens(k.cached_input_tokens))
        };
        let sp_val = k.avg_output_tps.map_or_else(|| "—".to_owned(), format_tps);
        let sp_sub = match (k.avg_latency_ms, k.avg_first_token_ms) {
            (Some(l), Some(ft)) => format!(
                "均耗时 {} · 首字 {}",
                format_latency_short(l.round() as u64),
                format_latency_short(ft.round() as u64),
            ),
            (Some(l), None) => format!("均耗时 {}", format_latency_short(l.round() as u64)),
            _ => "暂无耗时样本".to_owned(),
        };
        let t_val = format_int_commas(k.total_turns);
        (
            tok_val, tok_sub, c_val, c_sub, cache_v, cache_s, sp_val, sp_sub, t_val, range_sub,
        )
    } else {
        (
            "—".into(),
            "加载中…".into(),
            "—".into(),
            "—".into(),
            "—".into(),
            "—".into(),
            "—".into(),
            "—".into(),
            "—".into(),
            range_sub,
        )
    };

    col()
        .key("usage-hero-kpi-strip")
        .w_full()
        .min_w(0.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .py(14.0)
                .gap(16.0)
                .center_y()
                .child(build_kpi_cell("总 Token", &total_tok_val, &total_tok_sub, t))
                .child(el().w(0.5).h(44.0).fill(t.hairline))
                .child(build_kpi_cell("估算费用", &cost_val, &cost_sub, t))
                .child(el().w(0.5).h(44.0).fill(t.hairline))
                .child(build_kpi_cell("缓存效率", &cache_val, &cache_sub, t))
                .child(el().w(0.5).h(44.0).fill(t.hairline))
                .child(build_kpi_cell("平均速率", &speed_val, &speed_sub, t))
                .child(el().w(0.5).h(44.0).fill(t.hairline))
                .child(build_kpi_cell("请求数", &turns_val, &turns_sub, t)),
        )
        .child(hairline(t.hairline))
}

fn build_kpi_cell(label: &str, value: &str, sub: &str, t: &PigcodeTheme) -> El {
    col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(4.0)
        .child(text(label).font(t.ty_small).color(t.text_muted).truncate())
        .child(
            text(value)
                .font(t.ty_page_title)
                .color(t.text_primary)
                .truncate(),
        )
        .child(text(sub).font(t.ty_small).color(t.text_muted).truncate())
}

// ============================================================================
// 4. Dominant Stacked Trend Chart (`Token | 费用 | 请求数`)
// ============================================================================

fn build_trend_chart_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let mut metric_toggle = row().gap(2.0).center_y();
    for (slug, lbl, metric) in [
        ("tokens", "Token", UsageChartMetric::Tokens),
        ("cost", "费用", UsageChartMetric::Cost),
        ("turns", "请求数", UsageChartMetric::Turns),
    ] {
        let active = state.usage.chart_metric == metric;
        metric_toggle = metric_toggle.child(build_inline_pill(
            format!("usage-metric-{slug}"),
            lbl,
            active,
            t,
            move |s| {
                s.usage.chart_metric = metric;
            },
        ));
    }

    let chart_body = match state.usage.summary.as_ref() {
        Some(s) if !s.buckets.is_empty() => build_stacked_bar_chart(state, s, t),
        _ => el()
            .w_full()
            .h(140.0)
            .center()
            .child(
                text(if state.usage.loading {
                    "正在聚合本地消耗趋势…"
                } else {
                    "当前筛选范围内暂无消耗数据"
                })
                .font(t.ty_caption)
                .color(t.text_muted),
            ),
    };

    col()
        .key("usage-trend-chart-block")
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .child(settings_group_header("消耗趋势", Some(metric_toggle), t))
        .child(chart_body)
}

fn build_stacked_bar_chart(
    state: &DesktopState,
    summary: &UsageSummaryResult,
    t: &PigcodeTheme,
) -> El {
    let metric = state.usage.chart_metric;
    let buckets = &summary.buckets;
    let hovered = state.usage.hovered_bucket.filter(|&i| i < buckets.len());

    let mut color_by_inst: HashMap<&str, Color> = HashMap::new();
    let mut name_by_inst: HashMap<&str, &str> = HashMap::new();
    for inst in &summary.by_instance {
        color_by_inst.insert(
            inst.instance_id.as_str(),
            instance_chart_color(&inst.provider_kind, inst.accent_color.as_deref(), t.dark),
        );
        name_by_inst.insert(inst.instance_id.as_str(), inst.display_name.as_str());
    }

    let bucket_val = |b: &pigcode_protocol::UsageTimeBucket| -> f64 {
        match metric {
            UsageChartMetric::Tokens => b.total_tokens as f64,
            UsageChartMetric::Cost => b.cost_usd,
            UsageChartMetric::Turns => b.turns as f64,
        }
    };
    let max_val = buckets.iter().map(bucket_val).fold(0.0_f64, f64::max);

    // Top readout or compact legend bar
    let readout_row = if let Some(idx) = hovered {
        let b = &buckets[idx];
        let mut r = row()
            .w_full()
            .h(22.0)
            .gap(12.0)
            .center_y()
            .child(text(b.label.clone()).font(t.ty_small).color(t.text_primary))
            .child(
                text(format!(
                    "{} · {} · {} 次",
                    format_compact_tokens(b.total_tokens),
                    format_cost_usd(b.cost_usd),
                    b.turns
                ))
                .font(t.ty_small)
                .color(t.text_secondary),
            );
        if metric != UsageChartMetric::Turns {
            let mut slices = b.by_instance.clone();
            slices.sort_by_key(|c| std::cmp::Reverse(c.total_tokens));
            for sl in slices.into_iter().take(3) {
                let c = color_by_inst
                    .get(sl.instance_id.as_str())
                    .copied()
                    .unwrap_or_else(|| instance_chart_color(&sl.provider_kind, None, t.dark));
                let nm = name_by_inst
                    .get(sl.instance_id.as_str())
                    .copied()
                    .unwrap_or(sl.instance_id.as_str());
                let sv = match metric {
                    UsageChartMetric::Tokens => format_compact_tokens(sl.total_tokens),
                    UsageChartMetric::Cost => format_cost_usd(sl.cost_usd),
                    UsageChartMetric::Turns => String::new(),
                };
                r = r.child(
                    row()
                        .gap(4.0)
                        .center_y()
                        .child(el().size(6.0, 6.0).radius(3.0).fill(c))
                        .child(text(format!("{nm} {sv}")).font(t.ty_small).color(t.text_muted)),
                );
            }
        }
        r
    } else {
        let mut legend = row().gap(12.0).center_y().grow(1.0).shrink().min_w(0.0);
        if metric == UsageChartMetric::Turns {
            legend = legend.child(
                row()
                    .gap(5.0)
                    .center_y()
                    .child(el().size(6.0, 6.0).radius(3.0).fill(t.primary_bg))
                    .child(text("按时段请求次数").font(t.ty_small).color(t.text_muted)),
            );
        } else {
            for inst in summary.by_instance.iter().take(5) {
                let c = color_by_inst
                    .get(inst.instance_id.as_str())
                    .copied()
                    .unwrap_or(t.primary_bg);
                legend = legend.child(
                    row()
                        .gap(5.0)
                        .center_y()
                        .child(el().size(6.0, 6.0).radius(3.0).fill(c))
                        .child(
                            text(inst.display_name.clone())
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .truncate(),
                        ),
                );
            }
        }
        let peak_label = if max_val > 0.0 {
            match metric {
                UsageChartMetric::Tokens => format!("峰值 {}", format_compact_tokens(max_val as u64)),
                UsageChartMetric::Cost => format!("峰值 {}", format_cost_usd(max_val)),
                UsageChartMetric::Turns => format!("峰值 {} 次", max_val as u64),
            }
        } else {
            "暂无消耗".to_owned()
        };
        row()
            .w_full()
            .h(22.0)
            .gap(10.0)
            .center_y()
            .child(legend)
            .child(text(peak_label).font(t.ty_small).color(t.text_muted))
    };

    // Prepare owned stacked column data for vector canvas
    let columns: Vec<Vec<(f64, Color)>> = buckets
        .iter()
        .map(|b| {
            if metric == UsageChartMetric::Turns {
                return if b.turns > 0 {
                    vec![(b.turns as f64, t.primary_bg)]
                } else {
                    Vec::new()
                };
            }
            let mut segs: Vec<(f64, Color)> = b
                .by_instance
                .iter()
                .filter_map(|sl| {
                    let v = match metric {
                        UsageChartMetric::Tokens => sl.total_tokens as f64,
                        UsageChartMetric::Cost => sl.cost_usd,
                        UsageChartMetric::Turns => 0.0,
                    };
                    (v > 0.0).then(|| {
                        let c = color_by_inst
                            .get(sl.instance_id.as_str())
                            .copied()
                            .unwrap_or_else(|| {
                                instance_chart_color(&sl.provider_kind, None, t.dark)
                            });
                        (v, c)
                    })
                })
                .collect();
            segs.sort_by(|a, c| c.0.total_cmp(&a.0));
            segs
        })
        .collect();

    let grid_color = t.hairline;
    let hover_bg = t.hover;
    let empty_bar_color = t.hairline.alpha(0.5);
    let chart_h = 148.0_f32;
    let n_cols = columns.len().max(1);

    let bars_canvas = canvas_with(move |size, _scale| {
        let w = size[0].max(1.0);
        let h = size[1].max(1.0);
        let top_pad = 6.0_f32;
        let bottom_pad = 2.0_f32;
        let plot_h = (h - top_pad - bottom_pad).max(1.0);
        let mut shape = Shape::new();

        // Subtle 0% / 50% / 100% hairline reference lines
        for frac in [0.0_f32, 0.5, 1.0] {
            let y = top_pad + plot_h * (1.0 - frac);
            shape = shape.rect([0.0, y, w, 0.5], grid_color);
        }

        let col_w = w / n_cols as f32;
        let bar_w = (col_w * 0.54).clamp(4.0, 34.0);
        let radius = (bar_w * 0.16).clamp(1.5, 3.5);

        for (i, segs) in columns.iter().enumerate() {
            let cx = col_w * i as f32;
            if hovered == Some(i) {
                shape = shape.rounded_rect(
                    [cx + 1.0, 0.0, (col_w - 2.0).max(2.0), h],
                    4.0,
                    hover_bg,
                );
            }
            let bx = cx + (col_w - bar_w) * 0.5;
            if max_val <= 0.0 || segs.is_empty() {
                shape = shape.rect([bx, top_pad + plot_h - 1.5, bar_w, 1.5], empty_bar_color);
                continue;
            }
            let mut y_cursor = top_pad + plot_h;
            let seg_count = segs.len();
            for (si, (val, color)) in segs.iter().enumerate() {
                let seg_h = ((*val / max_val) as f32 * plot_h).max(1.5);
                let y0 = (y_cursor - seg_h).max(top_pad);
                let actual_h = (y_cursor - y0).max(1.0);
                let draw_color = if hovered.is_some() && hovered != Some(i) {
                    color.alpha(0.55)
                } else {
                    *color
                };
                if si + 1 == seg_count {
                    shape = shape.rounded_rect([bx, y0, bar_w, actual_h], radius, draw_color);
                } else {
                    shape = shape.rect([bx, y0, bar_w, actual_h], draw_color);
                }
                y_cursor = y0;
            }
        }
        shape
    })
    .w_full()
    .h(chart_h)
    .a11y_hidden();

    // Transparent hover-tracking hit columns layered over the vector chart
    let mut hit_row = row()
        .key("usage-chart-hit-overlay")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    for idx in 0..buckets.len() {
        hit_row = hit_row.child(
            el().key(format!("usage-chart-col-{idx}"))
                .grow(1.0)
                .h_full()
                .hit()
                .cursor(t.interactive_cursor())
                .on_hover_change(move |s: &mut DesktopState, inside, _tx| {
                    if inside {
                        s.usage.hovered_bucket = Some(idx);
                    } else if s.usage.hovered_bucket == Some(idx) {
                        s.usage.hovered_bucket = None;
                    }
                }),
        );
    }

    let plot_stack = el()
        .key("usage-chart-stage")
        .w_full()
        .h(chart_h)
        .child(bars_canvas)
        .child(hit_row);

    // X-axis tick labels (smart decimation so labels never overlap)
    let tick_step = if buckets.len() <= 8 {
        1
    } else if buckets.len() <= 16 {
        2
    } else if buckets.len() <= 26 {
        4
    } else {
        5
    };
    let mut axis_row = row().w_full().h(18.0);
    for (i, b) in buckets.iter().enumerate() {
        let show = i % tick_step == 0 || i + 1 == buckets.len() || hovered == Some(i);
        let lbl = if show { b.label.clone() } else { String::new() };
        let fg = if hovered == Some(i) {
            t.text_primary
        } else {
            t.text_muted
        };
        axis_row = axis_row.child(
            el().grow(1.0)
                .center()
                .child(text(lbl).font(t.ty_small).color(fg).truncate()),
        );
    }

    col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(readout_row)
        .child(plot_stack)
        .child(axis_row)
}

// ============================================================================
// 5. Detail Section (`请求明细 | 按模型 | 按实例` + Sort + Pagination)
// ============================================================================

fn build_detail_section(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
    compact_cols: bool,
) -> El {
    let mut tab_row = row().gap(2.0).center_y();
    for (el_key, lbl, tab) in [
        ("usage-tab-logs", "请求明细", UsageDetailTab::RecentLogs),
        ("usage-tab-models", "按模型", UsageDetailTab::ByModel),
        ("usage-tab-instances", "按实例", UsageDetailTab::ByInstance),
    ] {
        let active = state.usage.detail_tab == tab;
        tab_row = tab_row.child(build_inline_pill(el_key, lbl, active, t, move |s| {
            s.usage.detail_tab = tab;
            s.usage.open_dropdown = None;
        }));
    }

    let count_caption = state.usage.summary.as_ref().map_or_else(String::new, |s| {
        match state.usage.detail_tab {
            UsageDetailTab::RecentLogs => format!("共 {} 条", format_int_commas(s.total_log_count)),
            UsageDetailTab::ByModel => format!("{} 个模型", s.by_model.len()),
            UsageDetailTab::ByInstance => format!("{} 个实例", s.by_instance.len()),
        }
    });

    let sort_control = match state.usage.detail_tab {
        UsageDetailTab::RecentLogs => build_log_sort_dropdown(state, t, layer),
        UsageDetailTab::ByModel | UsageDetailTab::ByInstance => {
            build_agg_sort_dropdown(state, t, layer)
        }
    };

    let header = col()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(12.0)
                .center_y()
                .child(tab_row)
                .child(el().grow(1.0))
                .child(text(count_caption).font(t.ty_small).color(t.text_muted))
                .child(sort_control),
        )
        .child(hairline(t.hairline));

    let table = match state.usage.detail_tab {
        UsageDetailTab::RecentLogs => build_recent_logs_table(state, t, compact_cols),
        UsageDetailTab::ByModel => build_by_model_table(state, t),
        UsageDetailTab::ByInstance => build_by_instance_table(state, t),
    };

    col()
        .key("usage-detail-section")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(header)
        .child(table)
}

fn build_log_sort_dropdown(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let open = state.usage.open_dropdown == Some(UsageDropdownKind::LogSort);
    let label = log_sort_label(state.usage.sort_by);
    let mut trigger = instant_interactive(
        row()
            .key("usage-log-sort-dd")
            .role("button")
            .label("请求排序方式")
            .h(26.0)
            .px(9.0)
            .radius(13.0)
            .gap(4.0)
            .center_y()
            .fill(if open { t.selected } else { t.content_bg })
            .border(0.5, t.control_border)
            .cursor(t.interactive_cursor())
            .on_press(|s: &mut DesktopState| {
                s.usage.open_dropdown = if s.usage.open_dropdown == Some(UsageDropdownKind::LogSort)
                {
                    None
                } else {
                    Some(UsageDropdownKind::LogSort)
                };
            }),
    );
    if !open {
        trigger = trigger.hover(t.hover).press(t.selected);
    }
    trigger = trigger
        .child(text(label).font(t.ty_small).color(t.text_primary))
        .child(icon(&icons::CHEVRON_DOWN, 10.5).color(t.text_muted));

    if open {
        let mut menu = col()
            .key("usage-log-sort-popover")
            .w(144.0)
            .padding(6.0)
            .gap(2.0);
        for (idx, opt) in [
            UsageLogSortBy::TimeDesc,
            UsageLogSortBy::CostDesc,
            UsageLogSortBy::TokensDesc,
            UsageLogSortBy::LatencyDesc,
            UsageLogSortBy::SpeedDesc,
        ]
        .into_iter()
        .enumerate()
        {
            let selected = state.usage.sort_by == opt;
            menu = menu.child(build_dropdown_item(
                format!("usage-log-sort-opt-{idx}"),
                log_sort_label(opt),
                selected,
                None,
                t,
                move |s| s.set_usage_log_sort(opt),
            ));
        }
        mount_dropdown_surface(
            "usage-log-sort-dd",
            "usage-log-sort-scrim",
            Placement::BottomEnd,
            menu,
            t,
            layer,
        );
    }

    trigger
}

fn build_agg_sort_dropdown(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let open = state.usage.open_dropdown == Some(UsageDropdownKind::AggSort);
    let label = state.usage.agg_sort_by.label();
    let mut trigger = instant_interactive(
        row()
            .key("usage-agg-sort-dd")
            .role("button")
            .label("汇总排序方式")
            .h(26.0)
            .px(9.0)
            .radius(13.0)
            .gap(4.0)
            .center_y()
            .fill(if open { t.selected } else { t.content_bg })
            .border(0.5, t.control_border)
            .cursor(t.interactive_cursor())
            .on_press(|s: &mut DesktopState| {
                s.usage.open_dropdown = if s.usage.open_dropdown == Some(UsageDropdownKind::AggSort)
                {
                    None
                } else {
                    Some(UsageDropdownKind::AggSort)
                };
            }),
    );
    if !open {
        trigger = trigger.hover(t.hover).press(t.selected);
    }
    trigger = trigger
        .child(text(label).font(t.ty_small).color(t.text_primary))
        .child(icon(&icons::CHEVRON_DOWN, 10.5).color(t.text_muted));

    if open {
        let mut menu = col()
            .key("usage-agg-sort-popover")
            .w(140.0)
            .padding(6.0)
            .gap(2.0);
        for (idx, opt) in [
            UsageAggSortBy::Tokens,
            UsageAggSortBy::Cost,
            UsageAggSortBy::Turns,
            UsageAggSortBy::Speed,
        ]
        .into_iter()
        .enumerate()
        {
            let selected = state.usage.agg_sort_by == opt;
            menu = menu.child(build_dropdown_item(
                format!("usage-agg-sort-opt-{idx}"),
                opt.label(),
                selected,
                None,
                t,
                move |s| s.set_usage_agg_sort(opt),
            ));
        }
        mount_dropdown_surface(
            "usage-agg-sort-dd",
            "usage-agg-sort-scrim",
            Placement::BottomEnd,
            menu,
            t,
            layer,
        );
    }

    trigger
}

fn build_recent_logs_table(state: &DesktopState, t: &PigcodeTheme, compact: bool) -> El {
    let Some(summary) = state.usage.summary.as_ref() else {
        return build_table_empty("正在加载请求明细…", t);
    };
    if summary.recent_logs.is_empty() {
        return build_table_empty("当前筛选条件下暂无匹配请求", t);
    }

    let w_time = if compact { 88.0 } else { 104.0 };
    let w_inst = if compact { 86.0 } else { 112.0 };
    let w_in = if compact { 100.0 } else { 126.0 };
    let w_out = if compact { 66.0 } else { 80.0 };
    let w_perf = if compact { 104.0 } else { 128.0 };
    let w_cost = if compact { 68.0 } else { 78.0 };

    let header = row()
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(7.0)
        .gap(10.0)
        .center_y()
        .child(el().w(w_time).child(text("时间").font(t.ty_small).color(t.text_muted)))
        .child(el().w(w_inst).child(text("实例").font(t.ty_small).color(t.text_muted)))
        .child(
            el().grow(1.0)
                .shrink()
                .min_w(80.0)
                .child(text("模型").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            el().w(w_in)
                .justify_end()
                .child(text("输入 / 缓存").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            el().w(w_out)
                .justify_end()
                .child(text("输出").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            el().w(w_perf)
                .justify_end()
                .child(text("速率 / 耗时").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            el().w(w_cost)
                .justify_end()
                .child(text("费用").font(t.ty_small).color(t.text_muted)),
        );

    let mut list = col().w_full().min_w(0.0).child(header).child(hairline(t.hairline));

    for (idx, entry) in summary.recent_logs.iter().enumerate() {
        let selected = state.usage.selected_log_id.as_deref() == Some(entry.id.as_str());
        let dot_color = instance_chart_color(&entry.provider_kind, None, t.dark);
        let log_id = entry.id.clone();

        let cache_sub = if entry.cache_creation_tokens > 0 && entry.cached_input_tokens > 0 {
            format!(
                "R {} · W {}",
                format_compact_tokens(entry.cached_input_tokens),
                format_compact_tokens(entry.cache_creation_tokens),
            )
        } else if entry.cached_input_tokens > 0 {
            format!("R {}", format_compact_tokens(entry.cached_input_tokens))
        } else if entry.cache_creation_tokens > 0 {
            format!("W {}", format_compact_tokens(entry.cache_creation_tokens))
        } else {
            String::new()
        };

        let out_sub = if entry.reasoning_tokens > 0 {
            format!("思 {}", format_compact_tokens(entry.reasoning_tokens))
        } else {
            String::new()
        };

        let (perf_primary, perf_sub) = match (entry.output_tps, entry.latency_ms, entry.first_token_ms) {
            (Some(tps), Some(lat), Some(ft)) => (
                format_tps(tps),
                format!(
                    "{} · 首 {}",
                    format_latency_short(lat),
                    format_latency_short(ft)
                ),
            ),
            (Some(tps), Some(lat), None) => (format_tps(tps), format_latency_short(lat)),
            (Some(tps), None, _) => (format_tps(tps), String::new()),
            (None, Some(lat), Some(ft)) => (
                format_latency_short(lat),
                format!("首字 {}", format_latency_short(ft)),
            ),
            (None, Some(lat), None) => (format_latency_short(lat), String::new()),
            (None, None, _) => ("—".to_owned(), String::new()),
        };

        let cost_text = entry
            .cost_usd
            .map_or_else(|| "未定价".to_owned(), format_usd_4);
        let cost_color = if entry.cost_usd.is_some() {
            t.text_primary
        } else {
            t.text_muted
        };

        let mut r = instant_interactive(
            row()
                .key(format!("usage-log-row-{idx}"))
                .w_full()
                .min_w(0.0)
                .min_h(44.0)
                .px(8.0)
                .py(7.0)
                .gap(10.0)
                .radius(6.0)
                .center_y()
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .cursor(t.interactive_cursor())
                .on_press(move |s: &mut DesktopState| {
                    if s.usage.selected_log_id.as_deref() == Some(log_id.as_str()) {
                        s.select_usage_log(None);
                    } else {
                        s.select_usage_log(Some(log_id.clone()));
                    }
                }),
        );
        if !selected {
            r = r.hover(t.hover).press(t.selected);
        }

        let in_col = {
            let mut c = col().w(w_in).items_end().gap(1.0).child(
                text(format_compact_tokens(entry.input_tokens))
                    .font(t.ty_caption)
                    .color(t.text_primary),
            );
            if !cache_sub.is_empty() {
                c = c.child(text(cache_sub).font(t.ty_small).color(t.text_muted).truncate());
            }
            c
        };

        let out_col = {
            let mut c = col().w(w_out).items_end().gap(1.0).child(
                text(format_compact_tokens(entry.output_tokens))
                    .font(t.ty_caption)
                    .color(t.text_primary),
            );
            if !out_sub.is_empty() {
                c = c.child(text(out_sub).font(t.ty_small).color(t.text_muted).truncate());
            }
            c
        };

        let perf_col = {
            let mut c = col().w(w_perf).items_end().gap(1.0).child(
                text(perf_primary)
                    .font(t.ty_caption)
                    .color(if entry.output_tps.is_some() || entry.latency_ms.is_some() {
                        t.text_primary
                    } else {
                        t.text_muted
                    }),
            );
            if !perf_sub.is_empty() {
                c = c.child(text(perf_sub).font(t.ty_small).color(t.text_muted).truncate());
            }
            c
        };

        r = r
            .child(
                el().w(w_time).child(
                    text(format_timestamp_short(entry.created_at_ms))
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .truncate(),
                ),
            )
            .child(
                row()
                    .w(w_inst)
                    .gap(6.0)
                    .center_y()
                    .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color))
                    .child(
                        text(entry.display_name.clone())
                            .font(t.ty_caption)
                            .color(t.text_primary)
                            .truncate()
                            .shrink()
                            .min_w(0.0),
                    ),
            )
            .child(
                el().grow(1.0).shrink().min_w(80.0).child(
                    text(entry.model_id.clone())
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate(),
                ),
            )
            .child(in_col)
            .child(out_col)
            .child(perf_col)
            .child(
                el().w(w_cost)
                    .justify_end()
                    .child(text(cost_text).font(t.ty_caption).color(cost_color)),
            );

        list = list.child(r);
        if idx + 1 < summary.recent_logs.len() {
            list = list.child(hairline(t.hairline));
        }
    }

    // Bottom hairline pagination bar
    list = list
        .child(hairline(t.hairline))
        .child(build_pagination_bar(state, summary, t));

    list
}

fn build_pagination_bar(
    state: &DesktopState,
    summary: &UsageSummaryResult,
    t: &PigcodeTheme,
) -> El {
    let total = summary.total_log_count;
    let ps = u64::from(summary.page_size.max(1));
    let total_pages = state.usage_total_pages();
    let cur = summary.page.min(total_pages.saturating_sub(1));
    let start_n = if total == 0 {
        0
    } else {
        u64::from(cur) * ps + 1
    };
    let end_n = (u64::from(cur) * ps + summary.recent_logs.len() as u64).min(total);

    let range_caption = format!(
        "第 {}–{} 条，共 {} 条",
        format_int_commas(start_n),
        format_int_commas(end_n),
        format_int_commas(total)
    );

    let can_prev = cur > 0;
    let can_next = cur + 1 < total_pages;

    let mut pager = row()
        .key("usage-pagination-bar")
        .w_full()
        .py(10.0)
        .px(4.0)
        .gap(8.0)
        .center_y()
        .child(text(range_caption).font(t.ty_small).color(t.text_muted))
        .child(el().grow(1.0));

    if total_pages > 1 {
        pager = pager
            .child(build_pager_btn("usage-page-first", "首页", can_prev, t, |s| {
                s.set_usage_page(0);
            }))
            .child(build_pager_btn(
                "usage-page-prev",
                "上一页",
                can_prev,
                t,
                move |s| {
                    s.set_usage_page(cur.saturating_sub(1));
                },
            ))
            .child(
                el().px(6.0).child(
                    text(format!("{} / {}", cur + 1, total_pages))
                        .font(t.ty_small)
                        .color(t.text_secondary),
                ),
            )
            .child(build_pager_btn(
                "usage-page-next",
                "下一页",
                can_next,
                t,
                move |s| {
                    s.set_usage_page(cur.saturating_add(1));
                },
            ))
            .child(build_pager_btn(
                "usage-page-last",
                "末页",
                can_next,
                t,
                move |s| {
                    s.set_usage_page(total_pages.saturating_sub(1));
                },
            ));
    } else {
        pager = pager.child(text("第 1 / 1 页").font(t.ty_small).color(t.text_muted));
    }

    pager
}

fn build_pager_btn(
    key: &'static str,
    label: &'static str,
    enabled: bool,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let mut btn = instant_interactive(el().key(key).h(26.0).px(9.0).radius(6.0).center());
    if enabled {
        btn = btn
            .hover(t.hover)
            .press(t.selected)
            .cursor(t.interactive_cursor())
            .on_press(on_press);
    }
    btn.child(text(label).font(t.ty_small).color(if enabled {
        t.text_primary
    } else {
        t.text_muted.alpha(0.45)
    }))
}

fn build_by_model_table(state: &DesktopState, t: &PigcodeTheme) -> El {
    let Some(summary) = state.usage.summary.as_ref() else {
        return build_table_empty("正在聚合模型数据…", t);
    };
    if summary.by_model.is_empty() {
        return build_table_empty("当前筛选范围内暂无模型消耗", t);
    }

    let mut rows: Vec<&UsageModelBreakdown> = summary.by_model.iter().collect();
    match state.usage.agg_sort_by {
        UsageAggSortBy::Tokens => rows.sort_by_key(|b| std::cmp::Reverse(b.total_tokens)),
        UsageAggSortBy::Cost => rows.sort_by(|a, b| {
            b.cost_usd
                .unwrap_or(-1.0)
                .total_cmp(&a.cost_usd.unwrap_or(-1.0))
        }),
        UsageAggSortBy::Turns => rows.sort_by_key(|b| std::cmp::Reverse(b.turns)),
        UsageAggSortBy::Speed => rows.sort_by(|a, b| {
            b.avg_output_tps
                .unwrap_or(-1.0)
                .total_cmp(&a.avg_output_tps.unwrap_or(-1.0))
        }),
    }

    let total_tokens = summary.kpis.total_tokens.max(1) as f64;
    let header = row()
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(7.0)
        .gap(10.0)
        .center_y()
        .child(
            el().grow(1.4)
                .shrink()
                .min_w(120.0)
                .child(text("模型").font(t.ty_small).color(t.text_muted)),
        )
        .child(el().w(104.0).child(text("占比").font(t.ty_small).color(t.text_muted)))
        .child(
            el().w(78.0)
                .justify_end()
                .child(text("净输入").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            el().w(116.0)
                .justify_end()
                .child(text("缓存读 / 写").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            el().w(72.0)
                .justify_end()
                .child(text("输出").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            el().w(86.0)
                .justify_end()
                .child(text("平均速率").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            el().w(62.0)
                .justify_end()
                .child(text("请求").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            el().w(78.0)
                .justify_end()
                .child(text("估算费用").font(t.ty_small).color(t.text_muted)),
        );

    let mut list = col().w_full().min_w(0.0).child(header).child(hairline(t.hairline));
    for (idx, m) in rows.iter().enumerate() {
        let share = (m.total_tokens as f64 / total_tokens * 100.0).clamp(0.0, 100.0);
        let selected = state.usage.model_filter.as_deref() == Some(m.model_id.as_str());
        let mid = m.model_id.clone();

        let cache_str = if m.cache_creation_tokens > 0 {
            format!(
                "{} / {}",
                format_compact_tokens(m.cached_input_tokens),
                format_compact_tokens(m.cache_creation_tokens)
            )
        } else {
            format_compact_tokens(m.cached_input_tokens)
        };
        let tps_str = m.avg_output_tps.map_or_else(|| "—".to_owned(), format_tps);
        let cost_str = m
            .cost_usd
            .map_or_else(|| "未定价".to_owned(), format_cost_usd);

        let mut r = instant_interactive(
            row()
                .key(format!("usage-model-row-{idx}"))
                .w_full()
                .min_w(0.0)
                .min_h(42.0)
                .px(8.0)
                .py(7.0)
                .gap(10.0)
                .radius(6.0)
                .center_y()
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .cursor(t.interactive_cursor())
                .on_press(move |s: &mut DesktopState| {
                    let next = if s.usage.model_filter.as_deref() == Some(mid.as_str()) {
                        None
                    } else {
                        Some(mid.clone())
                    };
                    s.set_usage_model_filter(next);
                }),
        );
        if !selected {
            r = r.hover(t.hover).press(t.selected);
        }

        r = r
            .child(
                el().grow(1.4).shrink().min_w(120.0).child(
                    text(m.model_id.clone())
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate(),
                ),
            )
            .child(build_share_cell(share, t.primary_bg, 104.0, t))
            .child(
                el().w(78.0).justify_end().child(
                    text(format_compact_tokens(m.input_tokens))
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
            )
            .child(
                el().w(116.0)
                    .justify_end()
                    .child(text(cache_str).font(t.ty_caption).color(t.text_secondary)),
            )
            .child(
                el().w(72.0).justify_end().child(
                    text(format_compact_tokens(m.output_tokens))
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
            )
            .child(
                el().w(86.0).justify_end().child(
                    text(tps_str).font(t.ty_caption).color(if m.avg_output_tps.is_some() {
                        t.text_primary
                    } else {
                        t.text_muted
                    }),
                ),
            )
            .child(
                el().w(62.0).justify_end().child(
                    text(format_int_commas(m.turns))
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
            )
            .child(
                el().w(78.0).justify_end().child(
                    text(cost_str).font(t.ty_caption).color(if m.cost_usd.is_some() {
                        t.text_primary
                    } else {
                        t.text_muted
                    }),
                ),
            );

        list = list.child(r);
        if idx + 1 < rows.len() {
            list = list.child(hairline(t.hairline));
        }
    }

    list
}

fn build_by_instance_table(state: &DesktopState, t: &PigcodeTheme) -> El {
    let Some(summary) = state.usage.summary.as_ref() else {
        return build_table_empty("正在聚合实例数据…", t);
    };
    if summary.by_instance.is_empty() {
        return build_table_empty("当前筛选范围内暂无实例消耗", t);
    }

    let mut rows: Vec<&UsageInstanceBreakdown> = summary.by_instance.iter().collect();
    match state.usage.agg_sort_by {
        UsageAggSortBy::Tokens => rows.sort_by_key(|b| std::cmp::Reverse(b.total_tokens)),
        UsageAggSortBy::Cost => rows.sort_by(|a, b| {
            b.cost_usd
                .unwrap_or(-1.0)
                .total_cmp(&a.cost_usd.unwrap_or(-1.0))
        }),
        UsageAggSortBy::Turns => rows.sort_by_key(|b| std::cmp::Reverse(b.turns)),
        UsageAggSortBy::Speed => rows.sort_by(|a, b| {
            b.avg_output_tps
                .unwrap_or(-1.0)
                .total_cmp(&a.avg_output_tps.unwrap_or(-1.0))
        }),
    }

    let header = row()
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(7.0)
        .gap(10.0)
        .center_y()
        .child(
            el().grow(1.4)
                .shrink()
                .min_w(120.0)
                .child(text("实例").font(t.ty_small).color(t.text_muted)),
        )
        .child(el().w(116.0).child(text("占比").font(t.ty_small).color(t.text_muted)))
        .child(
            el().w(92.0)
                .justify_end()
                .child(text("总 Token").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            el().w(78.0)
                .justify_end()
                .child(text("缓存命中").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            el().w(90.0)
                .justify_end()
                .child(text("平均速率").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            el().w(64.0)
                .justify_end()
                .child(text("请求").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            el().w(82.0)
                .justify_end()
                .child(text("估算费用").font(t.ty_small).color(t.text_muted)),
        );

    let mut list = col().w_full().min_w(0.0).child(header).child(hairline(t.hairline));
    for (idx, inst) in rows.iter().enumerate() {
        let color =
            instance_chart_color(&inst.provider_kind, inst.accent_color.as_deref(), t.dark);
        let selected = state.usage.instance_filter.as_deref() == Some(inst.instance_id.as_str());
        let iid = inst.instance_id.clone();

        let hit_str = format!("{:.1}%", inst.cache_hit_rate * 100.0);
        let tps_str = inst.avg_output_tps.map_or_else(|| "—".to_owned(), format_tps);
        let cost_str = inst
            .cost_usd
            .map_or_else(|| "未定价".to_owned(), format_cost_usd);

        let mut r = instant_interactive(
            row()
                .key(format!("usage-inst-row-{idx}"))
                .w_full()
                .min_w(0.0)
                .min_h(44.0)
                .px(8.0)
                .py(7.0)
                .gap(10.0)
                .radius(6.0)
                .center_y()
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .cursor(t.interactive_cursor())
                .on_press(move |s: &mut DesktopState| {
                    let next = if s.usage.instance_filter.as_deref() == Some(iid.as_str()) {
                        None
                    } else {
                        Some(iid.clone())
                    };
                    s.set_usage_instance_filter(next);
                }),
        );
        if !selected {
            r = r.hover(t.hover).press(t.selected);
        }

        r = r
            .child(
                row()
                    .grow(1.4)
                    .shrink()
                    .min_w(120.0)
                    .gap(8.0)
                    .center_y()
                    .child(icons::agent_brand_icon(
                        &inst.provider_kind,
                        Some(&inst.instance_id),
                        &inst.display_name,
                        15.0,
                        t,
                    ))
                    .child(
                        text(inst.display_name.clone())
                            .font(t.ty_caption)
                            .color(t.text_primary)
                            .truncate(),
                    ),
            )
            .child(build_share_cell(inst.share_percent, color, 116.0, t))
            .child(
                el().w(92.0).justify_end().child(
                    text(format_compact_tokens(inst.total_tokens))
                        .font(t.ty_caption)
                        .color(t.text_primary),
                ),
            )
            .child(
                el().w(78.0)
                    .justify_end()
                    .child(text(hit_str).font(t.ty_caption).color(t.text_secondary)),
            )
            .child(
                el().w(90.0).justify_end().child(
                    text(tps_str).font(t.ty_caption).color(if inst.avg_output_tps.is_some() {
                        t.text_primary
                    } else {
                        t.text_muted
                    }),
                ),
            )
            .child(
                el().w(64.0).justify_end().child(
                    text(format_int_commas(inst.turns))
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
            )
            .child(
                el().w(82.0).justify_end().child(
                    text(cost_str).font(t.ty_caption).color(if inst.cost_usd.is_some() {
                        t.text_primary
                    } else {
                        t.text_muted
                    }),
                ),
            );

        list = list.child(r);
        if idx + 1 < rows.len() {
            list = list.child(hairline(t.hairline));
        }
    }

    list
}

fn build_share_cell(pct: f64, color: Color, width: f32, t: &PigcodeTheme) -> El {
    let clamped = pct.clamp(0.0, 100.0) as f32;
    let track = t.hairline;
    let bar = canvas_with(move |size, _scale| {
        let w = size[0].max(1.0);
        let h = size[1].max(1.0);
        let r = h * 0.5;
        let mut s = Shape::new().rounded_rect([0.0, 0.0, w, h], r, track);
        let fw = (w * (clamped / 100.0)).clamp(0.0, w);
        if fw > 0.5 {
            s = s.rounded_rect([0.0, 0.0, fw.max(h.min(w)), h], r, color);
        }
        s
    })
    .grow(1.0)
    .h(4.0)
    .a11y_hidden();

    row()
        .w(width)
        .gap(8.0)
        .center_y()
        .child(bar)
        .child(
            el().w(38.0)
                .justify_end()
                .child(text(format!("{pct:.1}%")).font(t.ty_small).color(t.text_muted)),
        )
}

// ============================================================================
// 6. Right-Side Slide-Out Request Detail Drawer (w = 360px, Flat Hairline)
// ============================================================================

fn build_request_detail_drawer(
    log: &UsageLogEntry,
    idx: usize,
    total_in_page: usize,
    t: &PigcodeTheme,
) -> El {
    let can_prev = idx > 0;
    let can_next = idx + 1 < total_in_page;

    let mut prev_btn = instant_interactive(
        el().key("usage-drawer-prev")
            .size(24.0, 24.0)
            .radius(6.0)
            .center(),
    );
    if can_prev {
        prev_btn = prev_btn
            .hover(t.hover)
            .press(t.selected)
            .cursor(t.interactive_cursor())
            .on_press(|s: &mut DesktopState| {
                let _ = s.select_adjacent_usage_log(-1);
            });
    }
    prev_btn = prev_btn.child(icon(&icons::ARROW_UP, 12.5).color(if can_prev {
        t.text_secondary
    } else {
        t.text_muted.alpha(0.35)
    }));

    let mut next_btn = instant_interactive(
        el().key("usage-drawer-next")
            .size(24.0, 24.0)
            .radius(6.0)
            .center(),
    );
    if can_next {
        next_btn = next_btn
            .hover(t.hover)
            .press(t.selected)
            .cursor(t.interactive_cursor())
            .on_press(|s: &mut DesktopState| {
                let _ = s.select_adjacent_usage_log(1);
            });
    }
    next_btn = next_btn.child(icon(&icons::ARROW_DOWN, 12.5).color(if can_next {
        t.text_secondary
    } else {
        t.text_muted.alpha(0.35)
    }));

    let close_btn = instant_interactive(
        el().key("usage-detail-drawer-close")
            .size(24.0, 24.0)
            .radius(6.0)
            .center()
            .hover(t.hover)
            .press(t.selected)
            .cursor(t.interactive_cursor())
            .on_press(|s: &mut DesktopState| s.select_usage_log(None)),
    )
    .child(icon(&icons::CLOSE, 13.0).color(t.text_secondary));

    let sticky_header = col()
        .w_full()
        .px(20.0)
        .py(16.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(4.0)
                .child(text("请求详情").font(t.ty_small).color(t.text_muted))
                .child(el().grow(1.0))
                .child(
                    text(format!("{} / {}", idx + 1, total_in_page))
                        .font(t.ty_small)
                        .color(t.text_muted),
                )
                .child(prev_btn)
                .child(next_btn)
                .child(close_btn),
        )
        .child(
            text(log.model_id.clone())
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .truncate(),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(icons::agent_brand_icon(
                    &log.provider_kind,
                    Some(&log.instance_id),
                    &log.display_name,
                    13.0,
                    t,
                ))
                .child(
                    text(log.display_name.clone())
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .truncate(),
                )
                .child(text("·").font(t.ty_small).color(t.text_muted))
                .child(
                    text(format_timestamp_full(log.created_at_ms))
                        .font(t.ty_small)
                        .color(t.text_muted),
                ),
        );

    // ---- Section A: Performance & Speed (2x2 flat hairline grid) ----
    let decode_ms = log
        .latency_ms
        .zip(log.first_token_ms)
        .and_then(|(lat, ft)| lat.checked_sub(ft))
        .filter(|&d| d > 0);
    let tps_mode = if log.provider_kind == "codex" {
        "综合吞吐"
    } else if decode_ms.is_some_and(|d| d >= 250) {
        "解码速率"
    } else {
        "综合速率"
    };
    let tps_val = log.output_tps.map_or_else(|| "—".to_owned(), format_tps);
    let lat_val = log
        .latency_ms
        .map_or_else(|| "—".to_owned(), format_latency_short);
    let lat_sub = log.latency_ms.map_or_else(
        || "未记录耗时".to_owned(),
        |ms| format!("{} ms", format_int_commas(ms)),
    );
    let ttft_val = log
        .first_token_ms
        .map_or_else(|| "—".to_owned(), format_latency_short);
    let ttft_sub = log.first_token_ms.map_or_else(
        || "未记录首字".to_owned(),
        |ms| format!("{} ms", format_int_commas(ms)),
    );
    let dec_val = decode_ms.map_or_else(|| "—".to_owned(), format_latency_short);
    let dec_sub = decode_ms.map_or_else(
        || "需含首字延迟".to_owned(),
        |ms| format!("{} ms", format_int_commas(ms)),
    );

    let perf_section = col()
        .w_full()
        .gap(8.0)
        .child(text("性能与速率").font(t.ty_small).color(t.text_muted))
        .child(hairline(t.hairline))
        .child(
            row()
                .w_full()
                .py(6.0)
                .gap(12.0)
                .child(build_drawer_metric_cell("输出速率", &tps_val, tps_mode, t))
                .child(el().w(0.5).h(48.0).fill(t.hairline))
                .child(build_drawer_metric_cell("总耗时", &lat_val, &lat_sub, t)),
        )
        .child(hairline(t.hairline))
        .child(
            row()
                .w_full()
                .py(6.0)
                .gap(12.0)
                .child(build_drawer_metric_cell(
                    "首字延迟 TTFT",
                    &ttft_val,
                    &ttft_sub,
                    t,
                ))
                .child(el().w(0.5).h(48.0).fill(t.hairline))
                .child(build_drawer_metric_cell("解码时长", &dec_val, &dec_sub, t)),
        )
        .child(hairline(t.hairline));

    // ---- Section B: Token Composition ----
    let total_tokens = log
        .input_tokens
        .saturating_add(log.cache_creation_tokens)
        .saturating_add(log.cached_input_tokens)
        .saturating_add(log.output_tokens);
    let cache_denom = log
        .input_tokens
        .saturating_add(log.cache_creation_tokens)
        .saturating_add(log.cached_input_tokens);
    let hit_rate_str = if cache_denom > 0 {
        format!(
            "{:.1}%",
            log.cached_input_tokens as f64 * 100.0 / cache_denom as f64
        )
    } else {
        "—".to_owned()
    };

    let c_fresh = if t.dark {
        hex_rgb(0x60, 0xA5, 0xFA)
    } else {
        hex_rgb(0x25, 0x63, 0xEB)
    };
    let c_cwrite = if t.dark {
        hex_rgb(0xF5, 0x9E, 0x0B)
    } else {
        hex_rgb(0xD9, 0x77, 0x06)
    };
    let c_cread = if t.dark {
        hex_rgb(0x34, 0xD3, 0x99)
    } else {
        hex_rgb(0x05, 0x96, 0x69)
    };
    let c_out = if t.dark {
        hex_rgb(0xA7, 0x8B, 0xFA)
    } else {
        hex_rgb(0x7C, 0x3A, 0xED)
    };

    let token_bar = build_token_composition_bar(
        log.input_tokens,
        log.cache_creation_tokens,
        log.cached_input_tokens,
        log.output_tokens,
        c_fresh,
        c_cwrite,
        c_cread,
        c_out,
        t.hairline,
    );

    let out_label = if log.reasoning_tokens > 0 {
        format!("输出（含思考 {}）", format_int_commas(log.reasoning_tokens))
    } else {
        "输出".to_owned()
    };

    let token_section = col()
        .w_full()
        .gap(8.0)
        .child(
            row()
                .w_full()
                .center_y()
                .child(text("Token 构成").font(t.ty_small).color(t.text_muted).grow(1.0))
                .child(
                    text(format!("合计 {}", format_int_commas(total_tokens)))
                        .font(t.ty_small)
                        .color(t.text_primary),
                ),
        )
        .child(token_bar)
        .child(build_drawer_kv_row(
            "净输入",
            &format_int_commas(log.input_tokens),
            Some(c_fresh),
            t,
        ))
        .child(build_drawer_kv_row(
            "缓存写入",
            &format_int_commas(log.cache_creation_tokens),
            Some(c_cwrite),
            t,
        ))
        .child(build_drawer_kv_row(
            "缓存读取",
            &format_int_commas(log.cached_input_tokens),
            Some(c_cread),
            t,
        ))
        .child(build_drawer_kv_row(
            &out_label,
            &format_int_commas(log.output_tokens),
            Some(c_out),
            t,
        ))
        .child(hairline(t.hairline))
        .child(build_drawer_kv_row("缓存命中率", &hit_rate_str, None, t));

    // ---- Section C: 4-Channel Cost Breakdown (6dp USD) ----
    let mut cost_section = col()
        .w_full()
        .gap(7.0)
        .child(
            row()
                .w_full()
                .center_y()
                .child(text("费用拆分").font(t.ty_small).color(t.text_muted).grow(1.0))
                .child(
                    text(log.cost_usd.map_or_else(|| "未定价".to_owned(), format_usd_6))
                        .font(t.ty_small)
                        .color(if log.cost_usd.is_some() {
                            t.text_primary
                        } else {
                            t.text_muted
                        }),
                ),
        )
        .child(hairline(t.hairline));

    if let Some(total_c) = log.cost_usd {
        if let Some(in_c) = log.input_cost_usd {
            cost_section =
                cost_section.child(build_drawer_kv_row("输入成本", &format_usd_6(in_c), None, t));
        }
        if let Some(out_c) = log.output_cost_usd {
            cost_section =
                cost_section.child(build_drawer_kv_row("输出成本", &format_usd_6(out_c), None, t));
        }
        if let Some(cr_c) = log.cache_read_cost_usd {
            cost_section = cost_section.child(build_drawer_kv_row(
                "缓存读取成本",
                &format_usd_6(cr_c),
                None,
                t,
            ));
        }
        if let Some(cw_c) = log.cache_creation_cost_usd {
            cost_section = cost_section.child(build_drawer_kv_row(
                "缓存写入成本",
                &format_usd_6(cw_c),
                None,
                t,
            ));
        }
        cost_section = cost_section
            .child(hairline(t.hairline))
            .child(build_drawer_kv_row("总费用", &format_usd_6(total_c), None, t));
    } else {
        cost_section = cost_section.child(
            text("当前模型为免费或未收录至公开费率表，未估算费用。")
                .font(t.ty_small)
                .color(t.text_muted),
        );
    }

    // ---- Section D: Request Metadata (Clickable session_id filter + copyable request_id) ----
    let mut meta_section = col()
        .w_full()
        .gap(8.0)
        .child(text("请求元信息").font(t.ty_small).color(t.text_muted))
        .child(hairline(t.hairline))
        .child(build_drawer_kv_row(
            "实例",
            &format!("{} ({})", log.display_name, log.instance_id),
            None,
            t,
        ))
        .child(build_drawer_kv_row(
            "数据来源",
            data_source_label(log.data_source.as_deref()),
            None,
            t,
        ));

    if let Some(ref sid) = log.session_id {
        let sid_filter = sid.clone();
        meta_section = meta_section.child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(text("会话 ID").font(t.ty_small).color(t.text_muted))
                .child(el().grow(1.0))
                .child(
                    instant_interactive(
                        row()
                            .key("usage-drawer-filter-session")
                            .max_w(218.0)
                            .h(24.0)
                            .px(7.0)
                            .radius(6.0)
                            .gap(5.0)
                            .center_y()
                            .hover(t.hover)
                            .press(t.selected)
                            .cursor(t.interactive_cursor())
                            .on_press(move |s: &mut DesktopState| {
                                s.set_usage_search_query_immediate(sid_filter.clone());
                                s.show_toast("已按当前会话 ID 筛选");
                            }),
                    )
                    .child(icon(&icons::SEARCH, 10.5).color(t.text_muted))
                    .child(
                        text(sid.clone())
                            .font(t.ty_cv_mono_sm)
                            .color(t.text_primary)
                            .truncate()
                            .shrink()
                            .min_w(0.0),
                    ),
                ),
        );
    }

    let copy_req_id = log.id.clone();
    meta_section = meta_section.child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(text("请求 ID").font(t.ty_small).color(t.text_muted))
            .child(el().grow(1.0))
            .child(
                instant_interactive(
                    row()
                        .key("usage-drawer-copy-id")
                        .max_w(218.0)
                        .h(24.0)
                        .px(7.0)
                        .radius(6.0)
                        .gap(5.0)
                        .center_y()
                        .hover(t.hover)
                        .press(t.selected)
                        .cursor(t.interactive_cursor())
                        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                            tx.copy(&copy_req_id);
                            s.show_toast("已复制请求 ID");
                        }),
                )
                .child(
                    text(log.id.clone())
                        .font(t.ty_cv_mono_sm)
                        .color(t.text_secondary)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                )
                .child(icon(&icons::COPY, 10.5).color(t.text_muted)),
            ),
    );

    let body = col()
        .w_full()
        .min_w(0.0)
        .px(20.0)
        .py(16.0)
        .gap(20.0)
        .child(perf_section)
        .child(token_section)
        .child(cost_section)
        .child(meta_section)
        .child(
            text("快捷键：↑ / ↓ 切换上下条请求 · Esc 关闭")
                .font(t.ty_small)
                .color(t.text_muted),
        );

    col()
        .key("usage-detail-drawer")
        .w(360.0)
        .h_full()
        .min_h(0.0)
        .fill(t.content_bg)
        .child(sticky_header)
        .child(hairline(t.hairline))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(body),
        )
}

fn build_drawer_metric_cell(label: &str, value: &str, sub: &str, t: &PigcodeTheme) -> El {
    col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .child(text(label).font(t.ty_small).color(t.text_muted).truncate())
        .child(
            text(value)
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .truncate(),
        )
        .child(text(sub).font(t.ty_small).color(t.text_muted).truncate())
}

fn build_drawer_kv_row(
    label: &str,
    value: &str,
    dot_color: Option<Color>,
    t: &PigcodeTheme,
) -> El {
    let mut left = row().gap(6.0).center_y();
    if let Some(dc) = dot_color {
        left = left.child(el().size(6.0, 6.0).radius(3.0).fill(dc));
    }
    left = left.child(text(label).font(t.ty_small).color(t.text_secondary));

    row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(left)
        .child(el().grow(1.0))
        .child(
            text(value)
                .font(t.ty_caption)
                .color(t.text_primary)
                .truncate(),
        )
}

#[allow(clippy::too_many_arguments)]
fn build_token_composition_bar(
    fresh_in: u64,
    cache_create: u64,
    cache_read: u64,
    output: u64,
    c_fresh: Color,
    c_cwrite: Color,
    c_cread: Color,
    c_out: Color,
    track: Color,
) -> El {
    let total = fresh_in
        .saturating_add(cache_create)
        .saturating_add(cache_read)
        .saturating_add(output);
    let segs = [
        (fresh_in, c_fresh),
        (cache_create, c_cwrite),
        (cache_read, c_cread),
        (output, c_out),
    ];
    canvas_with(move |size, _scale| {
        let w = size[0].max(1.0);
        let h = size[1].max(1.0);
        let r = h * 0.5;
        let mut shape = Shape::new().rounded_rect([0.0, 0.0, w, h], r, track);
        if total == 0 {
            return shape;
        }
        let mut x = 0.0_f32;
        for (val, col) in segs {
            if val == 0 {
                continue;
            }
            let seg_w = (w * (val as f64 / total as f64) as f32).max(2.0);
            let draw_w = seg_w.min((w - x).max(0.0));
            if draw_w > 0.5 {
                shape = shape.rect([x, 0.0, draw_w, h], col);
                x += draw_w + 1.0;
            }
        }
        shape
    })
    .w_full()
    .h(5.0)
    .a11y_hidden()
}

// ============================================================================
// 7. Dedicated「账号额度」Tab (T3 Remaining Quotas + Pin-to-Ring)
// ============================================================================

fn build_quotas_tab_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    let agents = state.usage_host_agents();
    let now_ms = crate::state::now_unix_ms();

    let status_caption = if state.settings.agent_usage_checking {
        "正在刷新远程额度…".to_owned()
    } else if let Some(latest_ms) = agents
        .iter()
        .filter_map(|a| a.usage_limits.as_ref().map(|u| u.checked_at_ms))
        .filter(|&ms| ms > 0)
        .max()
    {
        format!("最近检查：{}", format_relative_ms(latest_ms))
    } else {
        "点击右上角「刷新」拉取实时额度".to_owned()
    };

    let mut section = col()
        .key("usage-remaining-quota-section")
        .w_full()
        .min_w(0.0)
        .gap(0.0)
        .child(settings_group_header(
            "账号剩余额度",
            Some(text(status_caption).font(t.ty_small).color(t.text_muted)),
            t,
        ));

    if agents.is_empty() {
        return section.child(build_table_empty("当前主机暂无已启用的 Agent 实例", t));
    }

    for (idx, inst) in agents.iter().enumerate() {
        let pinned = state.usage_ring_instance_id.as_deref() == Some(inst.id.as_str());
        let iid_for_pin = inst.id.clone();

        let mut pin_btn = instant_interactive(
            row()
                .key(format!("usage-pin-ring-{}", inst.id))
                .h(26.0)
                .px(9.0)
                .radius(13.0)
                .gap(5.0)
                .center_y()
                .fill(if pinned { t.selected } else { t.content_bg })
                .border(0.5, t.control_border)
                .cursor(t.interactive_cursor())
                .on_press(move |s: &mut DesktopState| {
                    let next = if s.usage_ring_instance_id.as_deref() == Some(iid_for_pin.as_str())
                    {
                        None
                    } else {
                        Some(iid_for_pin.clone())
                    };
                    s.set_usage_ring_instance(next);
                }),
        );
        if !pinned {
            pin_btn = pin_btn.hover(t.hover).press(t.selected);
        }
        pin_btn = pin_btn
            .child(icon(&icons::PIN, 11.5).color(if pinned {
                t.text_primary
            } else {
                t.text_muted
            }))
            .child(
                text(if pinned { "圆环已固定" } else { "固定到圆环" })
                    .font(t.ty_small)
                    .color(if pinned {
                        t.text_primary
                    } else {
                        t.text_secondary
                    }),
            );

        let plan_label = inst
            .usage_limits
            .as_ref()
            .and_then(|u| u.plan.as_deref())
            .filter(|s| !s.trim().is_empty());

        let mut name_row = row()
            .gap(8.0)
            .center_y()
            .child(icons::agent_brand_icon(
                &inst.agent_id,
                Some(&inst.id),
                &inst.display_name,
                16.0,
                t,
            ))
            .child(
                text(inst.display_name.clone())
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .truncate(),
            );
        if let Some(plan) = plan_label {
            name_row = name_row.child(quiet_badge(plan, t.text_secondary, t));
        }

        let auth_caption = inst
            .auth_summary
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("已配置");

        let left_meta = col()
            .w(248.0)
            .gap(8.0)
            .child(name_row)
            .child(text(auth_caption).font(t.ty_small).color(t.text_muted).truncate())
            .child(row().child(pin_btn));

        let right_windows = build_instance_quota_windows(inst, now_ms, t);

        section = section.child(
            row()
                .w_full()
                .min_w(0.0)
                .py(16.0)
                .gap(24.0)
                .child(left_meta)
                .child(right_windows),
        );
        if idx + 1 < agents.len() {
            section = section.child(hairline(t.hairline));
        }
    }

    // Quiet bottom footer link back to Analytics
    section = section.child(hairline(t.hairline)).child(
        row()
            .w_full()
            .py(14.0)
            .gap(8.0)
            .center_y()
            .child(
                text("需要排查单次请求速率、首字延迟或费用明细？")
                    .font(t.ty_small)
                    .color(t.text_muted),
            )
            .child(
                instant_interactive(
                    el().key("usage-go-analytics-link")
                        .h(26.0)
                        .px(8.0)
                        .radius(6.0)
                        .center()
                        .hover(t.hover)
                        .press(t.selected)
                        .cursor(t.interactive_cursor())
                        .on_press(|s: &mut DesktopState| {
                            s.set_usage_top_tab(UsageTopTab::Analytics);
                        }),
                )
                .child(text("前往用量分析 →").font(t.ty_small).color(t.text_primary)),
            ),
    );

    section
}

fn build_instance_quota_windows(
    inst: &AgentInstanceOption,
    now_ms: i64,
    t: &PigcodeTheme,
) -> El {
    let mut wrap = col().grow(1.0).shrink().min_w(0.0).gap(12.0);
    let Some(limits) = inst.usage_limits.as_ref() else {
        return wrap.child(
            text("尚未拉取该账号的远程额度窗口")
                .font(t.ty_caption)
                .color(t.text_muted),
        );
    };
    if limits.windows.is_empty() {
        let reason_msg = limits
            .message
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(match limits.unavailable_reason {
                Some(AgentUsageUnavailableReason::Unauthenticated) => {
                    "未登录订阅账号，暂无法获取额度"
                }
                Some(AgentUsageUnavailableReason::Unsupported) => {
                    "此 Agent 暂不提供远程订阅配额窗口"
                }
                Some(AgentUsageUnavailableReason::ProbeFailed) => {
                    "远程额度查询失败，请稍后刷新重试"
                }
                None => "暂无可用额度窗口",
            });
        return wrap.child(text(reason_msg).font(t.ty_caption).color(t.text_muted));
    }

    let track_color = t.text_muted.alpha(if t.dark { 0.22 } else { 0.14 });
    let tick_color = t.text_primary.alpha(if t.dark { 0.60 } else { 0.45 });

    for win in &limits.windows {
        let remaining = (100.0 - win.used_percent).clamp(0.0, 100.0);
        let bar_color = remaining_quota_color(remaining, t);
        let pct_color = if remaining <= 10.0 {
            t.danger
        } else if remaining <= 25.0 {
            t.warning
        } else {
            t.text_primary
        };
        let pacing = compute_pacing_fraction(win, now_ms);
        let rem_str = format_remaining_percent(win.used_percent);
        let countdown = win
            .resets_at_ms
            .and_then(|ms| format_reset_countdown(ms, now_ms));

        let mut meta_right = row()
            .gap(8.0)
            .center_y()
            .child(
                text(format!("剩余 {rem_str}"))
                    .font(t.ty_caption)
                    .color(pct_color),
            );
        if let Some(cd) = countdown {
            meta_right = meta_right.child(text(cd).font(t.ty_small).color(t.text_muted));
        }

        wrap = wrap.child(
            col()
                .key(format!("usage-win-{}-{}", inst.id, win.id))
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .gap(12.0)
                        .center_y()
                        .child(
                            text(win.label.clone())
                                .font(t.ty_caption)
                                .color(t.text_primary)
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        )
                        .child(meta_right),
                )
                .child(build_remaining_quota_bar(
                    remaining as f32,
                    pacing,
                    bar_color,
                    track_color,
                    tick_color,
                    6.0,
                )),
        );
    }

    wrap
}

// ============================================================================
// 8. Shared Micro-Primitives & Formatting Helpers
// ============================================================================

fn mount_dropdown_surface(
    anchor_key: &'static str,
    scrim_key: &'static str,
    placement: Placement,
    body: El,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    layer.push(
        scrim::<DesktopState>(scrim_key, |s| {
            s.usage.open_dropdown = None;
            s.usage.date_error = None;
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(&t.kit, surface, anchor_key, placement, 6.0));
}

fn build_inline_pill(
    key: impl Into<String>,
    label: &str,
    active: bool,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let mut btn = instant_interactive(
        el().key(key.into())
            .role("tab")
            .label(label)
            .h(28.0)
            .px(10.0)
            .radius(8.0)
            .center()
            .fill(if active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .cursor(t.interactive_cursor())
            .on_press(on_press),
    );
    if !active {
        btn = btn.hover(t.hover).press(t.selected);
    }
    btn.child(text(label).font(t.ty_caption).color(if active {
        t.text_primary
    } else {
        t.text_muted
    }))
}

fn build_dropdown_item(
    key: String,
    label: &str,
    selected: bool,
    hint: Option<&str>,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let mut item = instant_interactive(
        row()
            .key(key)
            .role("menuitem")
            .w_full()
            .min_w(0.0)
            .h(30.0)
            .px(8.0)
            .radius(6.0)
            .gap(8.0)
            .center_y()
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .cursor(t.interactive_cursor())
            .on_press(on_press),
    );
    if !selected {
        item = item.hover(t.hover).press(t.selected);
    }

    item = item.child(
        text(label)
            .font(t.ty_caption)
            .color(if selected {
                t.text_primary
            } else {
                t.text_secondary
            })
            .truncate()
            .grow(1.0)
            .shrink()
            .min_w(0.0),
    );
    if let Some(h) = hint {
        item = item.child(text(h).font(t.ty_small).color(t.text_muted));
    }
    if selected {
        item = item.child(icon(&icons::CHECK, 12.0).color(t.text_primary));
    }
    item
}

fn build_table_empty(msg: &str, t: &PigcodeTheme) -> El {
    el().w_full()
        .py(36.0)
        .center()
        .child(text(msg).font(t.ty_caption).color(t.text_muted))
}

fn format_relative_ms(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|dt| format_relative_timestamp(&dt.to_rfc3339()))
        .unwrap_or_else(|| "刚刚".to_owned())
}

fn active_brand_list(
    state: &DesktopState,
    agents: &[AgentInstanceOption],
) -> Vec<(&'static str, &'static str)> {
    let mut has_claude = false;
    let mut has_codex = false;
    let mut has_opencode = false;
    let mut has_antigravity = false;

    for a in agents {
        match DesktopState::provider_kind_for_agent(a) {
            "claude" => has_claude = true,
            "codex" => has_codex = true,
            "opencode" => has_opencode = true,
            "antigravity" => has_antigravity = true,
            _ => {}
        }
    }
    if let Some(ref s) = state.usage.summary {
        for inst in &s.by_instance {
            match inst.provider_kind.as_str() {
                "claude" => has_claude = true,
                "codex" => has_codex = true,
                "opencode" => has_opencode = true,
                "antigravity" => has_antigravity = true,
                _ => {}
            }
        }
    }

    let mut out = Vec::with_capacity(4);
    if has_antigravity {
        out.push(("Antigravity", "antigravity"));
    }
    if has_claude {
        out.push(("Claude", "claude"));
    }
    if has_codex {
        out.push(("Codex", "codex"));
    }
    if has_opencode {
        out.push(("OpenCode", "opencode"));
    }
    out
}

fn critical_used_pct(inst: &AgentInstanceOption) -> Option<f64> {
    let limits = inst.usage_limits.as_ref()?;
    let now_ms = crate::state::now_unix_ms();
    limits
        .windows
        .iter()
        .filter(|w| w.resets_at_ms.is_none_or(|ms| ms > now_ms))
        .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
        .or_else(|| limits.windows.first())
        .map(|w| w.used_percent.clamp(0.0, 100.0))
}

fn critical_remaining_pct(inst: &AgentInstanceOption) -> Option<f64> {
    critical_used_pct(inst).map(|u| (100.0 - u).clamp(0.0, 100.0))
}

fn lowest_remaining_quota_pct(agents: &[AgentInstanceOption]) -> Option<f64> {
    agents
        .iter()
        .filter_map(critical_remaining_pct)
        .min_by(f64::total_cmp)
}

fn active_range_button_label(state: &DesktopState) -> String {
    match state.usage.range {
        UsageRange::Today => "今日".to_owned(),
        UsageRange::Last24Hours => "近 24 小时".to_owned(),
        UsageRange::Last7Days => "近 7 天".to_owned(),
        UsageRange::Last14Days => "近 14 天".to_owned(),
        UsageRange::Last30Days => "近 30 天".to_owned(),
        UsageRange::All => "全部历史".to_owned(),
        UsageRange::Custom => {
            let s_lbl = state
                .usage
                .custom_start_ms
                .and_then(|ms| Local.timestamp_millis_opt(ms).single())
                .map_or_else(|| "自定义".to_owned(), |dt| dt.format("%m-%d %H:%M").to_string());
            if state.usage.custom_live_end {
                format!("{s_lbl} → 至今")
            } else {
                let e_lbl = state
                    .usage
                    .custom_end_ms
                    .and_then(|ms| Local.timestamp_millis_opt(ms).single())
                    .map_or_else(|| "结束".to_owned(), |dt| dt.format("%m-%d %H:%M").to_string());
                format!("{s_lbl} → {e_lbl}")
            }
        }
    }
}

fn log_sort_label(sort: UsageLogSortBy) -> &'static str {
    match sort {
        UsageLogSortBy::TimeDesc => "最新优先",
        UsageLogSortBy::CostDesc => "费用最高",
        UsageLogSortBy::TokensDesc => "Token 最多",
        UsageLogSortBy::LatencyDesc => "耗时最长",
        UsageLogSortBy::SpeedDesc => "速率最快",
    }
}

fn data_source_label(src: Option<&str>) -> &'static str {
    match src {
        Some("antigravity_db") => "Antigravity 本地库",
        Some("claude_jsonl") => "Claude 会话日志",
        Some("codex_zst") => "Codex 压缩归档 (.zst)",
        Some("codex_jsonl") => "Codex 会话日志",
        Some("opencode_v2") => "OpenCode v2 数据库",
        Some("opencode_v1") => "OpenCode v1 数据库",
        Some("opencode_json") => "OpenCode 历史 JSON",
        Some("pigcode_run") => "Pigcode 运行记录",
        _ => "本地同步记录",
    }
}

fn instance_chart_color(provider_kind: &str, accent_hex: Option<&str>, dark: bool) -> Color {
    if let Some(hex) = accent_hex
        && let Some((r, g, b)) = parse_hex_rgb(hex)
    {
        return hex_rgb(r, g, b);
    }
    match provider_kind {
        "claude" => {
            if dark {
                hex_rgb(0xE0, 0x87, 0x69)
            } else {
                hex_rgb(0xD9, 0x77, 0x57)
            }
        }
        "codex" => {
            if dark {
                hex_rgb(0x60, 0xA5, 0xFA)
            } else {
                hex_rgb(0x25, 0x63, 0xEB)
            }
        }
        "opencode" => {
            if dark {
                hex_rgb(0x2D, 0xD4, 0xBF)
            } else {
                hex_rgb(0x0F, 0x76, 0x6E)
            }
        }
        "antigravity" => {
            if dark {
                hex_rgb(0xA7, 0x8B, 0xFA)
            } else {
                hex_rgb(0x7C, 0x3A, 0xED)
            }
        }
        _ => {
            if dark {
                hex_rgb(0x94, 0xA3, 0xB8)
            } else {
                hex_rgb(0x64, 0x74, 0x8B)
            }
        }
    }
}

fn days_in_calendar_month(year: i32, month: u32) -> u32 {
    let (next_y, next_m) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    NaiveDate::from_ymd_opt(next_y, next_m, 1)
        .and_then(|d| d.pred_opt())
        .map_or(30, |d| d.day())
}

fn format_int_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

fn format_usd_4(usd: f64) -> String {
    if usd > 0.0 && usd < 0.0001 {
        "<$0.0001".to_owned()
    } else {
        format!("${usd:.4}")
    }
}

fn format_usd_6(usd: f64) -> String {
    format!("${usd:.6}")
}

fn format_latency_short(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

fn format_tps(tps: f64) -> String {
    format!("{tps:.1} tok/s")
}

fn format_timestamp_short(ms: i64) -> String {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map_or_else(
            || "—".to_owned(),
            |dt| dt.format("%m-%d %H:%M:%S").to_string(),
        )
}

fn format_timestamp_full(ms: i64) -> String {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map_or_else(
            || "—".to_owned(),
            |dt| dt.format("%Y-%m-%d %H:%M:%S").to_string(),
        )
}
