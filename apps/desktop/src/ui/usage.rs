//! Dedicated full-width「用量」dashboard (`PrimaryNav::Usage`), combining:
//! - T3 Code remaining-quota limits overview (`remaining = 100 - used_percent` + pacing tick + pin-to-ring)
//! - cc-switch-style cascading filters, 4-column Hero KPI strip, `rune::canvas` stacked trend chart,
//!   and flat hairline detail tables (`按实例 | 按模型 | 近期记录`)
//! - Strict adherence to `agents/desktop-settings-style.md` (ChatGPT flat hairline language, zero
//!   outer bordered cards, instant hover/press transitions, uniform font weight across states).

use std::collections::HashMap;

use pigcode_protocol::{
    AgentInstanceOption, AgentUsageUnavailableReason, AgentUsageWindow, UsageRange,
};
use rune::{
    Color, El, ScrollSpec, Shape, canvas_with, col, el, hairline, icon, row, text,
};
use rune_kit::{Placement, popover, scrim};

use crate::host_bridge::format_relative_timestamp;
use crate::state::{
    DesktopState, UsageChartMetric, UsageDetailTab, UsageDropdownKind,
};
use crate::ui::icons;
use crate::ui::settings::{
    instant_interactive, pill_secondary_btn, quiet_badge, settings_group_header, status_dot_label,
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
    let header_and_filters = build_header_and_filters(state, t, layer);
    let quota_section = build_remaining_quota_section(state, t);
    let hero_and_chart = build_hero_and_trend_section(state, t);
    let details_section = build_detail_tabs_section(state, t);

    let mut content_col = col()
        .key("usage-content-column")
        .w_full()
        .pb(36.0)
        .gap(24.0)
        .child(header_and_filters)
        .child(quota_section)
        .child(hero_and_chart)
        .child(details_section);

    if !state.appearance.full_width_page {
        content_col = content_col.max_w(1040.0);
    }

    col()
        .key("usage-main-scroll")
        .grow(1.0)
        .shrink()
        .min_w(340.0)
        .h_full()
        .fill(t.content_bg)
        .px(32.0)
        .py(24.0)
        .items_center()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content_col)
}

