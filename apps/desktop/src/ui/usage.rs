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

use chrono::{Datelike, Local, NaiveDate, TimeZone};
use pigcode_protocol::methods::UsageSummaryResult;
use pigcode_protocol::{
    AgentInstanceOption, AgentModelUsageSummary, AgentUsageUnavailableReason, AgentUsageWindow,
    AgentUsageWindowKind, UsageInstanceBreakdown, UsageLogEntry, UsageLogSortBy,
    UsageModelBreakdown, UsageRange,
};
use rune::{
    Color, El, LineCap, ScrollSpec, Shape, TextStyle, Tx, canvas_with, col, el, hairline, icon,
    row, text,
};
use rune_kit::{Placement, Switch, TextInput, popover, scrim};

use crate::host_bridge::format_relative_timestamp;
use crate::state::{
    DesktopState, SettingsSection, UsageAggSortBy, UsageChartMetric, UsageDateField,
    UsageDetailTab, UsageDropdownKind, UsageTopTab,
};
use crate::ui::icons;
use crate::ui::settings::{instant_interactive, quiet_badge};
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
        .fill(t.pane_bg)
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

    // Top-level segmented switcher: `账号额度 | 用量分析` (Quotas first, uniform `ty_caption` weight).
    let mut top_tabs = segmented_track("usage-top-tabs", t);
    let tab_specs: [(&'static str, &'static str, UsageTopTab, Option<Color>); 2] = [
        (
            "usage-top-tab-quotas",
            "账号额度",
            UsageTopTab::Quotas,
            quota_alert_dot,
        ),
        (
            "usage-top-tab-analytics",
            "用量分析",
            UsageTopTab::Analytics,
            None,
        ),
    ];
    for (el_key, label, tab, dot_color) in tab_specs {
        let active = state.usage.top_tab == tab;
        let active_fill = if t.dark { t.elevated_bg } else { t.content_bg };
        let mut btn = instant_interactive(
            row()
                .key(el_key)
                .role("tab")
                .label(label)
                .h(26.0)
                .px(12.0)
                .radius(7.0)
                .gap(6.0)
                .center_y()
                .cursor(t.interactive_cursor())
                .fill(if active {
                    active_fill
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| s.set_usage_top_tab(tab)),
        );
        if active {
            btn = btn.border(0.5, t.control_border);
        } else {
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
    let refresh_btn = instant_interactive(
        row()
            .key("usage-refresh-btn")
            .role("button")
            .label("刷新用量数据")
            .h(32.0)
            .px(12.0)
            .radius(8.0)
            .gap(6.0)
            .center_y()
            .fill(t.content_bg)
            .border(0.5, t.control_border)
            .hover(t.hover)
            .press(t.selected)
            .cursor(t.interactive_cursor())
            .on_press(|s: &mut DesktopState| s.refresh_usage_page()),
    )
    .child(icon(&icons::REFRESH, 13.0).color(t.text_secondary))
    .child(
        text(if refresh_busy {
            "同步中…"
        } else {
            "刷新"
        })
        .font(t.ty_caption)
        .color(t.text_primary),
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

fn build_auto_refresh_dropdown(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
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
            .h(32.0)
            .px(10.0)
            .radius(8.0)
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
        .child(
            icon(&icons::CLOCK, 12.0).color(if state.usage.refresh_interval_secs > 0 {
                t.text_secondary
            } else {
                t.text_muted
            }),
        )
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

fn build_date_range_trigger(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let open = state.usage.open_dropdown == Some(UsageDropdownKind::DateRange);
    let label = active_range_button_label(state);
    let mut trigger = instant_interactive(
        row()
            .key("usage-date-range-trigger")
            .role("button")
            .label("选择时间范围")
            .h(32.0)
            .px(12.0)
            .radius(8.0)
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
    let draft_end = if state.usage.draft_live_end {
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

    let end_row = if state.usage.draft_live_end {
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
            Switch::new(state.usage.draft_live_end)
                .flat()
                .label("结束时间实时至今")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.usage.draft_live_end = !s.usage.draft_live_end;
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
            .fill(if active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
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
            .h(32.0)
            .px(12.0)
            .radius(8.0)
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

    // Pure-icon compact segmented provider switcher (matching cc-switch top filter bar):
    // `[⊞] [A] [✳] [◎] [▣]` with native hover tooltips and crisp elevated active tile.
    let active_fill = if t.dark { t.elevated_bg } else { t.content_bg };
    let mut brand_row = segmented_track("usage-brand-filter", t);

    let all_active = state.usage.provider_filter.is_none();
    let mut all_btn = instant_interactive(
        el().key("usage-brand-all")
            .role("tab")
            .label("全部数据源")
            .help("全部")
            .w(34.0)
            .h(26.0)
            .radius(7.0)
            .center()
            .cursor(t.interactive_cursor())
            .fill(if all_active {
                active_fill
            } else {
                Color::TRANSPARENT
            })
            .on_press(|s: &mut DesktopState| s.set_usage_provider_filter(None)),
    );
    if all_active {
        all_btn = all_btn.border(0.5, t.control_border);
    } else {
        all_btn = all_btn.hover(t.hover).press(t.selected);
    }
    all_btn = all_btn.child(icon(&icons::LAYOUT_GRID, 15.0).color(if all_active {
        t.text_primary
    } else {
        t.text_muted
    }));
    brand_row = brand_row.child(all_btn);

    for (label, key_str) in active_brands {
        let active = state.usage.provider_filter.as_deref() == Some(key_str);
        let key_owned = key_str.to_owned();
        let mut b_btn = instant_interactive(
            el().key(format!("usage-brand-{key_str}"))
                .role("tab")
                .label(label)
                .help(label)
                .w(34.0)
                .h(26.0)
                .radius(7.0)
                .center()
                .cursor(t.interactive_cursor())
                .fill(if active {
                    active_fill
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.set_usage_provider_filter(Some(key_owned.clone()))
                }),
        );
        if active {
            b_btn = b_btn.border(0.5, t.control_border);
        } else {
            b_btn = b_btn.hover(t.hover).press(t.selected);
        }
        b_btn = b_btn.child(icons::agent_brand_icon(
            key_str,
            Some(key_str),
            label,
            15.0,
            t,
        ));
        brand_row = brand_row.child(b_btn);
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
    let selected_agent = state
        .usage
        .instance_filter
        .as_deref()
        .and_then(|id| agents.iter().find(|a| a.id == id));
    let inst_label =
        selected_agent.map_or_else(|| "全部实例".to_owned(), |a| a.display_name.clone());
    let inst_open = state.usage.open_dropdown == Some(UsageDropdownKind::Instance);
    let mut inst_dd = instant_interactive(
        row()
            .key("usage-filter-instance-dd")
            .role("button")
            .label("按实例筛选")
            .h(32.0)
            .px(10.0)
            .radius(8.0)
            .gap(6.0)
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
    if let Some(a) = selected_agent {
        inst_dd = inst_dd.child(icons::agent_brand_icon(
            &a.agent_id,
            Some(&a.id),
            &a.display_name,
            13.0,
            t,
        ));
    }
    inst_dd = inst_dd
        .child(text(inst_label).font(t.ty_caption).color(
            if state.usage.instance_filter.is_some() {
                t.text_primary
            } else {
                t.text_secondary
            },
        ))
        .child(icon(&icons::CHEVRON_DOWN, 11.0).color(t.text_muted));

    if inst_open {
        let mut menu = col()
            .key("usage-instance-popover")
            .w(224.0)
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
            let brand_el = icons::agent_brand_icon(
                &inst.agent_id,
                Some(&inst.id),
                &inst.display_name,
                14.0,
                t,
            );
            menu = menu.child(build_dropdown_item_with_icon(
                format!("usage-inst-opt-{}", inst.id),
                Some(brand_el),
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
            .h(32.0)
            .max_w(212.0)
            .px(10.0)
            .radius(8.0)
            .gap(6.0)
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
        .height(26.0)
        .width(None)
        .on_edit(|s: &mut DesktopState| &mut s.usage.search_edit)
        .on_submit(|s: &mut DesktopState, _| s.submit_usage_search())
        .build(&t.kit);

    let mut search_wrap = row()
        .key("usage-search-input")
        .w(224.0)
        .h(32.0)
        .px(10.0)
        .radius(8.0)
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
        .child(inst_dd)
        .child(model_dd)
        .child(el().grow(1.0).shrink().min_w(4.0))
        .child(search_wrap);

    if state.has_active_usage_filters() {
        bar = bar.child(
            instant_interactive(
                el().key("usage-reset-filters-btn")
                    .h(32.0)
                    .px(10.0)
                    .radius(8.0)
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
// 3. cc-switch-Inspired Structured Hero Overview (Brand Anchor + 5-Cell Breakdown)
// ============================================================================

fn usage_channel_colors(dark: bool) -> (Color, Color, Color, Color) {
    // Calibrated 4-channel palette shared across Hero breakdown, smooth area chart, and drawer:
    // (Fresh Input = Cobalt, Output = Emerald, Cache Write = Amber, Cache Read = Violet)
    if dark {
        (
            hex_rgb(0x60, 0xA5, 0xFA),
            hex_rgb(0x34, 0xD3, 0x99),
            hex_rgb(0xFB, 0xBF, 0x24),
            hex_rgb(0xA7, 0x8B, 0xFA),
        )
    } else {
        (
            hex_rgb(0x25, 0x63, 0xEB),
            hex_rgb(0x10, 0xB9, 0x81),
            hex_rgb(0xD9, 0x77, 0x06),
            hex_rgb(0x7C, 0x3A, 0xED),
        )
    }
}

fn build_hero_kpi_strip(state: &DesktopState, t: &PigcodeTheme) -> El {
    let summary = state.usage.summary.as_ref();
    let range_sub = active_range_button_label(state);
    let agents = state.usage_host_agents();
    let (c_input, c_output, c_write, c_read) = usage_channel_colors(t.dark);
    let inner_surface = if t.dark { t.elevated_bg } else { t.content_bg };

    // Resolve active context anchor (specific instance -> specific provider -> All).
    let (anchor_icon, scope_prefix): (El, String) = if let Some(iid) =
        state.usage.instance_filter.as_deref()
        && let Some(inst) = agents.iter().find(|a| a.id == iid)
    {
        (
            icons::agent_brand_icon(&inst.agent_id, Some(&inst.id), &inst.display_name, 20.0, t),
            inst.display_name.clone(),
        )
    } else if let Some(pf) = state.usage.provider_filter.as_deref() {
        let lbl = match pf {
            "antigravity" => "Antigravity",
            "claude" => "Claude",
            "codex" => "Codex",
            "opencode" => "OpenCode",
            other => other,
        };
        (
            icons::agent_brand_icon(pf, Some(pf), lbl, 20.0, t),
            lbl.to_owned(),
        )
    } else {
        (
            icon(&icons::ACTIVITY, 19.0).color(t.text_primary),
            "全部数据源".to_owned(),
        )
    };

    let (
        total_short,
        total_exact,
        cost_val,
        cost_sub,
        speed_val,
        speed_sub,
        turns_val,
        input_val,
        output_val,
        write_val,
        write_muted,
        read_val,
        hit_pct_val,
        hit_pct_label,
    ) = if let Some(s) = summary {
        let k = &s.kpis;
        let t_short = format_compact_tokens(k.total_tokens);
        let t_exact = format!("{} tokens", format_int_commas(k.total_tokens));
        let c_val = k
            .estimated_cost_usd
            .map_or_else(|| "—".to_owned(), format_cost_usd);
        let c_sub = match (k.estimated_cost_usd, k.total_turns) {
            (Some(c), n) if n > 0 => format!("均单次 {}", format_usd_4(c / n as f64)),
            _ => "按公开费率估算".to_owned(),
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
        let turns_v = format_int_commas(k.total_turns);
        let in_v = format_compact_tokens(k.input_tokens);
        let out_v = format_compact_tokens(k.output_tokens);
        let w_muted = k.cache_creation_tokens == 0;
        let w_v = if w_muted {
            "—".to_owned()
        } else {
            format_compact_tokens(k.cache_creation_tokens)
        };
        let r_v = format_compact_tokens(k.cached_input_tokens);
        let has_cache_denom = k.input_tokens + k.cache_creation_tokens + k.cached_input_tokens > 0;
        let hit_pct = if has_cache_denom {
            (k.cache_hit_rate * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let hit_lbl = if has_cache_denom {
            format!("{hit_pct:.1}%")
        } else {
            "—".to_owned()
        };
        (
            t_short, t_exact, c_val, c_sub, sp_val, sp_sub, turns_v, in_v, out_v, w_v, w_muted,
            r_v, hit_pct, hit_lbl,
        )
    } else {
        (
            "—".into(),
            "正在加载…".into(),
            "—".into(),
            "—".into(),
            "—".into(),
            "—".into(),
            "—".into(),
            "—".into(),
            "—".into(),
            "—".into(),
            true,
            "—".into(),
            0.0,
            "—".into(),
        )
    };

    let hero_anchor = row()
        .gap(12.0)
        .center_y()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .child(
            el().size(40.0, 40.0)
                .radius(10.0)
                .center()
                .fill(inner_surface)
                .border(0.5, t.control_border)
                .child(anchor_icon),
        )
        .child(
            col()
                .gap(4.0)
                .min_w(0.0)
                .child(
                    text(format!("{scope_prefix} · {range_sub}真实消耗"))
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate(),
                )
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(
                            text(total_short)
                                .font(TextStyle::new(26.0, 600.0))
                                .color(t.text_primary),
                        )
                        .child(
                            el().px(6.0)
                                .py(2.0)
                                .radius(5.0)
                                .fill(inner_surface)
                                .border(0.5, t.hairline)
                                .child(text(total_exact).font(t.ty_cv_mono_sm).color(t.text_muted)),
                        ),
                ),
        );

    let right_strip = row()
        .px(16.0)
        .py(10.0)
        .gap(16.0)
        .center_y()
        .radius(10.0)
        .fill(inner_surface)
        .border(0.5, t.control_border)
        .child(build_hero_summary_cell(
            "估算费用",
            &cost_val,
            &cost_sub,
            c_output,
            t,
        ))
        .child(el().w(1.0).h(32.0).fill(t.hairline))
        .child(build_hero_summary_cell(
            "平均速率",
            &speed_val,
            &speed_sub,
            t.text_primary,
            t,
        ))
        .child(el().w(1.0).h(32.0).fill(t.hairline))
        .child(build_hero_summary_cell(
            "请求数",
            &turns_val,
            &range_sub,
            t.text_primary,
            t,
        ));

    let hit_track = t.text_muted.alpha(if t.dark { 0.22 } else { 0.16 });
    let hit_bar = build_remaining_quota_bar(
        hit_pct_val as f32,
        None,
        c_output,
        hit_track,
        Color::TRANSPARENT,
        4.0,
    );

    let hit_rate_tile = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .px(12.0)
        .py(10.0)
        .gap(8.0)
        .radius(8.0)
        .fill(inner_surface)
        .border(0.5, t.hairline)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .center_y()
                .gap(6.0)
                .child(
                    text("缓存命中率")
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    text(hit_pct_label)
                        .font(t.ty_cv_mono_sm)
                        .color(if hit_pct_val > 0.0 {
                            c_output
                        } else {
                            t.text_muted
                        }),
                ),
        )
        .child(hit_bar);

    let breakdown_row = row()
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .child(build_hero_channel_tile(
            "新增输入",
            &input_val,
            c_input,
            false,
            inner_surface,
            t,
        ))
        .child(build_hero_channel_tile(
            "输出",
            &output_val,
            c_output,
            false,
            inner_surface,
            t,
        ))
        .child(build_hero_channel_tile(
            "缓存写入",
            &write_val,
            c_write,
            write_muted,
            inner_surface,
            t,
        ))
        .child(build_hero_channel_tile(
            "缓存命中",
            &read_val,
            c_read,
            false,
            inner_surface,
            t,
        ))
        .child(hit_rate_tile);

    col()
        .key("usage-hero-kpi-strip")
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(16.0)
        .gap(14.0)
        .radius(12.0)
        .fill(t.field_bg)
        .border(0.5, t.control_border)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(16.0)
                .center_y()
                .child(hero_anchor)
                .child(right_strip),
        )
        .child(breakdown_row)
}

fn build_hero_summary_cell(
    label: &str,
    value: &str,
    sub: &str,
    value_color: Color,
    t: &PigcodeTheme,
) -> El {
    col()
        .gap(2.0)
        .min_w(72.0)
        .child(text(label).font(t.ty_small).color(t.text_muted))
        .child(text(value).font(t.ty_ui_semibold).color(value_color))
        .child(text(sub).font(t.ty_small).color(t.text_muted).truncate())
}

fn build_hero_channel_tile(
    label: &str,
    value: &str,
    dot_color: Color,
    muted: bool,
    surface: Color,
    t: &PigcodeTheme,
) -> El {
    col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .px(12.0)
        .py(10.0)
        .gap(4.0)
        .radius(8.0)
        .fill(surface)
        .border(0.5, t.hairline)
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color))
                .child(
                    text(label)
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .truncate(),
                ),
        )
        .child(
            text(value)
                .font(t.ty_ui_semibold)
                .color(if muted { t.text_muted } else { t.text_primary })
                .truncate(),
        )
}

// ============================================================================
// 4. Smooth 4-Channel Area / Line Trend Chart (`Token 构成 | 费用 | 请求数`)
// ============================================================================

fn build_trend_chart_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let mut metric_toggle = segmented_track("usage-metric-tabs", t);
    for (slug, lbl, metric) in [
        ("tokens", "Token 构成", UsageChartMetric::Tokens),
        ("cost", "费用", UsageChartMetric::Cost),
        ("turns", "请求数", UsageChartMetric::Turns),
    ] {
        let active = state.usage.chart_metric == metric;
        metric_toggle = metric_toggle.child(build_segmented_item(
            format!("usage-metric-{slug}"),
            lbl,
            active,
            t,
            move |s| {
                s.usage.chart_metric = metric;
            },
        ));
    }

    let range_sub = active_range_button_label(state);
    let header = row()
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .center_y()
        .child(
            row()
                .gap(8.0)
                .center_y()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .child(text("消耗趋势").font(t.ty_ui_medium).color(t.text_primary))
                .child(text(range_sub).font(t.ty_small).color(t.text_muted)),
        )
        .child(metric_toggle);

    let chart_body = match state.usage.summary.as_ref() {
        Some(s) if !s.buckets.is_empty() => build_smooth_area_chart(state, s, t),
        _ => el().w_full().h(180.0).center().child(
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
        .px(16.0)
        .py(16.0)
        .gap(12.0)
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .child(header)
        .child(chart_body)
}

/// Evaluates a Fritsch-Carlson monotone cubic spline through `pts` (`x` strictly increasing),
/// clamping `y` inside `[min_y, max_y]` so curves stay organic without ever dipping below zero.
fn sample_monotone_curve(
    pts: &[[f32; 2]],
    min_y: f32,
    max_y: f32,
    steps_per_seg: usize,
) -> Vec<[f32; 2]> {
    let n = pts.len();
    if n < 2 {
        return pts.to_vec();
    }
    let mut slopes = vec![0.0_f32; n - 1];
    for i in 0..(n - 1) {
        let dx = (pts[i + 1][0] - pts[i][0]).max(1e-4);
        slopes[i] = (pts[i + 1][1] - pts[i][1]) / dx;
    }
    let mut tangents = vec![0.0_f32; n];
    tangents[0] = slopes[0];
    tangents[n - 1] = slopes[n - 2];
    for i in 1..(n - 1) {
        if slopes[i - 1] * slopes[i] <= 0.0 {
            tangents[i] = 0.0;
        } else {
            tangents[i] = 0.5 * (slopes[i - 1] + slopes[i]);
        }
    }
    for i in 0..(n - 1) {
        let m = slopes[i];
        if m.abs() < 1e-6 {
            tangents[i] = 0.0;
            tangents[i + 1] = 0.0;
        } else {
            let alpha = tangents[i] / m;
            let beta = tangents[i + 1] / m;
            let s2 = alpha * alpha + beta * beta;
            if s2 > 9.0 {
                let tau = 3.0 / s2.sqrt();
                tangents[i] = tau * alpha * m;
                tangents[i + 1] = tau * beta * m;
            }
        }
    }

    let mut out = Vec::with_capacity((n - 1) * steps_per_seg + 1);
    for i in 0..(n - 1) {
        let [x0, y0] = pts[i];
        let [x1, y1] = pts[i + 1];
        let h = x1 - x0;
        let m0 = tangents[i];
        let m1 = tangents[i + 1];
        for step in 0..steps_per_seg {
            let u = step as f32 / steps_per_seg as f32;
            let u2 = u * u;
            let u3 = u2 * u;
            let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
            let h10 = u3 - 2.0 * u2 + u;
            let h01 = -2.0 * u3 + 3.0 * u2;
            let h11 = u3 - u2;
            let x = x0 + h * u;
            let y = (h00 * y0 + h10 * h * m0 + h01 * y1 + h11 * h * m1).clamp(min_y, max_y);
            out.push([x, y]);
        }
    }
    out.push([pts[n - 1][0], pts[n - 1][1].clamp(min_y, max_y)]);
    out
}

/// Rounds a positive chart peak up to a clean human-readable axis ceiling
/// so top and mid (50%) Y-axis ticks stay free of awkward decimals (e.g. `6.00M / 3.00M`).
fn nice_chart_ceiling(raw_max: f64) -> f64 {
    if raw_max <= 0.0 || !raw_max.is_finite() {
        return 0.0;
    }
    let target = raw_max * 1.08;
    let exp = target.log10().floor();
    let mag = 10.0_f64.powf(exp);
    let norm = target / mag;
    let nice = if norm <= 1.0 {
        1.0
    } else if norm <= 1.2 {
        1.2
    } else if norm <= 1.5 {
        1.5
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 2.5 {
        2.5
    } else if norm <= 3.0 {
        3.0
    } else if norm <= 4.0 {
        4.0
    } else if norm <= 5.0 {
        5.0
    } else if norm <= 6.0 {
        6.0
    } else if norm <= 8.0 {
        8.0
    } else {
        10.0
    };
    nice * mag
}

fn build_smooth_area_chart(
    state: &DesktopState,
    summary: &UsageSummaryResult,
    t: &PigcodeTheme,
) -> El {
    let metric = state.usage.chart_metric;
    let buckets = &summary.buckets;
    let hovered = state.usage.hovered_bucket.filter(|&i| i < buckets.len());
    let (c_input, c_output, c_write, c_read) = usage_channel_colors(t.dark);

    // Check whether buckets carry 4-channel token detail (fall back to total_tokens if legacy).
    let has_channel_detail = buckets.iter().any(|b| {
        b.input_tokens > 0
            || b.output_tokens > 0
            || b.cached_input_tokens > 0
            || b.cache_creation_tokens > 0
    });

    // Build series list ordered back-to-front (largest background curve first, crisp foreground curves on top).
    let series: Vec<(&'static str, Color, Vec<f64>)> = match metric {
        UsageChartMetric::Tokens if has_channel_detail => vec![
            (
                "缓存命中",
                c_read,
                buckets
                    .iter()
                    .map(|b| b.cached_input_tokens as f64)
                    .collect(),
            ),
            (
                "新增输入",
                c_input,
                buckets.iter().map(|b| b.input_tokens as f64).collect(),
            ),
            (
                "缓存写入",
                c_write,
                buckets
                    .iter()
                    .map(|b| b.cache_creation_tokens as f64)
                    .collect(),
            ),
            (
                "输出",
                c_output,
                buckets.iter().map(|b| b.output_tokens as f64).collect(),
            ),
        ],
        UsageChartMetric::Tokens => vec![(
            "总 Token",
            c_input,
            buckets.iter().map(|b| b.total_tokens as f64).collect(),
        )],
        UsageChartMetric::Cost => vec![(
            "估算费用",
            c_output,
            buckets.iter().map(|b| b.cost_usd).collect(),
        )],
        UsageChartMetric::Turns => vec![(
            "请求次数",
            c_input,
            buckets.iter().map(|b| b.turns as f64).collect(),
        )],
    };

    let raw_max = series
        .iter()
        .flat_map(|(_, _, vals)| vals.iter().copied())
        .fold(0.0_f64, f64::max);
    let max_val = nice_chart_ceiling(raw_max);

    let format_axis_val = |v: f64| -> String {
        if v <= 0.0 {
            return "0".to_owned();
        }
        match metric {
            UsageChartMetric::Tokens => format_compact_tokens(v.round() as u64),
            UsageChartMetric::Cost => format_cost_usd(v),
            UsageChartMetric::Turns => format!("{}", v.round() as u64),
        }
    };

    // Legend bar (rest) or live per-bucket breakdown (hover)
    let readout_row = if let Some(idx) = hovered {
        let b = &buckets[idx];
        let mut r = row().w_full().h(22.0).gap(12.0).center_y().child(
            text(b.label.clone())
                .font(t.ty_cv_mono_sm)
                .color(t.text_primary),
        );
        match metric {
            UsageChartMetric::Tokens if has_channel_detail => {
                for (lbl, col_c, val) in [
                    ("输入", c_input, b.input_tokens),
                    ("输出", c_output, b.output_tokens),
                    ("缓写", c_write, b.cache_creation_tokens),
                    ("命中", c_read, b.cached_input_tokens),
                ] {
                    r = r.child(
                        row()
                            .gap(4.0)
                            .center_y()
                            .child(el().size(7.0, 2.5).radius(1.25).fill(col_c))
                            .child(
                                text(format!("{lbl} {}", format_compact_tokens(val)))
                                    .font(t.ty_cv_mono_sm)
                                    .color(t.text_secondary),
                            ),
                    );
                }
                r = r.child(el().grow(1.0)).child(
                    text(format!(
                        "合计 {} · {}",
                        format_compact_tokens(b.total_tokens),
                        format_cost_usd(b.cost_usd)
                    ))
                    .font(t.ty_cv_mono_sm)
                    .color(t.text_muted),
                );
            }
            _ => {
                r = r.child(
                    text(format!(
                        "{} · {} · {} 次",
                        format_compact_tokens(b.total_tokens),
                        format_cost_usd(b.cost_usd),
                        b.turns
                    ))
                    .font(t.ty_cv_mono_sm)
                    .color(t.text_secondary),
                );
            }
        }
        r
    } else {
        let mut legend = row().gap(14.0).center_y().grow(1.0).shrink().min_w(0.0);
        for (lbl, col_c, _) in &series {
            legend = legend.child(
                row()
                    .gap(5.0)
                    .center_y()
                    .child(el().w(10.0).h(2.5).radius(1.25).fill(*col_c))
                    .child(text(*lbl).font(t.ty_small).color(t.text_secondary)),
            );
        }
        let peak_label = if raw_max > 0.0 {
            format!("峰值 {}", format_axis_val(raw_max))
        } else {
            "暂无消耗".to_owned()
        };
        row()
            .w_full()
            .h(22.0)
            .gap(10.0)
            .center_y()
            .child(legend)
            .child(text(peak_label).font(t.ty_cv_mono_sm).color(t.text_muted))
    };

    // Clone owned series vectors for vector canvas closure
    let canvas_series: Vec<(Color, Vec<f64>)> = series
        .iter()
        .map(|(_, col_c, vals)| (*col_c, vals.clone()))
        .collect();
    let grid_color = t.hairline.alpha(if t.dark { 0.85 } else { 0.75 });
    let guide_color = t.text_muted.alpha(0.35);
    let halo_color = t.content_bg;
    let dark_mode = t.dark;
    let chart_h = 188.0_f32;
    let n_pts = buckets.len().max(1);

    let area_canvas = canvas_with(move |size, _scale| {
        let w = size[0].max(1.0);
        let h = size[1].max(1.0);
        let top_pad = 8.0_f32;
        let bottom_pad = 6.0_f32;
        let left_pad = 8.0_f32;
        let right_pad = 8.0_f32;
        let plot_w = (w - left_pad - right_pad).max(1.0);
        let plot_h = (h - top_pad - bottom_pad).max(1.0);
        let base_y = top_pad + plot_h;
        let mut shape = Shape::new();

        // Subtle horizontal hairline grid (0%, 50%, 100%)
        for frac in [0.0_f32, 0.5, 1.0] {
            let y = top_pad + plot_h * (1.0 - frac);
            shape = shape.rect([0.0, y, w, 0.5], grid_color);
        }

        let x_for = |idx: usize| -> f32 {
            if n_pts <= 1 {
                left_pad + plot_w * 0.5
            } else {
                left_pad + (idx as f32 / (n_pts - 1) as f32) * plot_w
            }
        };

        // Vertical hover hairline guide
        if let Some(h_idx) = hovered {
            let hx = x_for(h_idx);
            shape = shape.rect([hx - 0.5, top_pad, 1.0, plot_h], guide_color);
        }

        if max_val > 0.0 {
            let area_alpha = if dark_mode { 0.14 } else { 0.10 };
            for (color, vals) in &canvas_series {
                if !vals.iter().any(|&v| v > 0.0) {
                    continue;
                }
                let pts: Vec<[f32; 2]> = vals
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| {
                        let frac = (v / max_val).clamp(0.0, 1.0) as f32;
                        [x_for(i), base_y - frac * plot_h]
                    })
                    .collect();

                if pts.len() >= 2 {
                    let curve = sample_monotone_curve(&pts, top_pad, base_y, 12);
                    let mut poly = Vec::with_capacity(curve.len() + 2);
                    poly.push([curve[0][0], base_y]);
                    poly.extend_from_slice(&curve);
                    poly.push([curve[curve.len() - 1][0], base_y]);
                    shape = shape.fill(poly, color.alpha(area_alpha));
                    shape = shape.stroke_with(curve, false, 2.0, LineCap::Round, *color);
                }

                // Draw crisp point nodes on sparse series (<= 10 buckets) and on hovered index
                for (i, &[px, py]) in pts.iter().enumerate() {
                    let is_hov = hovered == Some(i);
                    if is_hov {
                        shape = shape.rounded_rect([px - 4.5, py - 4.5, 9.0, 9.0], 4.5, halo_color);
                        shape = shape.rounded_rect([px - 3.0, py - 3.0, 6.0, 6.0], 3.0, *color);
                    } else if n_pts <= 10 && vals[i] > 0.0 {
                        shape = shape.rounded_rect([px - 2.5, py - 2.5, 5.0, 5.0], 2.5, halo_color);
                        shape = shape.rounded_rect([px - 1.75, py - 1.75, 3.5, 3.5], 1.75, *color);
                    }
                }
            }
        }
        shape
    })
    .w_full()
    .h(chart_h)
    .a11y_hidden();

    // Transparent hover-tracking hit columns aligned to each point's Voronoi band
    let mut hit_row = row().key("usage-chart-hit-overlay").px(8.0).pin(
        Some(0.0),
        Some(0.0),
        Some(0.0),
        Some(0.0),
    );
    for idx in 0..buckets.len() {
        let weight = if buckets.len() > 1 && (idx == 0 || idx + 1 == buckets.len()) {
            0.5
        } else {
            1.0
        };
        hit_row = hit_row.child(
            el().key(format!("usage-chart-col-{idx}"))
                .grow(weight)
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
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(chart_h)
        .child(area_canvas)
        .child(hit_row);

    // Quiet left Y-axis column (peak / 50% / 0)
    let y_axis = col()
        .w(48.0)
        .h(chart_h)
        .py(2.0)
        .items_end()
        .child(
            text(format_axis_val(max_val))
                .font(t.ty_cv_mono_sm)
                .color(t.text_muted),
        )
        .child(el().grow(1.0))
        .child(
            text(format_axis_val(max_val * 0.5))
                .font(t.ty_cv_mono_sm)
                .color(t.text_muted),
        )
        .child(el().grow(1.0))
        .child(text("0").font(t.ty_cv_mono_sm).color(t.text_muted));

    let chart_with_y = row()
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .child(y_axis)
        .child(plot_stack);

    // X-axis tick labels aligned directly beneath each point (`0.5 / 1.0 / ... / 0.5` weights)
    let tick_step = if buckets.len() <= 8 {
        1
    } else if buckets.len() <= 16 {
        2
    } else if buckets.len() <= 26 {
        4
    } else {
        5
    };
    let mut axis_labels = row().grow(1.0).shrink().min_w(0.0).h(18.0).px(8.0);
    for (i, b) in buckets.iter().enumerate() {
        let show = i % tick_step == 0 || i + 1 == buckets.len() || hovered == Some(i);
        let lbl = if show { b.label.clone() } else { String::new() };
        let fg = if hovered == Some(i) {
            t.text_primary
        } else {
            t.text_muted
        };
        let is_first = i == 0 && buckets.len() > 1;
        let is_last = i + 1 == buckets.len() && buckets.len() > 1;
        let weight = if is_first || is_last { 0.5 } else { 1.0 };
        let cell = if is_first {
            row().grow(weight).h_full().center_y().justify_start()
        } else if is_last {
            row().grow(weight).h_full().center_y().justify_end()
        } else {
            row().grow(weight).h_full().center()
        };
        axis_labels =
            axis_labels.child(cell.child(text(lbl).font(t.ty_small).color(fg).truncate()));
    }
    let axis_row = row()
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .child(el().w(48.0))
        .child(axis_labels);

    col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(readout_row)
        .child(chart_with_y)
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
    let mut tab_row = segmented_track("usage-detail-tabs", t);
    for (el_key, lbl, tab) in [
        ("usage-tab-logs", "请求明细", UsageDetailTab::RecentLogs),
        ("usage-tab-models", "按模型", UsageDetailTab::ByModel),
        ("usage-tab-instances", "按实例", UsageDetailTab::ByInstance),
    ] {
        let active = state.usage.detail_tab == tab;
        tab_row = tab_row.child(build_segmented_item(el_key, lbl, active, t, move |s| {
            s.usage.detail_tab = tab;
            s.usage.open_dropdown = None;
        }));
    }

    let count_caption =
        state
            .usage
            .summary
            .as_ref()
            .map_or_else(String::new, |s| match state.usage.detail_tab {
                UsageDetailTab::RecentLogs => {
                    format!("共 {} 条", format_int_commas(s.total_log_count))
                }
                UsageDetailTab::ByModel => format!("{} 个模型", s.by_model.len()),
                UsageDetailTab::ByInstance => format!("{} 个实例", s.by_instance.len()),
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

fn build_log_sort_dropdown(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let open = state.usage.open_dropdown == Some(UsageDropdownKind::LogSort);
    let label = log_sort_label(state.usage.sort_by);
    let mut trigger = instant_interactive(
        row()
            .key("usage-log-sort-dd")
            .role("button")
            .label("请求排序方式")
            .h(32.0)
            .px(10.0)
            .radius(8.0)
            .gap(5.0)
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

fn build_agg_sort_dropdown(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let open = state.usage.open_dropdown == Some(UsageDropdownKind::AggSort);
    let label = state.usage.agg_sort_by.label();
    let mut trigger = instant_interactive(
        row()
            .key("usage-agg-sort-dd")
            .role("button")
            .label("汇总排序方式")
            .h(32.0)
            .px(10.0)
            .radius(8.0)
            .gap(5.0)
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
        .child(
            el().w(w_time)
                .child(text("时间").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            el().w(w_inst)
                .child(text("实例").font(t.ty_small).color(t.text_muted)),
        )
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

    let mut list = col()
        .w_full()
        .min_w(0.0)
        .child(header)
        .child(hairline(t.hairline));

    for (idx, entry) in summary.recent_logs.iter().enumerate() {
        let selected = state.usage.selected_log_id.as_deref() == Some(entry.id.as_str());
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

        let (perf_primary, perf_sub) =
            match (entry.output_tps, entry.latency_ms, entry.first_token_ms) {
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
                    .font(t.ty_cv_mono_sm)
                    .color(t.text_primary),
            );
            if !cache_sub.is_empty() {
                c = c.child(
                    text(cache_sub)
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate(),
                );
            }
            c
        };

        let out_col = {
            let mut c = col().w(w_out).items_end().gap(1.0).child(
                text(format_compact_tokens(entry.output_tokens))
                    .font(t.ty_cv_mono_sm)
                    .color(t.text_primary),
            );
            if !out_sub.is_empty() {
                c = c.child(
                    text(out_sub)
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate(),
                );
            }
            c
        };

        let perf_col = {
            let mut c = col().w(w_perf).items_end().gap(1.0).child(
                text(perf_primary).font(t.ty_cv_mono_sm).color(
                    if entry.output_tps.is_some() || entry.latency_ms.is_some() {
                        t.text_primary
                    } else {
                        t.text_muted
                    },
                ),
            );
            if !perf_sub.is_empty() {
                c = c.child(
                    text(perf_sub)
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate(),
                );
            }
            c
        };

        r = r
            .child(
                el().w(w_time).child(
                    text(format_timestamp_short(entry.created_at_ms))
                        .font(t.ty_cv_mono_sm)
                        .color(t.text_secondary)
                        .truncate(),
                ),
            )
            .child(
                row()
                    .w(w_inst)
                    .gap(7.0)
                    .center_y()
                    .child(icons::agent_brand_icon(
                        &entry.provider_kind,
                        Some(&entry.instance_id),
                        &entry.display_name,
                        14.0,
                        t,
                    ))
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
                    .child(text(cost_text).font(t.ty_cv_mono_sm).color(cost_color)),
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
            .child(build_pager_btn(
                "usage-page-first",
                "首页",
                can_prev,
                t,
                |s| {
                    s.set_usage_page(0);
                },
            ))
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
        .child(
            el().w(104.0)
                .child(text("占比").font(t.ty_small).color(t.text_muted)),
        )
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

    let mut list = col()
        .w_full()
        .min_w(0.0)
        .child(header)
        .child(hairline(t.hairline));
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
                el().w(86.0)
                    .justify_end()
                    .child(
                        text(tps_str)
                            .font(t.ty_caption)
                            .color(if m.avg_output_tps.is_some() {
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
                el().w(78.0)
                    .justify_end()
                    .child(
                        text(cost_str)
                            .font(t.ty_caption)
                            .color(if m.cost_usd.is_some() {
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
        .child(
            el().w(116.0)
                .child(text("占比").font(t.ty_small).color(t.text_muted)),
        )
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

    let mut list = col()
        .w_full()
        .min_w(0.0)
        .child(header)
        .child(hairline(t.hairline));
    for (idx, inst) in rows.iter().enumerate() {
        let color = instance_chart_color(&inst.provider_kind, inst.accent_color.as_deref(), t.dark);
        let selected = state.usage.instance_filter.as_deref() == Some(inst.instance_id.as_str());
        let iid = inst.instance_id.clone();

        let hit_str = format!("{:.1}%", inst.cache_hit_rate * 100.0);
        let tps_str = inst
            .avg_output_tps
            .map_or_else(|| "—".to_owned(), format_tps);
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
                el().w(90.0)
                    .justify_end()
                    .child(text(tps_str).font(t.ty_caption).color(
                        if inst.avg_output_tps.is_some() {
                            t.text_primary
                        } else {
                            t.text_muted
                        },
                    )),
            )
            .child(
                el().w(64.0).justify_end().child(
                    text(format_int_commas(inst.turns))
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
            )
            .child(
                el().w(82.0)
                    .justify_end()
                    .child(
                        text(cost_str)
                            .font(t.ty_caption)
                            .color(if inst.cost_usd.is_some() {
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

    row().w(width).gap(8.0).center_y().child(bar).child(
        el().w(38.0).justify_end().child(
            text(format!("{pct:.1}%"))
                .font(t.ty_small)
                .color(t.text_muted),
        ),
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

    let (c_fresh, c_out, c_cwrite, c_cread) = usage_channel_colors(t.dark);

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
                .child(
                    text("Token 构成")
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .grow(1.0),
                )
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
                .child(
                    text("费用拆分")
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .grow(1.0),
                )
                .child(
                    text(
                        log.cost_usd
                            .map_or_else(|| "未定价".to_owned(), format_usd_6),
                    )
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
            cost_section = cost_section.child(build_drawer_kv_row(
                "输入成本",
                &format_usd_6(in_c),
                None,
                t,
            ));
        }
        if let Some(out_c) = log.output_cost_usd {
            cost_section = cost_section.child(build_drawer_kv_row(
                "输出成本",
                &format_usd_6(out_c),
                None,
                t,
            ));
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
            .child(build_drawer_kv_row(
                "总费用",
                &format_usd_6(total_c),
                None,
                t,
            ));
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

fn build_drawer_kv_row(label: &str, value: &str, dot_color: Option<Color>, t: &PigcodeTheme) -> El {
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
// 7. Dedicated「账号额度」Tab — Master-Detail Quota Cockpit + Radial Gauge
// ============================================================================

/// Picks the tightest (lowest remaining %) quota window for an instance.
fn tightest_quota_window(inst: &AgentInstanceOption) -> Option<&AgentUsageWindow> {
    inst.usage_limits.as_ref()?.windows.iter().min_by(|a, b| {
        let ra = (100.0 - a.used_percent).clamp(0.0, 100.0);
        let rb = (100.0 - b.used_percent).clamp(0.0, 100.0);
        ra.total_cmp(&rb)
    })
}

/// Resolves which Agent instance is focused in the「账号额度」Master-Detail cockpit.
fn resolve_selected_quota_instance<'a>(
    state: &DesktopState,
    agents: &'a [AgentInstanceOption],
) -> Option<&'a AgentInstanceOption> {
    if let Some(sel_id) = state.usage.selected_quota_instance_id.as_deref()
        && let Some(found) = agents.iter().find(|a| a.id == sel_id)
    {
        return Some(found);
    }
    if let Some(pin_id) = state.usage_ring_instance_id.as_deref()
        && let Some(found) = agents.iter().find(|a| a.id == pin_id)
    {
        return Some(found);
    }
    agents
        .iter()
        .find(|a| {
            a.usage_limits
                .as_ref()
                .is_some_and(|u| !u.windows.is_empty())
        })
        .or_else(|| agents.first())
}

/// Resolves which quota window is focused in the radial gauge for the active instance.
fn resolve_selected_quota_window<'a>(
    state: &DesktopState,
    windows: &'a [AgentUsageWindow],
) -> Option<&'a AgentUsageWindow> {
    if let Some(wid) = state.usage.selected_quota_window_id.as_deref()
        && let Some(found) = windows.iter().find(|w| w.id == wid)
    {
        return Some(found);
    }
    // Prefer the tightest active window so critical/low limits surface immediately.
    windows
        .iter()
        .min_by(|a, b| {
            let ra = (100.0 - a.used_percent).clamp(0.0, 100.0);
            let rb = (100.0 - b.used_percent).clamp(0.0, 100.0);
            ra.total_cmp(&rb)
        })
        .or_else(|| windows.first())
}

/// Splits a window label like `"Gemini 模型 · 5 小时"` into `(Some("Gemini 模型"), "5 小时")`.
fn split_quota_pool_label(label: &str) -> (Option<&str>, &str) {
    if let Some((pool, suffix)) = label.split_once(" · ") {
        let p = pool.trim();
        let s = suffix.trim();
        if !p.is_empty() && !s.is_empty() {
            return (Some(p), s);
        }
    }
    (None, label.trim())
}

/// Short chip label for the radial gauge's compact window switcher (`5H` / `周` / `月`).
fn short_window_chip_label(win: &AgentUsageWindow) -> String {
    let (_, suffix) = split_quota_pool_label(&win.label);
    if suffix.contains("5 小时")
        || suffix.contains("5h")
        || suffix.contains("5H")
        || win.window_duration_mins == Some(300)
        || win.kind == AgentUsageWindowKind::Session
    {
        return "5H".to_owned();
    }
    if suffix.contains("每周") || suffix.contains("周") || win.kind == AgentUsageWindowKind::Weekly
    {
        return "周".to_owned();
    }
    if suffix.contains("每月") || suffix.contains("月") || win.kind == AgentUsageWindowKind::Monthly
    {
        return "月".to_owned();
    }
    suffix.chars().take(4).collect()
}

struct QuotaWindowPool<'a> {
    pool_name: Option<&'a str>,
    windows: Vec<(&'a AgentUsageWindow, &'a str)>,
}

/// Groups windows by shared `"<Pool> · <Window>"` prefix when 2+ pools exist;
/// otherwise returns a single flat unnamed pool.
fn group_quota_windows(windows: &[AgentUsageWindow]) -> Vec<QuotaWindowPool<'_>> {
    let mut groups: Vec<QuotaWindowPool<'_>> = Vec::new();
    for win in windows {
        let (pool_opt, short_lbl) = split_quota_pool_label(&win.label);
        if let Some(existing) = groups.iter_mut().find(|g| g.pool_name == pool_opt) {
            existing.windows.push((win, short_lbl));
        } else {
            groups.push(QuotaWindowPool {
                pool_name: pool_opt,
                windows: vec![(win, short_lbl)],
            });
        }
    }
    let named_count = groups.iter().filter(|g| g.pool_name.is_some()).count();
    if named_count < 2 {
        return vec![QuotaWindowPool {
            pool_name: None,
            windows: windows.iter().map(|w| (w, w.label.as_str())).collect(),
        }];
    }
    groups
}

/// Compact subtitle for an account row in the left rail (Plan badge or short auth status).
fn quota_account_rail_subtitle(inst: &AgentInstanceOption) -> String {
    if let Some(plan) = inst
        .usage_limits
        .as_ref()
        .and_then(|u| u.plan.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return plan.to_owned();
    }
    inst.auth_summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("已配置")
        .to_owned()
}

/// Evaluates linear pacing delta (`remaining_frac - time_left_frac`) into a subtle status hint.
fn pacing_status_hint(
    remaining_pct: f64,
    pacing: Option<f32>,
    t: &PigcodeTheme,
) -> Option<(&'static str, Color)> {
    let p = pacing? as f64;
    let rem_frac = (remaining_pct / 100.0).clamp(0.0, 1.0);
    let delta = rem_frac - p;
    if delta < -0.15 {
        Some(("消耗偏快", t.warning))
    } else if delta > 0.12 {
        Some(("额度充裕", t.text_muted))
    } else {
        None
    }
}

fn build_quotas_tab_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    let agents = state.usage_host_agents();
    let now_ms = crate::state::now_unix_ms();

    let wrap = col()
        .key("usage-remaining-quota-section")
        .w_full()
        .min_w(0.0)
        .gap(16.0);

    if agents.is_empty() {
        return wrap.child(build_table_empty("当前主机暂无已启用的 Agent 实例", t));
    }

    let selected = resolve_selected_quota_instance(state, &agents).expect("non-empty agents");
    let rail = build_quota_account_rail(state, &agents, &selected.id, t);
    let cockpit = build_quota_account_cockpit(state, selected, now_ms, t);

    wrap.child(
        row()
            .w_full()
            .min_w(0.0)
            .gap(20.0)
            .child(rail)
            .child(cockpit),
    )
}

/// Left Master rail (`w = 248px`): lists all enabled Agent instances with tightest remaining %
/// and a quiet 3.5px mini progress bar for instant fleet-wide scanning.
fn build_quota_account_rail(
    state: &DesktopState,
    agents: &[AgentInstanceOption],
    selected_id: &str,
    t: &PigcodeTheme,
) -> El {
    let inner_surface = if t.dark { t.elevated_bg } else { t.content_bg };
    let track_color = t.text_muted.alpha(if t.dark { 0.22 } else { 0.14 });

    let latest_caption = if state.settings.agent_usage_checking {
        "正在刷新…".to_owned()
    } else if let Some(latest_ms) = agents
        .iter()
        .filter_map(|a| a.usage_limits.as_ref().map(|u| u.checked_at_ms))
        .filter(|&ms| ms > 0)
        .max()
    {
        format!("更新于 {}", format_relative_ms(latest_ms))
    } else {
        format!("{} 个实例", agents.len())
    };

    let mut rail = col()
        .key("usage-quota-account-rail")
        .w(248.0)
        .min_w(220.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .px(4.0)
                .pb(2.0)
                .center_y()
                .child(
                    text("Agent 账号")
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .grow(1.0),
                )
                .child(text(latest_caption).font(t.ty_small).color(t.text_muted)),
        );

    for inst in agents {
        let is_selected = inst.id == selected_id;
        let is_pinned = state.usage_ring_instance_id.as_deref() == Some(inst.id.as_str());
        let tightest = tightest_quota_window(inst);
        let iid = inst.id.clone();

        let (pct_label, pct_color, bar_opt) = if let Some(win) = tightest {
            let rem = (100.0 - win.used_percent).clamp(0.0, 100.0);
            let bar_col = remaining_quota_color(rem, t);
            let txt_col = if rem <= 10.0 {
                t.danger
            } else if rem <= 25.0 {
                t.warning
            } else if is_selected {
                t.text_primary
            } else {
                t.text_secondary
            };
            (
                format_remaining_percent(win.used_percent),
                txt_col,
                Some((rem as f32, bar_col)),
            )
        } else {
            ("—".to_owned(), t.text_muted, None)
        };

        let mut right_meta = row().gap(4.0).center_y();
        if is_pinned {
            right_meta = right_meta.child(icon(&icons::PIN, 10.5).color(t.text_muted));
        }
        right_meta = right_meta.child(text(pct_label).font(t.ty_cv_mono_sm).color(pct_color));

        let icon_tile_bg = if is_selected {
            inner_surface
        } else {
            t.field_bg
        };
        let top_line = row()
            .w_full()
            .min_w(0.0)
            .gap(10.0)
            .center_y()
            .child(
                el().size(28.0, 28.0)
                    .radius(7.0)
                    .center()
                    .fill(icon_tile_bg)
                    .border(0.5, t.hairline)
                    .child(icons::agent_brand_icon(
                        &inst.agent_id,
                        Some(&inst.id),
                        &inst.display_name,
                        15.0,
                        t,
                    )),
            )
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(1.0)
                    .child(
                        text(inst.display_name.clone())
                            .font(t.ty_caption)
                            .color(if is_selected {
                                t.text_primary
                            } else {
                                t.text_secondary
                            })
                            .truncate(),
                    )
                    .child(
                        text(quota_account_rail_subtitle(inst))
                            .font(t.ty_small)
                            .color(t.text_muted)
                            .truncate(),
                    ),
            )
            .child(right_meta);

        let mut card = instant_interactive(
            col()
                .key(format!("usage-quota-account-{}", inst.id))
                .role("tab")
                .label(inst.display_name.clone())
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(9.0)
                .gap(8.0)
                .radius(10.0)
                .fill(if is_selected {
                    if t.dark { t.elevated_bg } else { t.field_bg }
                } else {
                    Color::TRANSPARENT
                })
                .cursor(t.interactive_cursor())
                .on_press(move |s: &mut DesktopState| s.select_quota_instance(iid.clone())),
        );
        if is_selected {
            card = card.border(0.5, t.control_border);
        } else {
            card = card.hover(t.hover).press(t.selected);
        }
        card = card.child(top_line);
        if let Some((rem_f32, bar_col)) = bar_opt {
            card = card.child(build_remaining_quota_bar(
                rem_f32,
                None,
                bar_col,
                track_color,
                Color::TRANSPARENT,
                3.5,
            ));
        }

        rail = rail.child(card);
    }

    rail
}

/// Right Detail Cockpit for the selected Agent instance:
/// 1. Account header card (brand anchor, plan/auth, 7D stat, pin-to-ring, analytics drilldown)
/// 2. Dual-column quota core (32-tick vector radial gauge + grouped model quota pools)
/// 3. Bottom local consumption & model ranking card (clickable model drilldown)
fn build_quota_account_cockpit(
    state: &DesktopState,
    inst: &AgentInstanceOption,
    now_ms: i64,
    t: &PigcodeTheme,
) -> El {
    let header_card = build_quota_account_header_card(state, inst, t);
    let windows = inst
        .usage_limits
        .as_ref()
        .map(|u| u.windows.as_slice())
        .unwrap_or(&[]);

    let middle_section = if windows.is_empty() {
        build_quota_unavailable_card(inst, t)
    } else {
        let focused = resolve_selected_quota_window(state, windows).expect("non-empty windows");
        let pools = group_quota_windows(windows);
        let gauge_card = build_quota_gauge_card(inst, focused, &pools, now_ms, t);
        let pools_card = build_quota_pools_card(inst, focused, &pools, now_ms, t);
        row()
            .w_full()
            .min_w(0.0)
            .gap(16.0)
            .child(gauge_card)
            .child(pools_card)
    };

    let local_card = build_quota_local_usage_card(state, inst, t);

    col()
        .key("usage-quota-cockpit")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(16.0)
        .child(header_card)
        .child(middle_section)
        .child(local_card)
}

fn build_quota_account_header_card(
    state: &DesktopState,
    inst: &AgentInstanceOption,
    t: &PigcodeTheme,
) -> El {
    let inner_surface = if t.dark { t.elevated_bg } else { t.content_bg };
    let pinned = state.usage_ring_instance_id.as_deref() == Some(inst.id.as_str());
    let iid_pin = inst.id.clone();
    let iid_analytics = inst.id.clone();

    let plan_label = inst
        .usage_limits
        .as_ref()
        .and_then(|u| u.plan.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let auth_caption = inst
        .auth_summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("已配置");

    let checked_str = inst
        .usage_limits
        .as_ref()
        .map(|u| u.checked_at_ms)
        .filter(|&ms| ms > 0)
        .map(|ms| format!(" · 最近检查：{}", format_relative_ms(ms)))
        .unwrap_or_default();

    let mut title_row = row().gap(8.0).center_y().child(
        text(inst.display_name.clone())
            .font(TextStyle::new(17.0, 600.0))
            .color(t.text_primary)
            .truncate(),
    );
    if let Some(plan) = plan_label {
        title_row = title_row.child(quiet_badge(plan, t.text_secondary, t));
    }

    let left_identity = row()
        .gap(12.0)
        .center_y()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .child(
            el().size(40.0, 40.0)
                .radius(10.0)
                .center()
                .fill(inner_surface)
                .border(0.5, t.control_border)
                .child(icons::agent_brand_icon(
                    &inst.agent_id,
                    Some(&inst.id),
                    &inst.display_name,
                    20.0,
                    t,
                )),
        )
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(title_row)
                .child(
                    text(format!("{auth_caption}{checked_str}"))
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate(),
                ),
        );

    let mut pin_btn = instant_interactive(
        row()
            .key(format!("usage-pin-ring-{}", inst.id))
            .role("button")
            .label(if pinned {
                "取消固定圆环"
            } else {
                "固定到圆环"
            })
            .h(30.0)
            .px(10.0)
            .radius(8.0)
            .gap(5.0)
            .center_y()
            .fill(if pinned { t.selected } else { inner_surface })
            .border(0.5, t.control_border)
            .cursor(t.interactive_cursor())
            .on_press(move |s: &mut DesktopState| {
                let next = if s.usage_ring_instance_id.as_deref() == Some(iid_pin.as_str()) {
                    None
                } else {
                    Some(iid_pin.clone())
                };
                s.set_usage_ring_instance(next);
            }),
    );
    if !pinned {
        pin_btn = pin_btn.hover(t.hover).press(t.selected);
    }
    pin_btn = pin_btn
        .child(icon(&icons::PIN, 12.0).color(if pinned { t.text_primary } else { t.text_muted }))
        .child(
            text(if pinned {
                "圆环已固定"
            } else {
                "固定到圆环"
            })
            .font(t.ty_small)
            .color(if pinned {
                t.text_primary
            } else {
                t.text_secondary
            }),
        );

    let analytics_btn = instant_interactive(
        row()
            .key("usage-quota-open-analytics")
            .role("button")
            .label("前往该实例用量分析")
            .h(30.0)
            .px(10.0)
            .radius(8.0)
            .gap(4.0)
            .center_y()
            .fill(inner_surface)
            .border(0.5, t.control_border)
            .hover(t.hover)
            .press(t.selected)
            .cursor(t.interactive_cursor())
            .on_press(move |s: &mut DesktopState| {
                s.open_usage_analytics_for_instance(iid_analytics.clone(), None);
            }),
    )
    .child(text("用量分析").font(t.ty_small).color(t.text_primary))
    .child(icon(&icons::CHEVRON_RIGHT, 11.5).color(t.text_muted));

    let mut right_actions = row().gap(8.0).center_y();
    if let Some(local) = state.usage_instance_local_usage(&inst.id)
        && local.week_tokens > 0
    {
        right_actions = right_actions
            .child(
                col()
                    .items_end()
                    .gap(1.0)
                    .child(
                        text(format_compact_tokens(local.week_tokens))
                            .font(t.ty_cv_mono_sm)
                            .color(t.text_primary),
                    )
                    .child(
                        text(format!("7D · {} 次", format_int_commas(local.week_turns)))
                            .font(t.ty_small)
                            .color(t.text_muted),
                    ),
            )
            .child(el().w(1.0).h(24.0).fill(t.hairline));
    }
    right_actions = right_actions.child(pin_btn).child(analytics_btn);

    row()
        .key("usage-quota-header-card")
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(14.0)
        .gap(16.0)
        .center_y()
        .radius(12.0)
        .fill(t.field_bg)
        .border(0.5, t.control_border)
        .child(left_identity)
        .child(right_actions)
}

/// Left cockpit card: VibeBar-inspired 32-tick vector semi-circular radial quota gauge
/// with window quick-switcher, reset countdown capsule, and optional multi-pool glance strip.
fn build_quota_gauge_card(
    inst: &AgentInstanceOption,
    focused: &AgentUsageWindow,
    pools: &[QuotaWindowPool<'_>],
    now_ms: i64,
    t: &PigcodeTheme,
) -> El {
    let inner_surface = if t.dark { t.elevated_bg } else { t.content_bg };
    let remaining = (100.0 - focused.used_percent).clamp(0.0, 100.0);
    let bar_color = remaining_quota_color(remaining, t);
    let pct_color = if remaining <= 10.0 {
        t.danger
    } else if remaining <= 25.0 {
        t.warning
    } else {
        t.text_primary
    };
    let pacing = compute_pacing_fraction(focused, now_ms);
    let rem_str = format_remaining_percent(focused.used_percent);
    let countdown = focused
        .resets_at_ms
        .and_then(|ms| format_reset_countdown(ms, now_ms));

    // Sibling windows belonging to the currently focused pool for the compact `[ 5H | 周 ]` toggle.
    let active_pool = pools
        .iter()
        .find(|p| p.windows.iter().any(|(w, _)| w.id == focused.id))
        .unwrap_or(&pools[0]);

    let mut header = row().w_full().min_w(0.0).center_y().gap(8.0).child(
        text("核心额度")
            .font(t.ty_caption)
            .color(t.text_primary)
            .grow(1.0),
    );

    if active_pool.windows.len() > 1 {
        let mut switcher = row()
            .key("usage-quota-gauge-switcher")
            .h(26.0)
            .padding(2.0)
            .gap(2.0)
            .center_y()
            .radius(8.0)
            .fill(inner_surface)
            .border(0.5, t.hairline);
        for (win, _) in &active_pool.windows {
            let is_active = win.id == focused.id;
            let wid = win.id.clone();
            let chip_lbl = short_window_chip_label(win);
            let mut btn = instant_interactive(
                el().key(format!("usage-quota-gauge-tab-{}", win.id))
                    .role("tab")
                    .label(win.label.clone())
                    .h(22.0)
                    .px(8.0)
                    .radius(6.0)
                    .center()
                    .fill(if is_active {
                        t.selected
                    } else {
                        Color::TRANSPARENT
                    })
                    .cursor(t.interactive_cursor())
                    .on_press(move |s: &mut DesktopState| s.select_quota_window(wid.clone())),
            );
            if !is_active {
                btn = btn.hover(t.hover).press(t.selected);
            }
            btn = btn.child(text(chip_lbl).font(t.ty_small).color(if is_active {
                t.text_primary
            } else {
                t.text_muted
            }));
            switcher = switcher.child(btn);
        }
        header = header.child(switcher);
    }

    let gauge_visual = build_radial_quota_gauge(
        remaining as f32,
        pacing,
        bar_color,
        pct_color,
        &rem_str,
        &focused.label,
        t,
    );

    let reset_pill = row()
        .h(28.0)
        .px(11.0)
        .radius(14.0)
        .gap(6.0)
        .center_y()
        .fill(inner_surface)
        .border(0.5, t.hairline)
        .child(icon(&icons::CLOCK, 12.0).color(t.text_muted))
        .child(
            text(
                countdown
                    .clone()
                    .unwrap_or_else(|| "当前周期满额可用".to_owned()),
            )
            .font(t.ty_small)
            .color(t.text_secondary)
            .truncate(),
        );

    let mut card = col()
        .key(format!("usage-quota-gauge-{}", inst.id))
        .w(288.0)
        .min_w(264.0)
        .padding(16.0)
        .gap(12.0)
        .radius(12.0)
        .fill(t.field_bg)
        .border(0.5, t.control_border)
        .child(header)
        .child(el().grow(1.0))
        .child(gauge_visual)
        .child(row().w_full().justify_center().child(reset_pill))
        .child(el().grow(1.0));

    // When an account exposes multiple model pools (e.g. Antigravity), add a quiet clickable
    // pool-glance summary footer right underneath the gauge.
    if pools.len() > 1 {
        let mut glance = col()
            .w_full()
            .min_w(0.0)
            .padding(10.0)
            .gap(6.0)
            .radius(9.0)
            .fill(inner_surface)
            .border(0.5, t.hairline);

        for pool in pools {
            let pool_active = pool.windows.iter().any(|(w, _)| w.id == focused.id);
            let first_wid = pool.windows[0].0.id.clone();
            let pool_title = pool
                .pool_name
                .unwrap_or("默认池")
                .trim_end_matches(" 模型")
                .trim_end_matches("模型")
                .trim();

            let mut stats_row = row().gap(8.0).center_y();
            for (w, _) in &pool.windows {
                let r = (100.0 - w.used_percent).clamp(0.0, 100.0);
                let col_c = if r <= 10.0 {
                    t.danger
                } else if r <= 25.0 {
                    t.warning
                } else {
                    t.text_secondary
                };
                stats_row = stats_row.child(
                    text(format!(
                        "{} {}",
                        short_window_chip_label(w),
                        format_remaining_percent(w.used_percent)
                    ))
                    .font(t.ty_cv_mono_sm)
                    .color(col_c),
                );
            }

            let mut row_el = instant_interactive(
                row()
                    .w_full()
                    .min_w(0.0)
                    .px(6.0)
                    .py(4.0)
                    .radius(6.0)
                    .gap(8.0)
                    .center_y()
                    .fill(if pool_active {
                        t.selected
                    } else {
                        Color::TRANSPARENT
                    })
                    .cursor(t.interactive_cursor())
                    .on_press(move |s: &mut DesktopState| {
                        s.select_quota_window(first_wid.clone());
                    }),
            );
            if !pool_active {
                row_el = row_el.hover(t.hover).press(t.selected);
            }
            row_el = row_el
                .child(
                    text(pool_title)
                        .font(t.ty_small)
                        .color(if pool_active {
                            t.text_primary
                        } else {
                            t.text_secondary
                        })
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(stats_row);
            glance = glance.child(row_el);
        }
        card = card.child(glance);
    }

    card
}

/// 32-tick vector semi-circular radial gauge (`rune::canvas_with`) with centered remaining readout.
fn build_radial_quota_gauge(
    remaining_pct: f32,
    pacing_frac: Option<f32>,
    active_color: Color,
    pct_text_color: Color,
    rem_str: &str,
    window_label: &str,
    t: &PigcodeTheme,
) -> El {
    let clamped = remaining_pct.clamp(0.0, 100.0);
    let inactive_color = t.text_muted.alpha(if t.dark { 0.22 } else { 0.16 });
    let pacing_dot_color = t.text_primary.alpha(if t.dark { 0.65 } else { 0.50 });

    let arc = canvas_with(move |size, _scale| {
        let w = size[0].max(1.0);
        let h = size[1].max(1.0);
        let cx = w * 0.5;
        let cy = h - 10.0;
        let r_out = (w * 0.44).min(cy - 10.0).max(36.0);
        let r_in = (r_out - 20.0).max(20.0);
        let tick_count: usize = 31;
        let filled_ticks = if clamped <= 0.0 {
            0
        } else {
            ((clamped / 100.0) * tick_count as f32).round().max(1.0) as usize
        };

        let mut shape = Shape::new();
        for i in 0..tick_count {
            let frac = i as f32 / (tick_count - 1) as f32;
            let theta = std::f32::consts::PI + frac * std::f32::consts::PI;
            let cos_t = theta.cos();
            let sin_t = theta.sin();
            let p_in = [cx + r_in * cos_t, cy + r_in * sin_t];
            let p_out = [cx + r_out * cos_t, cy + r_out * sin_t];
            let color = if i < filled_ticks {
                active_color
            } else {
                inactive_color
            };
            shape = shape.stroke_with(vec![p_in, p_out], false, 3.6, LineCap::Round, color);
        }

        // Optional linear pacing marker perched cleanly outside the radial arch
        if let Some(p) = pacing_frac {
            let theta = std::f32::consts::PI + p.clamp(0.02, 0.98) * std::f32::consts::PI;
            let r_dot = r_out + 6.5;
            let dx = cx + r_dot * theta.cos();
            let dy = cy + r_dot * theta.sin();
            shape = shape.rounded_rect([dx - 2.25, dy - 2.25, 4.5, 4.5], 2.25, pacing_dot_color);
        }

        shape
    })
    .w_full()
    .h(144.0)
    .a11y_hidden();

    let center_readout = col()
        .pin(Some(16.0), None, Some(16.0), Some(6.0))
        .items_center()
        .gap(3.0)
        .child(
            row()
                .gap(4.0)
                .items_end()
                .child(
                    text(rem_str)
                        .font(TextStyle::new(28.0, 600.0))
                        .color(pct_text_color),
                )
                .child(
                    el().pb(4.0)
                        .child(text("剩余").font(t.ty_small).color(t.text_muted)),
                ),
        )
        .child(
            text(window_label)
                .font(t.ty_small)
                .color(t.text_muted)
                .truncate(),
        );

    el().w_full().h(144.0).child(arc).child(center_readout)
}

/// Right cockpit card: grouped quota pools / windows with hatched progress tracks,
/// linear pacing ticks, used %, and reset countdowns. Clicking any row focuses it in the gauge.
fn build_quota_pools_card(
    inst: &AgentInstanceOption,
    focused: &AgentUsageWindow,
    pools: &[QuotaWindowPool<'_>],
    now_ms: i64,
    t: &PigcodeTheme,
) -> El {
    let inner_surface = if t.dark { t.elevated_bg } else { t.content_bg };
    let track_color = t.text_muted.alpha(if t.dark { 0.16 } else { 0.10 });
    let hatch_color = t.text_muted.alpha(if t.dark { 0.20 } else { 0.14 });
    let tick_color = t.text_primary.alpha(if t.dark { 0.65 } else { 0.50 });
    let is_grouped = pools.len() > 1;

    let title_str = if is_grouped {
        "模型额度池"
    } else {
        "配额窗口"
    };

    let mut header = row()
        .w_full()
        .min_w(0.0)
        .center_y()
        .gap(8.0)
        .child(text(title_str).font(t.ty_caption).color(t.text_primary));
    if is_grouped {
        header = header.child(quiet_badge(
            format!("{} 个池", pools.len()),
            t.text_secondary,
            t,
        ));
    }
    header = header.child(el().grow(1.0)).child(
        text("点击窗口可切换左侧表盘 · 竖线为时间进度")
            .font(t.ty_small)
            .color(t.text_muted)
            .truncate(),
    );

    let mut card = col()
        .key(format!("usage-quota-pools-{}", inst.id))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .padding(16.0)
        .gap(12.0)
        .radius(12.0)
        .fill(t.field_bg)
        .border(0.5, t.control_border)
        .child(header);

    for pool in pools {
        let mut group_box = col()
            .w_full()
            .min_w(0.0)
            .padding(12.0)
            .gap(10.0)
            .radius(9.0)
            .fill(inner_surface)
            .border(0.5, t.hairline);

        if let Some(pname) = pool.pool_name {
            group_box = group_box
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(8.0)
                        .child(
                            text(pname)
                                .font(t.ty_caption)
                                .color(t.text_primary)
                                .grow(1.0),
                        )
                        .child(
                            text(format!("{} 个窗口", pool.windows.len()))
                                .font(t.ty_small)
                                .color(t.text_muted),
                        ),
                )
                .child(hairline(t.hairline));
        }

        for (w_idx, (win, short_lbl)) in pool.windows.iter().enumerate() {
            let is_focused = win.id == focused.id;
            let remaining = (100.0 - win.used_percent).clamp(0.0, 100.0);
            let used = win.used_percent.clamp(0.0, 100.0);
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
            let pacing_hint = pacing_status_hint(remaining, pacing, t);
            let wid = win.id.clone();

            let mut left_title = row().gap(6.0).center_y().grow(1.0).shrink().min_w(0.0);
            if is_focused {
                left_title = left_title.child(el().size(5.0, 5.0).radius(2.5).fill(bar_color));
            }
            left_title = left_title.child(
                text(*short_lbl)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate(),
            );

            let mut sub_left = row()
                .gap(8.0)
                .center_y()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .child(
                    text(format!("已用 {used:.1}%"))
                        .font(t.ty_small)
                        .color(t.text_muted),
                );
            if let Some((hint_lbl, hint_col)) = pacing_hint {
                sub_left = sub_left
                    .child(text("·").font(t.ty_small).color(t.text_muted))
                    .child(text(hint_lbl).font(t.ty_small).color(hint_col));
            }

            let mut win_row = instant_interactive(
                col()
                    .key(format!("usage-win-{}-{}", inst.id, win.id))
                    .role("button")
                    .label(win.label.clone())
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(7.0)
                    .gap(6.0)
                    .radius(7.0)
                    .fill(if is_focused {
                        t.selected
                    } else {
                        Color::TRANSPARENT
                    })
                    .cursor(t.interactive_cursor())
                    .on_press(move |s: &mut DesktopState| s.select_quota_window(wid.clone())),
            );
            if !is_focused {
                win_row = win_row.hover(t.hover).press(t.selected);
            }
            win_row = win_row
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .gap(12.0)
                        .center_y()
                        .child(left_title)
                        .child(
                            text(format!("剩余 {rem_str}"))
                                .font(t.ty_cv_mono_sm)
                                .color(pct_color),
                        ),
                )
                .child(build_quota_pool_bar(
                    remaining as f32,
                    pacing,
                    bar_color,
                    track_color,
                    hatch_color,
                    tick_color,
                    8.0,
                ))
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .gap(8.0)
                        .center_y()
                        .child(sub_left)
                        .child(
                            text(countdown.unwrap_or_else(|| "满额可用".to_owned()))
                                .font(t.ty_small)
                                .color(t.text_muted),
                        ),
                );

            group_box = group_box.child(win_row);
            if w_idx + 1 < pool.windows.len() {
                group_box = group_box.child(hairline(t.hairline));
            }
        }

        card = card.child(group_box);
    }

    card
}

/// 8px vector quota pool progress bar with subtle diagonal hatch on the unfilled track
/// and a crisp vertical linear-pacing tick.
fn build_quota_pool_bar(
    remaining_pct: f32,
    pacing_frac: Option<f32>,
    bar_color: Color,
    track_color: Color,
    hatch_color: Color,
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

        // Soft diagonal hatch strokes inside the unfilled (used) right-hand track
        let hatch_start = (fill_w + 5.0).max(r);
        let hatch_end = w - r - 2.0;
        let mut x = hatch_start;
        while x < hatch_end {
            shape = shape.stroke_with(
                vec![[x, h - 1.5], [x + 3.2, 1.5]],
                false,
                1.1,
                LineCap::Round,
                hatch_color,
            );
            x += 7.0;
        }

        if fill_w > 0.5 {
            shape = shape.rounded_rect([0.0, 0.0, fill_w.max(h.min(w)), h], r, bar_color);
        }

        if let Some(p) = pacing_frac {
            let tick_w = 1.5;
            let tick_x = (w * p - tick_w * 0.5).clamp(1.0, (w - tick_w - 1.0).max(1.0));
            shape = shape.rect([tick_x, 0.0, tick_w, h], tick_color);
        }
        shape
    })
    .w_full()
    .h(height)
    .a11y_hidden()
}

/// Calm hairline card rendered when an instance has no remote subscription quota windows
/// (e.g. API Key gateway, unauthenticated, or probe failure).
fn build_quota_unavailable_card(inst: &AgentInstanceOption, t: &PigcodeTheme) -> El {
    let inner_surface = if t.dark { t.elevated_bg } else { t.content_bg };
    let (title, detail) = match inst.usage_limits.as_ref() {
        None => (
            "尚未拉取该账号的远程额度窗口",
            "点击右上角「刷新」即可尝试同步订阅配额；若为 API Key 模式则仅统计本地消耗。",
        ),
        Some(limits) => {
            let custom = limits.message.as_deref().filter(|s| !s.trim().is_empty());
            match limits.unavailable_reason {
                Some(AgentUsageUnavailableReason::Unauthenticated) => (
                    "未登录订阅账号",
                    custom.unwrap_or("请先在 Agent 设置中完成订阅账号登录，再查看远程配额窗口。"),
                ),
                Some(AgentUsageUnavailableReason::ProbeFailed) => (
                    "远程额度查询失败",
                    custom.unwrap_or("网络或本机凭证暂不可用，请稍后点击右上角「刷新」重试。"),
                ),
                Some(AgentUsageUnavailableReason::Unsupported) | None => (
                    "无订阅配额窗口",
                    custom.unwrap_or("该实例以 API 网关或自定义模式运行，不提供订阅额度窗口；下方仍会实时统计本地 Token 消耗。"),
                ),
            }
        }
    };

    let settings_btn = instant_interactive(
        row()
            .key("usage-quota-open-agent-settings")
            .role("button")
            .label("前往 Agent 设置")
            .h(30.0)
            .px(10.0)
            .radius(8.0)
            .gap(4.0)
            .center_y()
            .fill(inner_surface)
            .border(0.5, t.control_border)
            .hover(t.hover)
            .press(t.selected)
            .cursor(t.interactive_cursor())
            .on_press(|s: &mut DesktopState| s.open_settings(SettingsSection::Agents)),
    )
    .child(text("Agent 设置").font(t.ty_small).color(t.text_primary))
    .child(icon(&icons::CHEVRON_RIGHT, 11.5).color(t.text_muted));

    row()
        .key("usage-quota-unavailable-card")
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(16.0)
        .gap(12.0)
        .center_y()
        .radius(12.0)
        .fill(t.field_bg)
        .border(0.5, t.control_border)
        .child(
            el().size(32.0, 32.0)
                .radius(8.0)
                .center()
                .fill(inner_surface)
                .border(0.5, t.hairline)
                .child(icon(&icons::INFO_CIRCLE, 15.0).color(t.text_muted)),
        )
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(text(title).font(t.ty_caption).color(t.text_primary))
                .child(text(detail).font(t.ty_small).color(t.text_muted)),
        )
        .child(settings_btn)
}

/// Bottom cockpit card: displays this instance's local consumption rollups & ranked model list.
/// Clicking any model row drills straight into「用量分析」filtered by `(instance_id, model_id)`.
fn build_quota_local_usage_card(
    state: &DesktopState,
    inst: &AgentInstanceOption,
    t: &PigcodeTheme,
) -> El {
    let inner_surface = if t.dark { t.elevated_bg } else { t.content_bg };
    let track_color = t.text_muted.alpha(if t.dark { 0.18 } else { 0.12 });
    let iid_all = inst.id.clone();

    let local = state.usage_instance_local_usage(&inst.id);
    let mut stats = row().gap(10.0).center_y();
    if let Some(lu) = local {
        stats = stats
            .child(
                text(format!("今日 {}", format_compact_tokens(lu.today_tokens)))
                    .font(t.ty_cv_mono_sm)
                    .color(t.text_secondary),
            )
            .child(text("·").font(t.ty_small).color(t.text_muted))
            .child(
                text(format!("近 7 天 {}", format_compact_tokens(lu.week_tokens)))
                    .font(t.ty_cv_mono_sm)
                    .color(t.text_primary),
            );
        if let Some(cost) = lu.week_cost_usd.filter(|&c| c > 0.0) {
            stats = stats
                .child(text("·").font(t.ty_small).color(t.text_muted))
                .child(
                    text(format_cost_usd(cost))
                        .font(t.ty_cv_mono_sm)
                        .color(t.text_secondary),
                );
        }
    }

    let drill_btn = instant_interactive(
        row()
            .key("usage-go-analytics-link")
            .role("button")
            .label("查看完整请求明细")
            .h(26.0)
            .px(8.0)
            .radius(6.0)
            .gap(3.0)
            .center_y()
            .hover(t.hover)
            .press(t.selected)
            .cursor(t.interactive_cursor())
            .on_press(move |s: &mut DesktopState| {
                s.open_usage_analytics_for_instance(iid_all.clone(), None);
            }),
    )
    .child(text("查看请求明细").font(t.ty_small).color(t.text_primary))
    .child(icon(&icons::CHEVRON_RIGHT, 11.0).color(t.text_muted));

    let header = row()
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .center_y()
        .child(
            text("本实例模型消耗排行")
                .font(t.ty_caption)
                .color(t.text_primary)
                .grow(1.0),
        )
        .child(stats)
        .child(drill_btn);

    let mut card = col()
        .key(format!("usage-quota-local-{}", inst.id))
        .w_full()
        .min_w(0.0)
        .padding(16.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.field_bg)
        .border(0.5, t.control_border)
        .child(header)
        .child(hairline(t.hairline));

    let mut models: Vec<&AgentModelUsageSummary> = local
        .map(|lu| lu.by_model.iter().collect())
        .unwrap_or_default();
    models.sort_by_key(|m| std::cmp::Reverse(m.total_tokens));

    if models.is_empty() {
        return card.child(
            el().w_full().py(18.0).center().child(
                text("暂无该实例的模型消耗记录，发起对话或点击「刷新」同步本地日志")
                    .font(t.ty_small)
                    .color(t.text_muted),
            ),
        );
    }

    let max_tokens = models.first().map(|m| m.total_tokens.max(1)).unwrap_or(1);

    let mut list = col()
        .w_full()
        .min_w(0.0)
        .padding(4.0)
        .gap(2.0)
        .radius(9.0)
        .fill(inner_surface)
        .border(0.5, t.hairline);

    for (idx, m) in models.into_iter().take(6).enumerate() {
        let share_pct = (m.total_tokens as f64 / max_tokens as f64 * 100.0).clamp(0.0, 100.0);
        let iid = inst.id.clone();
        let mid = m.model_id.clone();
        let bar_color = match idx {
            0 => t.primary_bg,
            1 => t.primary_bg.alpha(0.55),
            _ => t.primary_bg.alpha(0.32),
        };

        let mut right_figs = row().gap(10.0).center_y();
        right_figs = right_figs.child(
            el().w(68.0).justify_end().child(
                text(format_compact_tokens(m.total_tokens))
                    .font(t.ty_cv_mono_sm)
                    .color(t.text_primary),
            ),
        );
        right_figs = right_figs.child(
            el().w(56.0).justify_end().child(
                text(format!("{} 次", format_int_commas(m.turns)))
                    .font(t.ty_small)
                    .color(t.text_muted),
            ),
        );
        if let Some(cost) = m.cost_usd.filter(|&c| c > 0.0) {
            right_figs = right_figs.child(
                el().w(64.0).justify_end().child(
                    text(format_cost_usd(cost))
                        .font(t.ty_cv_mono_sm)
                        .color(t.text_secondary),
                ),
            );
        }

        let model_row = instant_interactive(
            row()
                .key(format!("usage-quota-model-{idx}"))
                .role("button")
                .label(format!("按模型 {} 查看明细", m.model_id))
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(8.0)
                .gap(12.0)
                .radius(6.0)
                .center_y()
                .hover(t.hover)
                .press(t.selected)
                .cursor(t.interactive_cursor())
                .on_press(move |s: &mut DesktopState| {
                    s.open_usage_analytics_for_instance(iid.clone(), Some(mid.clone()));
                }),
        )
        .child(
            el().w(196.0).min_w(120.0).child(
                text(m.model_id.clone())
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate(),
            ),
        )
        .child(
            el().grow(1.0)
                .shrink()
                .min_w(60.0)
                .child(build_remaining_quota_bar(
                    share_pct as f32,
                    None,
                    bar_color,
                    track_color,
                    Color::TRANSPARENT,
                    5.0,
                )),
        )
        .child(right_figs);

        list = list.child(model_row);
    }

    card = card.child(list);
    card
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
    layer.push(popover::anchored(
        &t.kit, surface, anchor_key, placement, 6.0,
    ));
}

fn segmented_track(key: impl Into<String>, t: &PigcodeTheme) -> El {
    row()
        .key(key.into())
        .h(32.0)
        .padding(3.0)
        .gap(2.0)
        .center_y()
        .radius(10.0)
        .fill(t.field_bg)
        .border(0.5, t.control_border)
}

fn build_segmented_item(
    key: impl Into<String>,
    label: &str,
    active: bool,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let active_fill = if t.dark { t.elevated_bg } else { t.content_bg };
    let mut btn = instant_interactive(
        el().key(key.into())
            .role("tab")
            .label(label)
            .h(26.0)
            .px(11.0)
            .radius(7.0)
            .center()
            .fill(if active {
                active_fill
            } else {
                Color::TRANSPARENT
            })
            .cursor(t.interactive_cursor())
            .on_press(on_press),
    );
    if active {
        btn = btn.border(0.5, t.control_border);
    } else {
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
    build_dropdown_item_with_icon(key, None, label, selected, hint, t, on_press)
}

fn build_dropdown_item_with_icon(
    key: String,
    leading: Option<El>,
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
    if let Some(lead) = leading {
        item = item.child(lead);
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
                .map_or_else(
                    || "自定义".to_owned(),
                    |dt| dt.format("%m-%d %H:%M").to_string(),
                );
            if state.usage.custom_end_ms.is_none() {
                format!("{s_lbl} → 至今")
            } else {
                let e_lbl = state
                    .usage
                    .custom_end_ms
                    .and_then(|ms| Local.timestamp_millis_opt(ms).single())
                    .map_or_else(
                        || "结束".to_owned(),
                        |dt| dt.format("%m-%d %H:%M").to_string(),
                    );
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
    Local.timestamp_millis_opt(ms).single().map_or_else(
        || "—".to_owned(),
        |dt| dt.format("%m-%d %H:%M:%S").to_string(),
    )
}

fn format_timestamp_full(ms: i64) -> String {
    Local.timestamp_millis_opt(ms).single().map_or_else(
        || "—".to_owned(),
        |dt| dt.format("%Y-%m-%d %H:%M:%S").to_string(),
    )
}

#[cfg(test)]
mod tests;
