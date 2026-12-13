//! Model and instance tables share sorting, widths, interaction and numeric
//! alignment. Pair related figures when there is no room for every column.
use super::*;

struct Breakdown<'a> {
    id: &'a str,
    name: &'a str,
    instance: Option<&'a UsageInstanceBreakdown>,
    tokens: u64,
    turns: u64,
    tps: Option<f64>,
    cost: Option<f64>,
    share: f64,
    amounts: Amounts,
}

enum Amounts {
    Model {
        input: String,
        output: String,
        cache: String,
    },
    Instance {
        total: String,
        hit_rate: String,
    },
}

pub(super) fn table(state: &DesktopState, t: &PigcodeTheme, layout: UsageLayout) -> El {
    let Some(summary) = &state.usage.summary else {
        return build_table_empty(
            if state.usage.error.is_some() {
                "无法汇总用量，请刷新重试"
            } else {
                "正在汇总用量…"
            },
            t,
        );
    };
    let by_model = state.usage.detail_tab == UsageDetailTab::ByModel;
    let mut rows: Vec<Breakdown<'_>> = if by_model {
        summary
            .by_model
            .iter()
            .map(|m| Breakdown {
                id: &m.model_id,
                name: &m.model_id,
                instance: None,
                tokens: m.total_tokens,
                turns: m.turns,
                tps: m.avg_output_tps,
                cost: m.cost_usd,
                share: 100.0 * m.total_tokens as f64 / summary.kpis.total_tokens.max(1) as f64,
                amounts: Amounts::Model {
                    input: format_compact_tokens(m.input_tokens),
                    output: format_compact_tokens(m.output_tokens),
                    cache: format!(
                        "{} / {}",
                        format_compact_tokens(m.cached_input_tokens),
                        format_compact_tokens(m.cache_creation_tokens)
                    ),
                },
            })
            .collect()
    } else {
        summary
            .by_instance
            .iter()
            .map(|inst| Breakdown {
                id: &inst.instance_id,
                name: &inst.display_name,
                instance: Some(inst),
                tokens: inst.total_tokens,
                turns: inst.turns,
                tps: inst.avg_output_tps,
                cost: inst.cost_usd,
                share: inst.share_percent,
                amounts: Amounts::Instance {
                    total: format_compact_tokens(inst.total_tokens),
                    hit_rate: format!("{:.1}%", 100.0 * inst.cache_hit_rate),
                },
            })
            .collect()
    };
    if rows.is_empty() {
        return build_table_empty("当前筛选范围内暂无用量记录", t);
    }
    rows.sort_by(|a, b| match state.usage.agg_sort_by {
        UsageAggSortBy::Tokens => b.tokens.cmp(&a.tokens),
        UsageAggSortBy::Cost => b.cost.unwrap_or(-1.0).total_cmp(&a.cost.unwrap_or(-1.0)),
        UsageAggSortBy::Turns => b.turns.cmp(&a.turns),
        UsageAggSortBy::Speed => b.tps.unwrap_or(-1.0).total_cmp(&a.tps.unwrap_or(-1.0)),
    });
    let compact = layout.width < 810.0 * layout.scale;
    let share_width = 104.0 * layout.scale;
    let name_label = if by_model { "模型" } else { "实例" };
    let numeric_columns: &[(&str, f32)] = match (compact, by_model) {
        (true, true) => &[
            ("输入 / 输出", 145.0),
            ("速率 / 请求", 116.0),
            ("费用", 78.0),
        ],
        (true, false) => &[
            ("总量 / 缓存命中", 145.0),
            ("速率 / 请求", 116.0),
            ("费用", 78.0),
        ],
        (false, true) => &[
            ("净输入", 68.0),
            ("缓存读 / 写", 120.0),
            ("输出", 64.0),
            ("平均速率", 96.0),
            ("请求", 60.0),
            ("估算费用", 78.0),
        ],
        (false, false) => &[
            ("总 Token", 92.0),
            ("缓存命中", 78.0),
            ("平均速率", 96.0),
            ("请求", 64.0),
            ("估算费用", 82.0),
        ],
    };
    let column = |i: usize| el().w(numeric_columns[i].1 * layout.scale).justify_end();
    let line = || {
        row()
            .w_full()
            .min_w(0.0)
            .px(8.0)
            .py(7.0)
            .gap(10.0)
            .center_y()
    };
    let mut header = line().child(
        text(name_label)
            .font(t.ty_small)
            .color(t.text_muted)
            .grow(1.0),
    );
    if !compact {
        header = header.child(
            el().w(share_width)
                .child(text("占比").font(t.ty_small).color(t.text_muted)),
        );
    }
    for (i, (label, _)) in numeric_columns.iter().enumerate() {
        header = header.child(column(i).child(text(*label).font(t.ty_small).color(t.text_muted)));
    }
    let mut list = col().w_full().min_w(0.0).child(header);
    for (idx, entry) in rows.into_iter().enumerate() {
        let current = if by_model {
            &state.usage.model_filter
        } else {
            &state.usage.instance_filter
        };
        let selected = current.as_deref() == Some(entry.id);
        let id = entry.id.to_owned();
        let key = if by_model {
            format!("usage-model-row-{idx}")
        } else {
            format!("usage-inst-row-{idx}")
        };
        let mut item = instant_interactive(
            line()
                .key(key)
                .role("button")
                .help(entry.name.to_owned())
                .min_h(44.0)
                .radius(6.0)
                .cursor(t.interactive_cursor())
                .on_press(move |s: &mut DesktopState| {
                    let next = (!selected).then(|| id.clone());
                    if by_model {
                        s.set_usage_model_filter(next)
                    } else {
                        s.set_usage_instance_filter(next)
                    }
                }),
        );
        item = if selected {
            item.fill(t.selected)
        } else {
            item.hover(t.hover).press(t.selected)
        };
        let mut title = row().w_full().gap(8.0).center_y();
        let color = if let Some(inst) = entry.instance {
            title = title.child(icons::agent_brand_icon(
                &inst.provider_kind,
                Some(entry.id),
                entry.name,
                15.0,
                t,
            ));
            instance_chart_color(&inst.provider_kind, inst.accent_color.as_deref(), t.dark)
        } else {
            t.primary_bg
        };
        title = title.child(
            text(entry.name.to_owned())
                .font(t.ty_caption)
                .color(t.text_primary)
                .truncate()
                .min_w(0.0)
                .shrink(),
        );
        let share = build_share_cell(entry.share, color, share_width, t);
        let identity = col().grow(1.0).shrink().min_w(0.0).gap(4.0).child(title);
        let speed = entry.tps.map_or_else(|| "—".into(), format_tps);
        let requests = format_int_commas(entry.turns);
        let cost = entry.cost.map_or_else(|| "未定价".into(), format_cost_usd);
        let number = |v: String| {
            text(v.clone())
                .help(v)
                .font(t.ty_caption)
                .color(t.text_primary)
                .truncate()
        };
        if compact {
            let pair = |a: String, b: String| {
                col().gap(3.0).items_end().child(number(a)).child(
                    text(b.clone())
                        .help(b)
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate(),
                )
            };
            let amounts = match entry.amounts {
                Amounts::Model {
                    input,
                    output,
                    cache,
                } => pair(format!("{input} / {output}"), format!("缓存 {cache}")),
                Amounts::Instance { total, hit_rate } => pair(total, hit_rate),
            };
            item = item
                .child(identity.child(share))
                .child(column(0).child(amounts))
                .child(column(1).child(pair(speed, format!("{requests} 次"))));
        } else {
            item = item.child(identity).child(share);
            let (first, second, third) = match entry.amounts {
                Amounts::Model {
                    input,
                    output,
                    cache,
                } => (input, cache, Some(output)),
                Amounts::Instance { total, hit_rate } => (total, hit_rate, None),
            };
            for (i, amount) in [first, second]
                .into_iter()
                .chain(third)
                .chain([speed, requests])
                .enumerate()
            {
                item = item.child(column(i).child(number(amount)));
            }
        }
        item = item.child(column(numeric_columns.len() - 1).child(number(cost)));
        list = list.child(hairline(t.hairline)).child(item);
    }
    list
}