fn build_header_and_filters(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let cursor = t.interactive_cursor();
    let host_name = state
        .hosts
        .iter()
        .find(|h| h.id == state.usage_host_id().0)
        .map_or("本机", |h| h.name.as_str());
    let sync_note = if state.usage.loading || state.settings.agent_usage_checking {
        format!("{host_name} · 正在同步用量与实时配额…")
    } else if let Some(err) = &state.usage.error {
        format!("{host_name} · 汇总异常：{err}")
    } else if let Some(sum) = &state.usage.summary {
        let iso = chrono::DateTime::from_timestamp_millis(sum.synced_at_ms)
            .map(|dt| dt.to_rfc3339())
            .unwrap_or_default();
        let rel = if iso.is_empty() {
            "刚刚".to_owned()
        } else {
            format_relative_timestamp(&iso)
        };
        format!("{host_name} · 最近同步：{rel}（已合并本机 CLI 历史记录）")
    } else {
        format!("{host_name} · 所有 Agent 账号的实时剩余额度、Token 趋势与费用明细")
    };

    let agents = state.usage_host_agents();
    let ring_label = match state.usage_ring_instance_id.as_deref() {
        Some(pinned) => {
            let name = agents
                .iter()
                .find(|a| a.id == pinned)
                .map_or(pinned, |a| a.display_name.as_str());
            format!("圆环：{name}")
        }
        None => "圆环：自动".to_owned(),
    };
    let ring_open = state.usage.open_dropdown == Some(UsageDropdownKind::Ring);
    let ring_trigger = usage_capsule_dropdown(
        "usage-ring-selector",
        "配置左下角使用量圆环显示的账号",
        ring_label,
        None,
        ring_open,
        t,
        |s| {
            s.usage.open_dropdown = if s.usage.open_dropdown == Some(UsageDropdownKind::Ring) {
                None
            } else {
                Some(UsageDropdownKind::Ring)
            };
        },
    );
    if ring_open {
        mount_ring_dropdown_popover(state, &agents, t, layer);
    }

    let refreshing = state.usage.loading || state.settings.agent_usage_checking;
    let refresh_btn = pill_secondary_btn(
        "usage-refresh-btn",
        if refreshing { "刷新中…" } else { "刷新" },
        Some(&icons::REFRESH),
        false,
        t,
        |s| s.refresh_usage_page(),
    );

    let title_row = row()
        .key("usage-page-header")
        .w_full()
        .center_y()
        .gap(12.0)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(4.0)
                .child(text("用量").font(t.ty_page_title).color(t.text_primary))
                .child(text(sync_note).font(t.ty_caption).color(t.text_secondary)),
        )
        .child(row().gap(8.0).center_y().child(ring_trigger).child(refresh_btn));

    // Brand filter inline pill strip.
    let brands: [(&'static str, Option<&'static str>); 6] = [
        ("全部", None),
        ("Claude", Some("claude")),
        ("Codex", Some("codex")),
        ("OpenCode", Some("opencode")),
        ("Antigravity", Some("antigravity")),
        ("其他", Some("other")),
    ];
    let mut brand_strip = row().key("usage-brand-filter").gap(2.0).center_y();
    for (label, val) in brands {
        let active = state.usage.provider_filter.as_deref() == val;
        let val_owned = val.map(ToOwned::to_owned);
        let mut pill = instant_interactive(
            el().key(format!("usage-brand-{}", val.unwrap_or("all")))
                .role("tab")
                .label(format!("按品牌筛选：{label}"))
                .cursor(cursor)
                .h(28.0)
                .px(9.0)
                .radius(8.0)
                .center()
                .fill(if active {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.set_usage_provider_filter(val_owned.clone());
                })
                .child(text(label).font(t.ty_caption).color(if active {
                    t.text_primary
                } else {
                    t.text_muted
                })),
        );
        if !active {
            pill = pill.hover(t.hover).press(t.selected);
        }
        brand_strip = brand_strip.child(pill);
    }

    // Cascading Instance dropdown.
    let filtered_agents: Vec<AgentInstanceOption> = agents
        .iter()
        .filter(|a| {
            state
                .usage
                .provider_filter
                .as_deref()
                .is_none_or(|p| DesktopState::provider_kind_for_agent(a) == p)
        })
        .cloned()
        .collect();
    let (inst_label, inst_dot) = match state.usage.instance_filter.as_deref() {
        Some(iid) => {
            if let Some(found) = agents.iter().find(|a| a.id == iid) {
                let dot = found
                    .accent_color
                    .as_deref()
                    .and_then(parse_hex_rgb)
                    .map(|(r, g, b)| hex_rgb(r, g, b));
                (found.display_name.clone(), dot)
            } else {
                (iid.to_owned(), None)
            }
        }
        None => ("全部实例".to_owned(), None),
    };
    let inst_open = state.usage.open_dropdown == Some(UsageDropdownKind::Instance);
    let inst_trigger = usage_capsule_dropdown(
        "usage-instance-filter",
        "按实例筛选用量",
        inst_label,
        inst_dot,
        inst_open,
        t,
        |s| {
            s.usage.open_dropdown = if s.usage.open_dropdown == Some(UsageDropdownKind::Instance) {
                None
            } else {
                Some(UsageDropdownKind::Instance)
            };
        },
    );
    if inst_open {
        mount_instance_dropdown_popover(state, &filtered_agents, t, layer);
    }

    // Cascading Model dropdown.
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
    let model_trigger = usage_capsule_dropdown(
        "usage-model-filter",
        "按模型筛选用量",
        model_label,
        None,
        model_open,
        t,
        |s| {
            s.usage.open_dropdown = if s.usage.open_dropdown == Some(UsageDropdownKind::Model) {
                None
            } else {
                Some(UsageDropdownKind::Model)
            };
        },
    );
    if model_open {
        mount_model_dropdown_popover(state, &available_models, t, layer);
    }

    // Time range inline choice pill.
    let ranges: [(&'static str, UsageRange); 4] = [
        ("今日", UsageRange::Today),
        ("7 天", UsageRange::Last7Days),
        ("30 天", UsageRange::Last30Days),
        ("全部", UsageRange::All),
    ];
    let mut range_strip = row().key("usage-range-filter").gap(2.0).center_y();
    for (label, r_val) in ranges {
        let active = state.usage.range == r_val;
        let mut pill = instant_interactive(
            el().key(format!("usage-range-{r_val:?}"))
                .role("tab")
                .label(format!("时间范围：{label}"))
                .cursor(cursor)
                .h(28.0)
                .px(9.0)
                .radius(8.0)
                .center()
                .fill(if active {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| s.set_usage_range(r_val))
                .child(text(label).font(t.ty_caption).color(if active {
                    t.text_primary
                } else {
                    t.text_muted
                })),
        );
        if !active {
            pill = pill.hover(t.hover).press(t.selected);
        }
        range_strip = range_strip.child(pill);
    }

    let filter_bar = row()
        .key("usage-filter-bar")
        .w_full()
        .flex_wrap()
        .gap(10.0)
        .center_y()
        .child(brand_strip)
        .child(inst_trigger)
        .child(model_trigger)
        .child(el().grow(1.0).min_w(8.0))
        .child(range_strip);

    col()
        .w_full()
        .gap(14.0)
        .child(title_row)
        .child(filter_bar)
}

fn build_remaining_quota_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let cursor = t.interactive_cursor();
    let now_ms = crate::state::now_unix_ms();
    let all_agents = state.usage_host_agents();
    let pinned_id = state.usage_ring_instance_id.as_deref();

    let visible_agents: Vec<AgentInstanceOption> = all_agents
        .iter()
        .filter(|a| {
            let brand_ok = state
                .usage
                .provider_filter
                .as_deref()
                .is_none_or(|p| DesktopState::provider_kind_for_agent(a) == p);
            let inst_ok = state
                .usage
                .instance_filter
                .as_deref()
                .is_none_or(|id| a.id == id);
            brand_ok && inst_ok
        })
        .cloned()
        .collect();

    let mut group = col()
        .key("usage-remaining-quota-section")
        .w_full()
        .child(settings_group_header(
            "账号剩余额度",
            Some(
                text("满格 = 100% 剩余 · 竖线表示时间均匀节拍")
                    .font(t.ty_small)
                    .color(t.text_muted),
            ),
            t,
        ));

    if visible_agents.is_empty() {
        return group.child(
            el().w_full()
                .py(18.0)
                .child(
                    text("当前筛选条件下暂无已启用的 Agent 实例")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
        );
    }

    for (idx, inst) in visible_agents.iter().enumerate() {
        if idx > 0 {
            group = group.child(hairline(t.hairline).w_full());
        }
        let same_brand_count = icons::count_same_brand(
            &inst.agent_id,
            Some(&inst.id),
            &inst.display_name,
            all_agents.iter().map(|a| {
                (
                    a.agent_id.as_str(),
                    Some(a.id.as_str()),
                    a.display_name.as_str(),
                )
            }),
        );
        let show_badge =
            icons::should_show_instance_badge(same_brand_count, inst.accent_color.as_deref());
        let is_pinned = pinned_id == Some(inst.id.as_str());
        let iid_pin = inst.id.clone();

        let mut pin_btn = instant_interactive(
            el().key(format!("usage-pin-ring-{}", inst.id))
                .role("button")
                .label(if is_pinned {
                    "取消固定到圆环（恢复自动）"
                } else {
                    "固定此账号到左侧圆环"
                })
                .help(if is_pinned {
                    "已固定到圆环（点击恢复自动）"
                } else {
                    "固定到左侧圆环"
                })
                .cursor(cursor)
                .size(24.0, 24.0)
                .radius(6.0)
                .center()
                .fill(if is_pinned {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    if s.usage_ring_instance_id.as_deref() == Some(iid_pin.as_str()) {
                        s.set_usage_ring_instance(None);
                    } else {
                        s.set_usage_ring_instance(Some(iid_pin.clone()));
                    }
                })
                .child(icon(&icons::PIN, 12.0).color(if is_pinned {
                    t.primary_bg
                } else {
                    t.text_muted
                })),
        );
        if !is_pinned {
            pin_btn = pin_btn.hover(t.hover).press(t.selected);
        }

        let mut name_row = row()
            .gap(6.0)
            .center_y()
            .child(
                text(inst.display_name.clone())
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .truncate(),
            );
        if let Some(plan) = inst
            .usage_limits
            .as_ref()
            .and_then(|l| l.plan.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            name_row = name_row.child(quiet_badge(plan, t.text_secondary, t));
        }

        let sub_status = if !inst.available {
            "未安装本机 CLI".to_owned()
        } else if let Some(summary) = inst
            .auth_summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            summary.to_owned()
        } else {
            inst.id.clone()
        };

        let left_meta = row()
            .w(232.0)
            .shrink()
            .gap(10.0)
            .center_y()
            .child(icons::agent_instance_icon(
                &inst.agent_id,
                Some(&inst.id),
                &inst.display_name,
                inst.accent_color.as_deref(),
                show_badge,
                20.0,
                t.content_bg,
                t,
            ))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(name_row)
                    .child(
                        text(sub_status)
                            .font(t.ty_small)
                            .color(t.text_muted)
                            .truncate(),
                    ),
            )
            .child(pin_btn);

        let right_quota = if let Some(lim) = &inst.usage_limits
            && !lim.windows.is_empty()
        {
            let mut win_row = row()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .flex_wrap()
                .gap(16.0)
                .center_y();
            for win in &lim.windows {
                let used = win.used_percent.clamp(0.0, 100.0);
                let remaining = (100.0 - used).clamp(0.0, 100.0);
                let bar_color = remaining_quota_color(remaining, t);
                let pct_color = if remaining <= 10.0 {
                    t.danger
                } else if remaining <= 25.0 {
                    t.warning
                } else {
                    t.text_primary
                };
                let countdown = win
                    .resets_at_ms
                    .and_then(|ms| format_reset_countdown(ms, now_ms));
                let pct_label = if remaining <= 0.5 {
                    "已用尽".to_owned()
                } else {
                    format!("剩余 {}", format_remaining_percent(used))
                };
                let sub_label = if used <= 0.05 && win.resets_at_ms.is_none() {
                    "当前周期未使用".to_owned()
                } else {
                    countdown.unwrap_or_else(|| "即将重置".to_owned())
                };
                let pacing = compute_pacing_fraction(win, now_ms);
                let track_color = t.text_muted.alpha(if t.dark { 0.20 } else { 0.14 });
                let bar = build_remaining_quota_bar(
                    remaining as f32,
                    pacing,
                    bar_color,
                    track_color,
                    t.text_primary.alpha(if t.dark { 0.58 } else { 0.45 }),
                    6.0,
                );
                win_row = win_row.child(
                    col()
                        .key(format!("usage-win-{}-{}", inst.id, win.id))
                        .grow(1.0)
                        .shrink()
                        .min_w(168.0)
                        .gap(5.0)
                        .child(
                            row()
                                .w_full()
                                .gap(8.0)
                                .center_y()
                                .child(
                                    text(win.label.clone())
                                        .font(t.ty_caption)
                                        .color(t.text_secondary)
                                        .truncate()
                                        .grow(1.0)
                                        .shrink()
                                        .min_w(0.0),
                                )
                                .child(text(pct_label).font(t.ty_caption).color(pct_color)),
                        )
                        .child(bar)
                        .child(text(sub_label).font(t.ty_small).color(t.text_muted)),
                );
            }
            win_row
        } else {
            let (dot, msg) = if !inst.available {
                (
                    t.text_muted.alpha(0.45),
                    "尚未检测到本机可执行文件".to_owned(),
                )
            } else if let Some(lim) = &inst.usage_limits {
                let d = match lim.unavailable_reason {
                    Some(AgentUsageUnavailableReason::Unauthenticated) => t.warning,
                    Some(AgentUsageUnavailableReason::ProbeFailed) => t.danger,
                    _ => t.text_muted.alpha(0.5),
                };
                let fallback = match lim.unavailable_reason {
                    Some(AgentUsageUnavailableReason::Unauthenticated) => "请先登录账号以查看剩余额度",
                    Some(AgentUsageUnavailableReason::ProbeFailed) => "暂时无法获取远端配额",
                    _ => "该账号暂不提供远端配额窗口",
                };
                let m = lim
                    .message
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(fallback)
                    .to_owned();
                (d, m)
            } else if state.settings.agent_usage_checking {
                (t.text_muted.alpha(0.5), "正在查询剩余额度…".to_owned())
            } else {
                (
                    t.text_muted.alpha(0.5),
                    "点击右上角「刷新」获取实时剩余额度".to_owned(),
                )
            };
            el().grow(1.0)
                .shrink()
                .min_w(0.0)
                .child(status_dot_label(Some(dot), msg, t.text_muted, t))
        };

        group = group.child(
            row()
                .key(format!("usage-quota-row-{}", inst.id))
                .w_full()
                .min_h(56.0)
                .py(12.0)
                .gap(20.0)
                .center_y()
                .child(left_meta)
                .child(right_quota),
        );
    }

    group
}

