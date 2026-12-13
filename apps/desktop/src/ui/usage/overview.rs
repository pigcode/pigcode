//! The overview shares one surface. The same metrics reflow into pairs when
//! the inspector, rail or larger text leaves too little room for four columns.
use super::*;
use crate::ui::settings::settings_group_card;

pub(super) fn build_hero_kpi_strip(
    state: &DesktopState,
    t: &PigcodeTheme,
    layout: UsageLayout,
) -> El {
    let kpi = state.usage.summary.as_ref().map(|s| &s.kpis);
    let (input, output, write, read) = usage_channel_colors(t.dark);
    let compact = layout.compact();
    let padding = if compact { 14.0 } else { 18.0 };
    let exact = kpi.map_or_else(
        || {
            if state.usage.loading {
                "正在加载…".into()
            } else {
                "暂无记录".into()
            }
        },
        |k| format!("{} tokens", format_int_commas(k.total_tokens)),
    );
    let total = metric(
        "usage-total",
        "总 Token",
        kpi.map(|k| format_compact_tokens(k.total_tokens)),
        &exact,
        t,
    );
    let cost_hint = kpi
        .and_then(|k| {
            k.estimated_cost_usd
                .filter(|_| k.total_turns > 0)
                .map(|usd| format!("平均每次 {}", format_usd_4(usd / k.total_turns as f64)))
        })
        .unwrap_or_else(|| "暂无定价".into());
    let cost = metric(
        "usage-cost",
        "估算费用",
        kpi.and_then(|k| k.estimated_cost_usd).map(format_cost_usd),
        &cost_hint,
        t,
    );
    let speed_hint = match kpi.and_then(|k| k.avg_latency_ms) {
        Some(latency) => {
            let elapsed = format_latency_short(latency.round() as u64);
            if let Some(first) = kpi.and_then(|k| k.avg_first_token_ms) {
                format!(
                    "耗时 {elapsed} · 首字 {}",
                    format_latency_short(first.round() as u64)
                )
            } else {
                format!("平均耗时 {elapsed}")
            }
        }
        None => "暂无耗时样本".into(),
    };
    let speed = metric(
        "usage-speed",
        "平均速率",
        kpi.and_then(|k| k.avg_output_tps).map(format_tps),
        &speed_hint,
        t,
    );
    let turns = metric(
        "usage-turns",
        "请求数",
        kpi.map(|k| format_int_commas(k.total_turns)),
        &active_range_button_label(state),
        t,
    );
    let group = || row().w_full().min_w(0.0).center_y().gap(padding);
    let divider = || el().w(0.5).h(44.0).fill(t.hairline);
    let top = if compact {
        col()
            .w_full()
            .gap(14.0)
            .child(group().child(total).child(divider()).child(cost))
            .child(group().child(speed).child(divider()).child(turns))
    } else {
        group()
            .child(total)
            .child(divider())
            .child(cost)
            .child(divider())
            .child(speed)
            .child(divider())
            .child(turns)
    };

    let channel = |label: &'static str, color, n: Option<u64>| {
        let value = n.map_or_else(|| "—".into(), format_compact_tokens);
        let mut cell = col().grow(1.0).shrink().min_w(0.0).gap(4.0);
        if let Some(n) = n {
            cell = cell.help(format!("{label} · {} tokens", format_int_commas(n)));
        }
        cell.child(
            row()
                .center_y()
                .gap(6.0)
                .child(el().size(6.0, 6.0).radius(3.0).fill(color))
                .child(text(label).font(t.ty_small).color(t.text_secondary)),
        )
        .child(
            text(value)
                .font(t.ty_ui_semibold)
                .color(t.text_primary)
                .truncate(),
        )
    };
    let fresh = channel("新增输入", input, kpi.map(|k| k.input_tokens));
    let out = channel("输出", output, kpi.map(|k| k.output_tokens));
    let writes = channel("缓存写入", write, kpi.map(|k| k.cache_creation_tokens));
    let reads = channel("缓存读取", read, kpi.map(|k| k.cached_input_tokens));

    let pct = kpi
        .filter(|k| k.input_tokens > 0 || k.cache_creation_tokens > 0 || k.cached_input_tokens > 0)
        .map(|k| (k.cache_hit_rate * 100.0).clamp(0.0, 100.0));
    let label = pct.map_or_else(|| "—".into(), |v| format!("{v:.1}%"));
    let track = || {
        build_remaining_quota_bar(
            pct.unwrap_or_default() as f32,
            None,
            read,
            t.text_muted.alpha(0.15),
            Color::TRANSPARENT,
            4.0,
        )
    };
    let rate = row()
        .center_y()
        .gap(8.0)
        .child(text("缓存命中率").font(t.ty_small).color(t.text_secondary))
        .child(if compact {
            el().grow(1.0).min_w(0.0).child(track())
        } else {
            el().grow(1.0)
        })
        .child(text(label).font(t.ty_cv_mono_sm).color(t.text_primary));
    let lower = if compact {
        let mut stack = col().w_full().gap(12.0);
        if layout.width < 355.0 * layout.scale {
            stack = stack
                .child(group().child(fresh).child(out))
                .child(group().child(writes).child(reads));
        } else {
            stack = stack.child(group().child(fresh).child(out).child(writes).child(reads));
        }
        stack.child(rate.w_full())
    } else {
        group()
            .child(fresh)
            .child(out)
            .child(writes)
            .child(reads)
            .child(
                col()
                    .grow(1.3)
                    .min_w(136.0 * layout.scale)
                    .gap(8.0)
                    .child(rate.w_full())
                    .child(track()),
            )
    };
    let body = col()
        .w_full()
        .min_w(0.0)
        .child(top.px(padding).py(16.0))
        .child(hairline(t.hairline))
        .child(lower.px(padding).py(13.0));
    settings_group_card(body, t).key("usage-hero-kpi-strip")
}

fn metric(
    key: &'static str,
    label: &'static str,
    value: Option<String>,
    caption: &str,
    t: &PigcodeTheme,
) -> El {
    let value = value.unwrap_or_else(|| "—".into());
    let number = TextStyle::new((t.ty_ui.size + 9.0).min(25.0), 600.0)
        .family(t.ty_ui.family)
        .features("'tnum' 1");
    col()
        .key(key)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(4.0)
        .help(format!("{label} {value} · {caption}"))
        .child(text(label).font(t.ty_caption).color(t.text_secondary))
        .child(text(value).font(number).color(t.text_primary).truncate())
        .child(
            text(caption.to_owned())
                .font(t.ty_small)
                .color(t.text_muted)
                .truncate(),
        )
}