fn build_hero_and_trend_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let cursor = t.interactive_cursor();
    let metric = state.usage.chart_metric;

    let metric_toggle = {
        let mut strip = row().key("usage-chart-metric-toggle").gap(2.0).center_y();
        for (label, m_val) in [
            ("Token", UsageChartMetric::Tokens),
            ("费用", UsageChartMetric::Cost),
        ] {
            let active = metric == m_val;
            let mut pill = instant_interactive(
                el().key(format!("usage-metric-{m_val:?}"))
                    .role("tab")
                    .cursor(cursor)
                    .h(26.0)
                    .px(9.0)
                    .radius(7.0)
                    .center()
                    .fill(if active {
                        t.selected
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press(move |s: &mut DesktopState| {
                        s.usage.chart_metric = m_val;
                    })
                    .child(text(label).font(t.ty_caption).color(if active {
                        t.text_primary
                    } else {
                        t.text_muted
                    })),
            );
            if !active {
                pill = pill.hover(t.hover).press(t.selected);
            }
            strip = strip.child(pill);
        }
        strip
    };

    let summary = state.usage.summary.as_ref();
    let (total_tok, in_tok, out_tok, cache_tok, hit_rate, cost_usd, turns) = match summary {
        Some(s) => (
            s.kpis.total_tokens,
            s.kpis.input_tokens,
            s.kpis.output_tokens,
            s.kpis.cached_input_tokens,
            s.kpis.cache_hit_rate,
            s.kpis.estimated_cost_usd,
            s.kpis.total_turns,
        ),
        None => (0, 0, 0, 0, 0.0, None, 0),
    };

    let range_sub = match state.usage.range {
        UsageRange::Today => "今日累计",
        UsageRange::Last7Days => "近 7 天累计",
        UsageRange::Last30Days => "近 30 天累计",
        UsageRange::All => "全部本地历史",
    };

    let kpi_cell = |label: &'static str, value: String, sub: String| {
        col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .py(14.0)
            .px(12.0)
            .gap(4.0)
            .child(text(label).font(t.ty_caption).color(t.text_muted))
            .child(text(value).font(t.ty_page_title).color(t.text_primary))
            .child(text(sub).font(t.ty_small).color(t.text_muted).truncate())
    };

    let cost_display = match cost_usd {
        Some(c) if c > 0.0 => format_cost_usd(c),
        _ => "$0.00".to_owned(),
    };
    let kpi_strip = row()
        .key("usage-hero-kpi-strip")
        .w_full()
        .center_y()
        .child(kpi_cell(
            "总 Token",
            format_compact_tokens(total_tok),
            format!(
                "输入 {} · 输出 {}",
                format_compact_tokens(in_tok),
                format_compact_tokens(out_tok)
            ),
        ))
        .child(el().w(0.5).h(44.0).fill(t.hairline))
        .child(kpi_cell(
            "估算费用",
            cost_display,
            "按模型公开费率估算（USD）".to_owned(),
        ))
        .child(el().w(0.5).h(44.0).fill(t.hairline))
        .child(kpi_cell(
            "缓存命中率",
            format!("{:.1}%", (hit_rate * 100.0).clamp(0.0, 100.0)),
            format!("缓存读取 {}", format_compact_tokens(cache_tok)),
        ))
        .child(el().w(0.5).h(44.0).fill(t.hairline))
        .child(kpi_cell(
            "总轮次",
            turns.to_string(),
            range_sub.to_owned(),
        ));

    let chart_block = build_trend_bar_chart(state, t);

    col()
        .key("usage-hero-and-trend")
        .w_full()
        .child(settings_group_header("用量概览与趋势", Some(metric_toggle), t))
        .child(kpi_strip)
        .child(hairline(t.hairline).w_full())
        .child(chart_block)
}

fn instance_series_color(
    instance_id: &str,
    provider_kind: &str,
    accent_map: &HashMap<String, Color>,
    t: &PigcodeTheme,
) -> Color {
    if let Some(c) = accent_map.get(instance_id) {
        return *c;
    }
    match provider_kind {
        "claude" => hex_rgb(0xD9, 0x77, 0x57),
        "codex" => hex_rgb(0x25, 0x63, 0xEB),
        "opencode" => hex_rgb(0x0F, 0x76, 0x6E),
        "antigravity" => hex_rgb(0x7C, 0x3A, 0xED),
        _ => t.primary_bg.alpha(0.82),
    }
}

fn build_trend_bar_chart(state: &DesktopState, t: &PigcodeTheme) -> El {
    let Some(summary) = &state.usage.summary else {
        return el()
            .w_full()
            .py(28.0)
            .center()
            .child(
                text(if state.usage.loading {
                    "正在加载趋势数据…"
                } else {
                    "暂无用量记录"
                })
                .font(t.ty_caption)
                .color(t.text_muted),
            );
    };

    if summary.buckets.is_empty() {
        return el()
            .w_full()
            .py(28.0)
            .center()
            .child(
                text("当前筛选条件下暂无用量记录")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            );
    }

    let metric = state.usage.chart_metric;
    let mut accent_map: HashMap<String, Color> = HashMap::new();
    let mut name_map: HashMap<String, String> = HashMap::new();
    for inst in &state.usage_host_agents() {
        name_map.insert(inst.id.clone(), inst.display_name.clone());
        if let Some(hex) = inst.accent_color.as_deref()
            && let Some((r, g, b)) = parse_hex_rgb(hex)
        {
            accent_map.insert(inst.id.clone(), hex_rgb(r, g, b));
        }
    }
    for row_item in &summary.by_instance {
        name_map
            .entry(row_item.instance_id.clone())
            .or_insert_with(|| row_item.display_name.clone());
        if let Some(hex) = row_item.accent_color.as_deref()
            && let Some((r, g, b)) = parse_hex_rgb(hex)
        {
            accent_map
                .entry(row_item.instance_id.clone())
                .or_insert_with(|| hex_rgb(r, g, b));
        }
    }

    let bucket_total = |b: &pigcode_protocol::UsageTimeBucket| match metric {
        UsageChartMetric::Tokens => b.total_tokens as f64,
        UsageChartMetric::Cost => b.cost_usd,
    };
    let max_val = summary
        .buckets
        .iter()
        .map(bucket_total)
        .fold(0.0_f64, f64::max);

    // Build top readout / legend row.
    let mut readout_left = row().gap(12.0).center_y().flex_wrap();
    if let Some(idx) = state.usage.hovered_bucket
        && let Some(b) = summary.buckets.get(idx)
    {
        let main_val = format!(
            "{} · {} Token · {} · {} 轮",
            b.label,
            format_compact_tokens(b.total_tokens),
            format_cost_usd(b.cost_usd),
            b.turns
        );
        readout_left = readout_left.child(
            text(main_val)
                .font(t.ty_caption)
                .color(t.text_primary),
        );
        for slice in b.by_instance.iter().take(3) {
            let col_c = instance_series_color(
                &slice.instance_id,
                &slice.provider_kind,
                &accent_map,
                t,
            );
            let nm = name_map
                .get(&slice.instance_id)
                .map_or(slice.instance_id.as_str(), String::as_str);
            let slice_val = match metric {
                UsageChartMetric::Tokens => format_compact_tokens(slice.total_tokens),
                UsageChartMetric::Cost => format_cost_usd(slice.cost_usd),
            };
            readout_left = readout_left.child(
                row()
                    .gap(5.0)
                    .center_y()
                    .child(el().size(7.0, 7.0).radius(3.5).fill(col_c))
                    .child(
                        text(format!("{nm} {slice_val}"))
                            .font(t.ty_small)
                            .color(t.text_secondary),
                    ),
            );
        }
    } else {
        for inst_row in summary.by_instance.iter().take(6) {
            let col_c = instance_series_color(
                &inst_row.instance_id,
                &inst_row.provider_kind,
                &accent_map,
                t,
            );
            readout_left = readout_left.child(
                row()
                    .gap(5.0)
                    .center_y()
                    .child(el().size(7.0, 7.0).radius(3.5).fill(col_c))
                    .child(
                        text(inst_row.display_name.clone())
                            .font(t.ty_small)
                            .color(t.text_secondary),
                    ),
            );
        }
        if summary.by_instance.is_empty() {
            readout_left = readout_left.child(
                text("悬停柱体查看时间段明细")
                    .font(t.ty_small)
                    .color(t.text_muted),
            );
        }
    }

    let max_label = if max_val > 0.0 {
        match metric {
            UsageChartMetric::Tokens => format!("峰值 {}", format_compact_tokens(max_val as u64)),
            UsageChartMetric::Cost => format!("峰值 {}", format_cost_usd(max_val)),
        }
    } else {
        String::new()
    };

    let readout_bar = row()
        .w_full()
        .min_h(22.0)
        .gap(12.0)
        .center_y()
        .child(el().grow(1.0).shrink().min_w(0.0).child(readout_left))
        .child(text(max_label).font(t.ty_small).color(t.text_muted));

    // Precompute stacked bar segments `(height_frac, Color)` per bucket for the vector canvas.
    let hovered_idx = state.usage.hovered_bucket;
    let bar_columns: Vec<Vec<(f32, Color)>> = summary
        .buckets
        .iter()
        .map(|b| {
            if max_val <= 0.0 {
                return Vec::new();
            }
            let mut segs = Vec::new();
            for sl in &b.by_instance {
                let v = match metric {
                    UsageChartMetric::Tokens => sl.total_tokens as f64,
                    UsageChartMetric::Cost => sl.cost_usd,
                };
                if v > 0.0 {
                    let frac = (v / max_val).clamp(0.0, 1.0) as f32;
                    let col_c =
                        instance_series_color(&sl.instance_id, &sl.provider_kind, &accent_map, t);
                    segs.push((frac, col_c));
                }
            }
            if segs.is_empty() {
                let total = bucket_total(b);
                if total > 0.0 {
                    segs.push(((total / max_val).clamp(0.0, 1.0) as f32, t.primary_bg));
                }
            }
            segs
        })
        .collect();

    let grid_color = t.hairline;
    let hover_col_bg = t.hover;
    let chart_canvas = canvas_with(move |size, _scale| {
        let w = size[0].max(1.0);
        let h = size[1].max(1.0);
        let top_pad = 6.0;
        let bot_pad = 2.0;
        let plot_h = (h - top_pad - bot_pad).max(1.0);
        let mut shape = Shape::new();

        // Subtle horizontal reference hairlines at 0%, 33%, 66%, 100%.
        for step in 0..=3 {
            let y = top_pad + plot_h * (step as f32 / 3.0);
            shape = shape.rect([0.0, y, w, 0.5], grid_color);
        }

        let n = bar_columns.len().max(1);
        let slot_w = w / n as f32;
        let bar_w = (slot_w * 0.58).clamp(3.0, 28.0);
        let x_inset = (slot_w - bar_w) * 0.5;

        for (i, segs) in bar_columns.iter().enumerate() {
            let slot_x = i as f32 * slot_w;
            if hovered_idx == Some(i) {
                shape = shape.rounded_rect(
                    [slot_x + 1.0, top_pad, (slot_w - 2.0).max(2.0), plot_h],
                    4.0,
                    hover_col_bg,
                );
            }
            let bar_x = slot_x + x_inset;
            let mut cursor_y = top_pad + plot_h;
            let seg_count = segs.len();
            for (si, (frac, col_c)) in segs.iter().enumerate() {
                let seg_h = (*frac * plot_h).max(if *frac > 0.0 { 2.0 } else { 0.0 });
                let y = (cursor_y - seg_h).max(top_pad);
                let actual_h = (cursor_y - y).max(0.0);
                if actual_h > 0.25 {
                    let is_top = si + 1 == seg_count;
                    let r = if is_top {
                        (bar_w * 0.22).min(3.5)
                    } else {
                        0.0
                    };
                    let paint_col = if hovered_idx.is_some() && hovered_idx != Some(i) {
                        col_c.alpha(0.62)
                    } else {
                        *col_c
                    };
                    shape = shape.rounded_rect_corners(
                        [bar_x, y, bar_w, actual_h],
                        [r, r, 0.0, 0.0],
                        paint_col,
                    );
                }
                cursor_y = y;
            }
        }
        shape
    })
    .w_full()
    .h(148.0)
    .a11y_hidden();

    // Transparent hover-tracking hit columns layered seamlessly over the vector chart.
    let mut hit_row = row()
        .key("usage-chart-hit-overlay")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    for i in 0..summary.buckets.len() {
        hit_row = hit_row.child(
            el().key(format!("usage-chart-col-{i}"))
                .grow(1.0)
                .h_full()
                .hit()
                .on_hover_change(move |s: &mut DesktopState, inside, _tx| {
                    if inside {
                        s.usage.hovered_bucket = Some(i);
                    } else if s.usage.hovered_bucket == Some(i) {
                        s.usage.hovered_bucket = None;
                    }
                }),
        );
    }

    let chart_stage = el()
        .key("usage-chart-stage")
        .w_full()
        .h(148.0)
        .child(chart_canvas)
        .child(hit_row);

    // X-axis tick labels with automatic stride so 24h / 30d buckets stay clean and unclipped.
    let count = summary.buckets.len();
    let stride = if count <= 10 {
        1
    } else if count <= 20 {
        2
    } else if count <= 32 {
        4
    } else {
        6
    };
    let mut labels_row = row().key("usage-chart-x-axis").w_full().pt(6.0);
    for (i, b) in summary.buckets.iter().enumerate() {
        let show_label = i == 0 || i + 1 == count || i.is_multiple_of(stride);
        labels_row = labels_row.child(
            el().grow(1.0)
                .shrink()
                .min_w(0.0)
                .center()
                .child(text(if show_label { b.label.as_str() } else { "" }).font(t.ty_small).color(
                    if hovered_idx == Some(i) {
                        t.text_primary
                    } else {
                        t.text_muted
                    },
                )),
        );
    }

    col()
        .key("usage-trend-chart-block")
        .w_full()
        .pt(14.0)
        .gap(8.0)
        .child(readout_bar)
        .child(chart_stage)
        .child(labels_row)
}

fn build_detail_tabs_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let cursor = t.interactive_cursor();
    let active_tab = state.usage.detail_tab;

    let mut tab_strip = row().key("usage-detail-tabs").gap(2.0).center_y();
    for (label, tab) in [
        ("按实例", UsageDetailTab::ByInstance),
        ("按模型", UsageDetailTab::ByModel),
        ("近期记录", UsageDetailTab::RecentLogs),
    ] {
        let active = active_tab == tab;
        let mut pill = instant_interactive(
            el().key(format!("usage-detail-tab-{tab:?}"))
                .role("tab")
                .cursor(cursor)
                .h(28.0)
                .px(10.0)
                .radius(8.0)
                .center()
                .fill(if active {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.usage.detail_tab = tab;
                })
                .child(text(label).font(t.ty_caption).color(if active {
                    t.text_primary
                } else {
                    t.text_muted
                })),
        );
        if !active {
            pill = pill.hover(t.hover).press(t.selected);
        }
        tab_strip = tab_strip.child(pill);
    }

    let count_hint = state.usage.summary.as_ref().map(|s| match active_tab {
        UsageDetailTab::ByInstance => format!("{} 个实例", s.by_instance.len()),
        UsageDetailTab::ByModel => format!("{} 个模型", s.by_model.len()),
        UsageDetailTab::RecentLogs => format!("最近 {} 条记录", s.recent_logs.len()),
    });

    let header = col()
        .w_full()
        .child(
            row()
                .w_full()
                .center_y()
                .gap(12.0)
                .child(tab_strip)
                .child(el().grow(1.0))
                .children(count_hint.map(|h| text(h).font(t.ty_small).color(t.text_muted))),
        )
        .child(el().h(8.0))
        .child(hairline(t.hairline).w_full());

    let table_body = match active_tab {
        UsageDetailTab::ByInstance => build_by_instance_table(state, t),
        UsageDetailTab::ByModel => build_by_model_table(state, t),
        UsageDetailTab::RecentLogs => build_recent_logs_table(state, t),
    };

    col()
        .key("usage-detail-section")
        .w_full()
        .child(header)
        .child(table_body)
}

fn build_by_instance_table(state: &DesktopState, t: &PigcodeTheme) -> El {
    let cursor = t.interactive_cursor();
    let rows = state
        .usage
        .summary
        .as_ref()
        .map(|s| s.by_instance.as_slice())
        .unwrap_or(&[]);
    if rows.is_empty() {
        return el()
            .w_full()
            .py(22.0)
            .child(text("该时间范围内暂无实例用量记录").font(t.ty_caption).color(t.text_muted));
    }

    let header_row = row()
        .w_full()
        .py(8.0)
        .gap(12.0)
        .center_y()
        .child(
            text("实例")
                .font(t.ty_small)
                .color(t.text_muted)
                .grow(1.6)
                .shrink()
                .min_w(0.0),
        )
        .child(text("占比").font(t.ty_small).color(t.text_muted).w(120.0))
        .child(text("总 Token").font(t.ty_small).color(t.text_muted).w(88.0))
        .child(text("缓存命中").font(t.ty_small).color(t.text_muted).w(76.0))
        .child(text("轮次").font(t.ty_small).color(t.text_muted).w(60.0))
        .child(text("估算费用").font(t.ty_small).color(t.text_muted).w(80.0));

    let mut list = col().w_full().child(header_row).child(hairline(t.hairline).w_full());
    let agents = state.usage_host_agents();

    for (idx, item) in rows.iter().enumerate() {
        if idx > 0 {
            list = list.child(hairline(t.hairline).w_full());
        }
        let selected = state.usage.instance_filter.as_deref() == Some(item.instance_id.as_str());
        let iid = item.instance_id.clone();
        let dot_color = item
            .accent_color
            .as_deref()
            .and_then(parse_hex_rgb)
            .map(|(r, g, b)| hex_rgb(r, g, b))
            .unwrap_or_else(|| match item.provider_kind.as_str() {
                "claude" => hex_rgb(0xD9, 0x77, 0x57),
                "codex" => hex_rgb(0x25, 0x63, 0xEB),
                "opencode" => hex_rgb(0x0F, 0x76, 0x6E),
                "antigravity" => hex_rgb(0x7C, 0x3A, 0xED),
                _ => t.primary_bg,
            });
        let agent_id_for_icon = agents
            .iter()
            .find(|a| a.id == item.instance_id)
            .map_or(item.provider_kind.as_str(), |a| a.agent_id.as_str());
        let share = item.share_percent.clamp(0.0, 100.0) as f32;
        let share_bar = build_remaining_quota_bar(
            share,
            None,
            dot_color,
            t.field_bg,
            Color::TRANSPARENT,
            5.0,
        );
        let cost_txt = item
            .cost_usd
            .filter(|&c| c > 0.0)
            .map(format_cost_usd)
            .unwrap_or_else(|| "—".to_owned());

        let mut r = instant_interactive(
            row()
                .key(format!("usage-inst-row-{}", item.instance_id))
                .role("button")
                .cursor(cursor)
                .w_full()
                .min_h(44.0)
                .py(8.0)
                .px(4.0)
                .gap(12.0)
                .center_y()
                .radius(6.0)
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    if s.usage.instance_filter.as_deref() == Some(iid.as_str()) {
                        s.set_usage_instance_filter(None);
                    } else {
                        s.set_usage_instance_filter(Some(iid.clone()));
                    }
                })
                .child(
                    row()
                        .grow(1.6)
                        .shrink()
                        .min_w(0.0)
                        .gap(8.0)
                        .center_y()
                        .child(icons::agent_instance_icon(
                            agent_id_for_icon,
                            Some(&item.instance_id),
                            &item.display_name,
                            item.accent_color.as_deref(),
                            false,
                            16.0,
                            if selected { t.selected } else { t.content_bg },
                            t,
                        ))
                        .child(
                            text(item.display_name.clone())
                                .font(t.ty_caption)
                                .color(t.text_primary)
                                .truncate(),
                        ),
                )
                .child(
                    row()
                        .w(120.0)
                        .gap(8.0)
                        .center_y()
                        .child(el().grow(1.0).child(share_bar))
                        .child(
                            text(format!("{:.0}%", share.round()))
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .w(32.0),
                        ),
                )
                .child(
                    text(format_compact_tokens(item.total_tokens))
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .w(88.0),
                )
                .child(
                    text(format!("{:.1}%", (item.cache_hit_rate * 100.0).clamp(0.0, 100.0)))
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .w(76.0),
                )
                .child(
                    text(item.turns.to_string())
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .w(60.0),
                )
                .child(
                    text(cost_txt)
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .w(80.0),
                ),
        );
        if !selected {
            r = r.hover(t.hover).press(t.selected);
        }
        list = list.child(r);
    }

    list
}

fn build_by_model_table(state: &DesktopState, t: &PigcodeTheme) -> El {
    let cursor = t.interactive_cursor();
    let rows = state
        .usage
        .summary
        .as_ref()
        .map(|s| s.by_model.as_slice())
        .unwrap_or(&[]);
    if rows.is_empty() {
        return el()
            .w_full()
            .py(22.0)
            .child(text("该时间范围内暂无模型用量记录").font(t.ty_caption).color(t.text_muted));
    }

    let header_row = row()
        .w_full()
        .py(8.0)
        .gap(12.0)
        .center_y()
        .child(
            text("模型")
                .font(t.ty_small)
                .color(t.text_muted)
                .grow(1.8)
                .shrink()
                .min_w(0.0),
        )
        .child(text("输入").font(t.ty_small).color(t.text_muted).w(80.0))
        .child(text("输出").font(t.ty_small).color(t.text_muted).w(80.0))
        .child(text("缓存读取").font(t.ty_small).color(t.text_muted).w(84.0))
        .child(text("轮次").font(t.ty_small).color(t.text_muted).w(60.0))
        .child(text("估算费用").font(t.ty_small).color(t.text_muted).w(80.0));

    let mut list = col().w_full().child(header_row).child(hairline(t.hairline).w_full());
    for (idx, item) in rows.iter().enumerate() {
        if idx > 0 {
            list = list.child(hairline(t.hairline).w_full());
        }
        let selected = state.usage.model_filter.as_deref() == Some(item.model_id.as_str());
        let mid = item.model_id.clone();
        let cost_txt = item
            .cost_usd
            .filter(|&c| c > 0.0)
            .map(format_cost_usd)
            .unwrap_or_else(|| "—".to_owned());

        let mut r = instant_interactive(
            row()
                .key(format!("usage-model-row-{}", item.model_id))
                .role("button")
                .cursor(cursor)
                .w_full()
                .min_h(42.0)
                .py(8.0)
                .px(4.0)
                .gap(12.0)
                .center_y()
                .radius(6.0)
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    if s.usage.model_filter.as_deref() == Some(mid.as_str()) {
                        s.set_usage_model_filter(None);
                    } else {
                        s.set_usage_model_filter(Some(mid.clone()));
                    }
                })
                .child(
                    text(item.model_id.clone())
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate()
                        .grow(1.8)
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    text(format_compact_tokens(item.input_tokens))
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .w(80.0),
                )
                .child(
                    text(format_compact_tokens(item.output_tokens))
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .w(80.0),
                )
                .child(
                    text(format_compact_tokens(item.cached_input_tokens))
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .w(84.0),
                )
                .child(
                    text(item.turns.to_string())
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .w(60.0),
                )
                .child(
                    text(cost_txt)
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .w(80.0),
                ),
        );
        if !selected {
            r = r.hover(t.hover).press(t.selected);
        }
        list = list.child(r);
    }

    list
}

fn build_recent_logs_table(state: &DesktopState, t: &PigcodeTheme) -> El {
    let logs = state
        .usage
        .summary
        .as_ref()
        .map(|s| s.recent_logs.as_slice())
        .unwrap_or(&[]);
    if logs.is_empty() {
        return el()
            .w_full()
            .py(22.0)
            .child(text("该时间范围内暂无调用记录").font(t.ty_caption).color(t.text_muted));
    }

    let header_row = row()
        .w_full()
        .py(8.0)
        .gap(12.0)
        .center_y()
        .child(text("时间").font(t.ty_small).color(t.text_muted).w(82.0))
        .child(text("实例").font(t.ty_small).color(t.text_muted).w(124.0))
        .child(
            text("模型")
                .font(t.ty_small)
                .color(t.text_muted)
                .grow(1.4)
                .shrink()
                .min_w(0.0),
        )
        .child(text("输入 / 输出 / 缓存").font(t.ty_small).color(t.text_muted).w(168.0))
        .child(text("费用").font(t.ty_small).color(t.text_muted).w(68.0));

    let mut list = col().w_full().child(header_row).child(hairline(t.hairline).w_full());
    for (idx, log) in logs.iter().take(100).enumerate() {
        if idx > 0 {
            list = list.child(hairline(t.hairline).w_full());
        }
        let ts_label = chrono::DateTime::from_timestamp_millis(log.created_at_ms)
            .map(|dt| format_relative_timestamp(&dt.to_rfc3339()))
            .unwrap_or_else(|| "—".to_owned());
        let tok_summary = format!(
            "{} / {} / {}",
            format_compact_tokens(log.input_tokens),
            format_compact_tokens(log.output_tokens),
            format_compact_tokens(log.cached_input_tokens),
        );
        let cost_txt = log
            .cost_usd
            .filter(|&c| c > 0.0)
            .map(format_cost_usd)
            .unwrap_or_else(|| "—".to_owned());

        list = list.child(
            row()
                .key(format!("usage-log-row-{}", log.id))
                .w_full()
                .min_h(38.0)
                .py(7.0)
                .gap(12.0)
                .center_y()
                .child(text(ts_label).font(t.ty_small).color(t.text_muted).w(82.0))
                .child(
                    text(log.display_name.clone())
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .truncate()
                        .w(124.0),
                )
                .child(
                    text(log.model_id.clone())
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate()
                        .grow(1.4)
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    text(tok_summary)
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .w(168.0),
                )
                .child(text(cost_txt).font(t.ty_caption).color(t.text_primary).w(68.0)),
        );
    }

    list
}

fn usage_capsule_dropdown(
    key: &'static str,
    aria: &'static str,
    label_text: String,
    dot: Option<Color>,
    open: bool,
    t: &PigcodeTheme,
    on_press: fn(&mut DesktopState),
) -> El {
    let mut trigger = instant_interactive(
        row()
            .key(key)
            .role("button")
            .label(aria)
            .cursor(t.interactive_cursor())
            .h(32.0)
            .px(11.0)
            .gap(6.0)
            .center_y()
            .radius(16.0)
            .fill(if open { t.selected } else { t.content_bg })
            .border(0.5, t.control_border)
            .on_press(on_press),
    );
    if !open {
        trigger = trigger.hover(t.hover).press(t.selected);
    }
    if let Some(c) = dot {
        trigger = trigger.child(el().size(7.0, 7.0).radius(3.5).fill(c));
    }
    trigger
        .child(
            text(label_text)
                .font(t.ty_caption)
                .color(t.text_primary)
                .truncate()
                .max_w(160.0),
        )
        .child(icon(&icons::CHEVRON_DOWN, 12.0).color(t.text_muted))
}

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
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(&t.kit, surface, anchor_key, placement, 6.0));
}

fn dropdown_option_row(
    key: String,
    label: String,
    dot: Option<Color>,
    selected: bool,
    t: &PigcodeTheme,
    on_select: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let mut r = instant_interactive(
        row()
            .key(key)
            .role("menuitem")
            .cursor(t.interactive_cursor())
            .w_full()
            .h(30.0)
            .px(10.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(on_select),
    );
    if !selected {
        r = r.hover(t.hover).press(t.selected);
    }
    if let Some(c) = dot {
        r = r.child(el().size(7.0, 7.0).radius(3.5).fill(c));
    }
    r = r.child(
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
    if selected {
        r = r.child(icon(&icons::CHECK, 12.0).color(t.text_primary));
    }
    r
}

fn mount_instance_dropdown_popover(
    state: &DesktopState,
    agents: &[AgentInstanceOption],
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let cur = state.usage.instance_filter.as_deref();
    let mut body = col()
        .key("usage-instance-popover")
        .w(216.0)
        .max_h(280.0)
        .padding(6.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(dropdown_option_row(
            "usage-inst-opt-all".into(),
            "全部实例".into(),
            None,
            cur.is_none(),
            t,
            |s| s.set_usage_instance_filter(None),
        ));
    for inst in agents {
        let dot = inst
            .accent_color
            .as_deref()
            .and_then(parse_hex_rgb)
            .map(|(r, g, b)| hex_rgb(r, g, b));
        let iid = inst.id.clone();
        body = body.child(dropdown_option_row(
            format!("usage-inst-opt-{}", inst.id),
            inst.display_name.clone(),
            dot,
            cur == Some(inst.id.as_str()),
            t,
            move |s| s.set_usage_instance_filter(Some(iid.clone())),
        ));
    }
    mount_dropdown_surface(
        "usage-instance-filter",
        "usage-instance-scrim",
        Placement::BottomStart,
        body,
        t,
        layer,
    );
}

fn mount_model_dropdown_popover(
    state: &DesktopState,
    models: &[String],
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let cur = state.usage.model_filter.as_deref();
    let mut body = col()
        .key("usage-model-popover")
        .w(248.0)
        .max_h(280.0)
        .padding(6.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(dropdown_option_row(
            "usage-model-opt-all".into(),
            "全部模型".into(),
            None,
            cur.is_none(),
            t,
            |s| s.set_usage_model_filter(None),
        ));
    for mid in models {
        let mid_c = mid.clone();
        body = body.child(dropdown_option_row(
            format!("usage-model-opt-{mid}"),
            mid.clone(),
            None,
            cur == Some(mid.as_str()),
            t,
            move |s| s.set_usage_model_filter(Some(mid_c.clone())),
        ));
    }
    mount_dropdown_surface(
        "usage-model-filter",
        "usage-model-scrim",
        Placement::BottomStart,
        body,
        t,
        layer,
    );
}

fn mount_ring_dropdown_popover(
    state: &DesktopState,
    agents: &[AgentInstanceOption],
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let cur = state.usage_ring_instance_id.as_deref();
    let mut body = col()
        .key("usage-ring-popover")
        .w(232.0)
        .max_h(280.0)
        .padding(6.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(dropdown_option_row(
            "usage-ring-opt-auto".into(),
            "自动（当前会话 / 最低余量）".into(),
            None,
            cur.is_none(),
            t,
            |s| s.set_usage_ring_instance(None),
        ));
    for inst in agents {
        let dot = inst
            .accent_color
            .as_deref()
            .and_then(parse_hex_rgb)
            .map(|(r, g, b)| hex_rgb(r, g, b));
        let iid = inst.id.clone();
        body = body.child(dropdown_option_row(
            format!("usage-ring-opt-{}", inst.id),
            inst.display_name.clone(),
            dot,
            cur == Some(inst.id.as_str()),
            t,
            move |s| s.set_usage_ring_instance(Some(iid.clone())),
        ));
    }
    mount_dropdown_surface(
        "usage-ring-selector",
        "usage-ring-scrim",
        Placement::BottomEnd,
        body,
        t,
        layer,
    );
}
