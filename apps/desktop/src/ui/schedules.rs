//! Home「定时任务」page (`HomeView::Schedules`), visually aligned with `pigcode-electron`
//! (`SchedulesPage`, `ScheduleCard`, `ScheduleEditor`, `ScheduleRuleField`, `ScheduleHistory`,
//! `ScheduleConfirmDialog`) and backed 100% by Host's durable `BotRoutineScheduler`.

use chrono::{DateTime, Duration, Local, Utc};
use pigcode_protocol::{
    BotRoutineRunStatus, BotRoutineRunSummary, BotRoutineSessionMode, BotRoutineSummary,
    BotRoutineTriggerKind, BotSummary,
};
use rune::{Color, Cursor, El, Icon, ScrollSpec, col, el, hairline, icon, row, text};
use rune_kit::{Placement, Switch, TextArea, TextInput, popover, scrim};

use crate::state::{
    DesktopState, HOME_SCHEDULE_TEMPLATES, HomeScheduleConfirm, HomeScheduleEditorTab,
    HomeScheduleFilter, HomeScheduleFrequency, HomeSchedulePopover, HomeScheduleStatus,
    HomeScheduleTemplate, HomeSchedulesViewMode, SCHEDULE_PRESETS, SCHEDULE_WEEKDAYS,
    SettingsSection, format_routine_schedule_label, format_schedule_weekdays,
    is_scheduled_assistant_slug, schedule_label_for_secs,
};
use crate::ui::icons;
use crate::ui::settings::instant_interactive;
use crate::ui::theme::{HostDotColor, PigcodeTheme};
use crate::ui::thread::build_main_layout_controls;

pub fn build_schedules_view(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let top_bar = row()
        .key("schedules-header")
        .w_full()
        .h(36.0)
        .px(12.0)
        .gap(4.0)
        .center_y()
        .child(el().grow(1.0))
        .child(build_main_layout_controls(state, t));

    let body = match &state.home_schedules.mode {
        HomeSchedulesViewMode::List => build_schedules_list_view(state, t, layer),
        HomeSchedulesViewMode::Create => build_schedule_editor_view(state, None, t, layer),
        HomeSchedulesViewMode::Edit {
            host_id,
            bot_id,
            routine_id,
        } => {
            let found = state.store.bots().bot(host_id, bot_id).and_then(|bot| {
                state
                    .store
                    .bots()
                    .routines_for_bot(host_id, bot_id)
                    .iter()
                    .find(|r| &r.id == routine_id)
                    .map(|r| (bot, r))
            });
            if let Some((bot, routine)) = found {
                build_schedule_editor_view(state, Some((bot, routine)), t, layer)
            } else {
                build_schedules_list_view(state, t, layer)
            }
        }
    };

    mount_schedule_confirm_dialog(state, t, layer);

    col()
        .key("home-schedules-view")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .instant_changes()
        .child(top_bar)
        .child(
            col()
                .key("home-schedules-scroll")
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .items_center()
                .px(32.0)
                .py(28.0)
                .child(body),
        )
}

// ---------------------------------------------------------------------------
// List + Templates View (`settings-schedules-light/dark.png`)
// ---------------------------------------------------------------------------

fn build_schedules_list_view(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let cursor = t.interactive_cursor();
    let all_entries = state.home_schedule_entries();
    let has_schedules = !all_entries.is_empty();
    let filter = state.home_schedules.filter;
    let visible: Vec<(&BotSummary, &BotRoutineSummary)> = all_entries
        .iter()
        .copied()
        .filter(|(_, r)| filter.matches(HomeScheduleStatus::of(r)))
        .collect();
    let two_col = state.main_col_width <= 0.0 || state.main_col_width >= 660.0;
    let multi_host = state.hosts.len() >= 2;

    let refresh_btn = instant_interactive(
        el().key("schedules-refresh-btn")
            .role("button")
            .label("刷新")
            .help("刷新")
            .size(32.0, 32.0)
            .radius(16.0)
            .center()
            .cursor(cursor)
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| {
                s.refresh_home_schedules();
            })
            .child(icon(&icons::REFRESH, 14.0).color(t.text_secondary)),
    );

    let new_btn = instant_interactive(
        row()
            .key("schedules-new-btn")
            .role("button")
            .label("新建任务")
            .h(34.0)
            .px(14.0)
            .gap(6.0)
            .center_y()
            .radius(17.0)
            .fill(t.primary_bg)
            .cursor(cursor)
            .on_press(|s: &mut DesktopState| {
                s.open_new_home_schedule_form();
            })
            .child(icon(&icons::PLUS, 13.0).color(t.primary_fg))
            .child(text("新建任务").font(t.ty_caption).color(t.primary_fg)),
    );

    let page_head = row()
        .key("schedules-page-head")
        .w_full()
        .gap(16.0)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(4.0)
                .child(text("定时任务").font(t.ty_page_title).color(t.text_primary))
                .child(
                    text(if has_schedules {
                        "到点自动让 Agent 干活，每次的结果都在会话里"
                    } else {
                        "还没有定时任务"
                    })
                    .font(t.ty_caption)
                    .color(t.text_muted),
                ),
        )
        .child(row().gap(8.0).center_y().child(refresh_btn).child(new_btn));

    let mut content = col()
        .key("schedules-list-content")
        .w_full()
        .min_w(0.0)
        .gap(0.0);
    if !state.appearance.full_width_page {
        content = content.max_w(780.0);
    }
    content = content.child(page_head);

    // Local ESTOP alert strip if engaged.
    if let Some(local_hid) = state.local_host_id.as_ref()
        && state
            .store
            .bots()
            .estop_for_host(local_hid)
            .is_some_and(|e| e.engaged)
    {
        let estop_hid = local_hid.clone();
        let release_btn = instant_interactive(
            el().key("schedules-estop-release")
                .role("button")
                .h(28.0)
                .px(12.0)
                .radius(14.0)
                .center()
                .border(0.5, t.control_border)
                .cursor(cursor)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.set_host_estop(estop_hid.clone(), false, None);
                })
                .child(text("解除急停").font(t.ty_caption).color(t.text_primary)),
        );
        content = content.child(
            el().key("schedules-estop-wrap").w_full().pt(16.0).child(
                row()
                    .key("schedules-estop-banner")
                    .w_full()
                    .px(16.0)
                    .py(12.0)
                    .gap(12.0)
                    .center_y()
                    .radius(12.0)
                    .fill(card_bg(t))
                    .border(0.5, t.danger.alpha(0.35))
                    .child(icon(&icons::ALERT_CIRCLE, 15.0).color(t.danger))
                    .child(
                        text("本地主机已开启全局急停 (ESTOP)，后台定时任务当前暂停触发")
                            .font(t.ty_caption)
                            .color(t.danger)
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0),
                    )
                    .child(release_btn),
            ),
        );
    }

    if has_schedules {
        // Status filter pills (`全部 | 已开启 | 已暂停 | 已结束`).
        let mut filter_row = row()
            .key("schedules-filter")
            .w_full()
            .pt(18.0)
            .gap(8.0)
            .center_y()
            .flex_wrap();
        for f in [
            HomeScheduleFilter::All,
            HomeScheduleFilter::Active,
            HomeScheduleFilter::Paused,
            HomeScheduleFilter::Completed,
        ] {
            let active = filter == f;
            let key = match f {
                HomeScheduleFilter::All => "schedules-filter-all",
                HomeScheduleFilter::Active => "schedules-filter-active",
                HomeScheduleFilter::Paused => "schedules-filter-paused",
                HomeScheduleFilter::Completed => "schedules-filter-completed",
            };
            let mut pill = el()
                .key(key)
                .role("button")
                .label(f.label())
                .h(28.0)
                .px(12.0)
                .radius(14.0)
                .center()
                .cursor(cursor)
                .fill(if active {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.home_schedules.filter = f;
                    s.home_schedules.open_popover = None;
                })
                .child(text(f.label()).font(t.ty_caption).color(if active {
                    t.text_primary
                } else {
                    t.text_muted
                }));
            if !active {
                pill = pill.hover(t.hover).press(t.selected);
            }
            filter_row = filter_row.child(instant_interactive(pill));
        }
        content = content.child(filter_row);

        // "我的任务" section + 2-column card grid.
        let mut mine_section = col()
            .key("schedules-mine")
            .w_full()
            .pt(20.0)
            .gap(10.0)
            .child(
                el().key("schedules-mine-title")
                    .pl(4.0)
                    .child(text("我的任务").font(t.ty_small).color(t.text_muted)),
            );

        if visible.is_empty() {
            mine_section = mine_section.child(
                el().key("schedules-filter-empty")
                    .w_full()
                    .py(36.0)
                    .center()
                    .child(
                        text("没有这样的任务")
                            .font(t.ty_caption)
                            .color(t.text_muted),
                    ),
            );
        } else {
            let cards: Vec<El> = visible
                .into_iter()
                .map(|(bot, routine)| {
                    build_schedule_card(bot, routine, multi_host, state, t, layer)
                })
                .collect();
            mine_section =
                mine_section.child(build_card_grid("schedules-mine-grid", cards, two_col));
        }
        content = content.child(mine_section);
        content = content.child(
            el().key("schedules-divider-wrap")
                .w_full()
                .py(24.0)
                .child(hairline(t.hairline).w_full()),
        );
    } else {
        content = content.child(
            el().key("schedules-empty-state")
                .w_full()
                .h(18.0)
                .a11y_hidden(),
        );
    }

    // "从模板开始" 2x2 starter template grid (always visible, exact match to `pigcode-electron`).
    let template_cards: Vec<El> = HOME_SCHEDULE_TEMPLATES
        .iter()
        .map(|tpl| build_template_card(tpl, t))
        .collect();
    let templates_section = col()
        .key("schedules-templates")
        .w_full()
        .gap(10.0)
        .child(
            el().key("schedules-templates-title")
                .pl(4.0)
                .child(text("从模板开始").font(t.ty_small).color(t.text_muted)),
        )
        .child(build_card_grid(
            "schedules-templates-grid",
            template_cards,
            two_col,
        ));
    content = content.child(templates_section);

    // Bottom info card mirroring the quiet bottom block in `settings-schedules-light/dark.png`,
    // honestly surfacing Host background daemon scheduling + direct jump to Daemon settings.
    let daemon_btn = instant_interactive(
        el().key("schedules-open-daemon-btn")
            .role("button")
            .label("守护进程设置")
            .h(28.0)
            .px(12.0)
            .radius(14.0)
            .center()
            .border(0.5, t.control_border)
            .cursor(cursor)
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| {
                s.open_settings(SettingsSection::Daemon);
            })
            .child(text("守护进程").font(t.ty_caption).color(t.text_primary)),
    );
    let daemon_card = el().key("schedules-daemon-wrap").w_full().pt(20.0).child(
        row()
            .key("schedules-daemon-card")
            .w_full()
            .px(16.0)
            .py(14.0)
            .gap(16.0)
            .center_y()
            .radius(12.0)
            .fill(card_bg(t))
            .border(0.5, t.control_border)
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(4.0)
                    .child(
                        text("主机后台持久化调度")
                            .font(t.ty_ui_medium)
                            .color(t.text_primary),
                    )
                    .child(
                        text("任务保存在主机守护进程中，关闭窗口后也会按计划准时执行。主机休眠期间错过的任务会按配置补跑或跳过。")
                            .font(t.ty_caption)
                            .color(t.text_muted)
                            .w_full()
                            .wrap(),
                    ),
            )
            .child(daemon_btn),
    );
    content = content.child(daemon_card);

    content
}

fn build_card_grid(key: &'static str, cards: Vec<El>, two_col: bool) -> El {
    let mut grid = col().key(key).w_full().gap(12.0);
    if !two_col {
        for card in cards {
            grid = grid.child(card);
        }
        return grid;
    }
    let mut iter = cards.into_iter();
    let mut row_idx = 0usize;
    while let Some(first) = iter.next() {
        let mut r = row()
            .key(format!("{key}-row-{row_idx}"))
            .w_full()
            .gap(12.0)
            .child(el().w(0.0).grow(1.0).shrink().min_w(0.0).child(first));
        if let Some(second) = iter.next() {
            r = r.child(el().w(0.0).grow(1.0).shrink().min_w(0.0).child(second));
        } else {
            r = r.child(el().w(0.0).grow(1.0).shrink().min_w(0.0).a11y_hidden());
        }
        grid = grid.child(r);
        row_idx += 1;
    }
    grid
}

fn build_schedule_card(
    bot: &BotSummary,
    routine: &BotRoutineSummary,
    multi_host: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let cursor = t.interactive_cursor();
    let status = HomeScheduleStatus::of(routine);
    let title = if routine.name.trim().is_empty() {
        "没有名字的任务".to_owned()
    } else {
        routine.name.clone()
    };
    let rule_label =
        format_routine_schedule_label(routine.trigger_kind, routine.schedule_spec.as_deref());
    let when_text = if status == HomeScheduleStatus::Active
        && let Some(ref next) = routine.next_run_at
    {
        format!("{rule_label} · 下次 {}", format_home_schedule_time(next))
    } else {
        rule_label
    };
    let runs_count = state
        .store
        .bots()
        .routine_runs_for_bot(&bot.host_id, &bot.id)
        .iter()
        .filter(|run| run.routine_id == routine.id)
        .count();

    let menu_anchor_key = format!("schedule-card-menu-{}", routine.id.0);
    let menu_open = state.home_schedules.open_popover
        == Some(HomeSchedulePopover::CardMenu {
            host_id: bot.host_id.clone(),
            bot_id: bot.id.clone(),
            routine_id: routine.id.clone(),
        });

    if menu_open {
        mount_card_overflow_menu(bot, routine, &menu_anchor_key, t, layer);
    }

    let edit_h1 = bot.host_id.clone();
    let edit_b1 = bot.id.clone();
    let edit_r1 = routine.clone();
    let edit_h2 = bot.host_id.clone();
    let edit_b2 = bot.id.clone();
    let edit_r2 = routine.clone();
    let menu_h = bot.host_id.clone();
    let menu_b = bot.id.clone();
    let menu_r = routine.id.clone();

    let mut menu_btn = el()
        .key(menu_anchor_key)
        .role("button")
        .label(format!("{title} 的更多操作"))
        .help("更多操作")
        .size(26.0, 26.0)
        .radius(13.0)
        .center()
        .cursor(cursor)
        .fill(if menu_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut DesktopState| {
            let target = HomeSchedulePopover::CardMenu {
                host_id: menu_h.clone(),
                bot_id: menu_b.clone(),
                routine_id: menu_r.clone(),
            };
            if s.home_schedules.open_popover.as_ref() == Some(&target) {
                s.home_schedules.open_popover = None;
            } else {
                s.home_schedules.open_popover = Some(target);
            }
        })
        .child(icon(&icons::MORE_HORIZONTAL, 14.0).color(if menu_open {
            t.text_primary
        } else {
            t.text_muted
        }));
    if !menu_open {
        menu_btn = menu_btn.hover(t.hover).press(t.selected);
    }

    let title_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            el().key(format!("schedule-card-open-{}", routine.id.0))
                .role("button")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .cursor(cursor)
                .on_press(move |s: &mut DesktopState| {
                    s.edit_home_schedule(edit_h1.clone(), edit_b1.clone(), &edit_r1);
                })
                .child(
                    text(title)
                        .font(t.ty_ui_medium)
                        .color(if status == HomeScheduleStatus::Completed {
                            t.text_muted
                        } else {
                            t.text_primary
                        })
                        .truncate(),
                ),
        )
        .child(instant_interactive(menu_btn));

    let prompt_preview = el()
        .key(format!("schedule-card-body-{}", routine.id.0))
        .role("button")
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(36.0)
        .cursor(cursor)
        .on_press(move |s: &mut DesktopState| {
            s.edit_home_schedule(edit_h2.clone(), edit_b2.clone(), &edit_r2);
        })
        .child(
            text(truncate_two_lines(&routine.prompt, 58))
                .font(t.ty_caption)
                .color(t.text_muted)
                .w_full()
                .wrap(),
        );

    let mut foot = row().w_full().min_w(0.0).gap(5.0).center_y();
    if multi_host {
        let host_name = state
            .host_meta(&bot.host_id.0)
            .map(|h| h.name.clone())
            .unwrap_or_else(|| bot.host_id.0.clone());
        let dot_color = host_dot_color_for(state, &bot.host_id.0, t);
        foot = foot.child(
            row()
                .h(22.0)
                .px(6.0)
                .gap(4.0)
                .center_y()
                .radius(6.0)
                .fill(t.field_bg)
                .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color))
                .child(
                    text(host_name)
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .max_w(84.0)
                        .truncate(),
                ),
        );
    } else if !is_scheduled_assistant_slug(&bot.slug) {
        foot = foot.child(
            el().h(22.0)
                .px(6.0)
                .radius(6.0)
                .center_y()
                .fill(t.field_bg)
                .child(
                    text(bot.name.clone())
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .max_w(84.0)
                        .truncate(),
                ),
        );
    }

    if status != HomeScheduleStatus::Active {
        let st_color = if status == HomeScheduleStatus::Paused {
            t.warning
        } else {
            t.text_muted
        };
        let st_icon = if status == HomeScheduleStatus::Paused {
            &icons::PAUSE
        } else {
            &icons::CHECK
        };
        foot = foot.child(
            row()
                .gap(4.0)
                .center_y()
                .child(icon(st_icon, 11.5).color(st_color))
                .child(text(status.label()).font(t.ty_small).color(st_color)),
        );
    }

    let (when_bg, when_fg) = if status == HomeScheduleStatus::Active {
        (t.diff_add_bg, t.success)
    } else {
        (t.field_bg, t.text_muted)
    };
    foot = foot
        .child(
            row()
                .shrink()
                .min_w(0.0)
                .h(22.0)
                .px(6.0)
                .gap(4.0)
                .center_y()
                .radius(6.0)
                .fill(when_bg)
                .child(icon(&icons::CLOCK, 11.0).color(when_fg))
                .child(text(when_text).font(t.ty_small).color(when_fg).truncate()),
        )
        .child(el().grow(1.0).min_w(0.0))
        .child(
            el().h(22.0)
                .px(6.0)
                .radius(6.0)
                .center_y()
                .fill(t.field_bg)
                .child(
                    text(format!("跑了 {runs_count} 次"))
                        .font(t.ty_small)
                        .color(t.text_muted),
                ),
        );

    let mut card = col()
        .key(format!("schedule-row-{}", routine.id.0))
        .w_full()
        .min_w(0.0)
        .min_h(132.0)
        .padding(16.0)
        .gap(10.0)
        .radius(12.0)
        .clip_rounded(12.0)
        .fill(if menu_open { t.hover } else { card_bg(t) })
        .border(0.5, t.control_border)
        .child(title_row)
        .child(prompt_preview)
        .child(foot);
    if status != HomeScheduleStatus::Completed && !menu_open {
        card = card.hover(t.hover);
    }
    instant_interactive(card)
}

fn build_template_card(tpl: &'static HomeScheduleTemplate, t: &PigcodeTheme) -> El {
    let cursor = t.interactive_cursor();
    let tpl_icon: &'static Icon = match tpl.id {
        "standup" => &icons::TARGET,
        "risk" => &icons::ACTIVITY,
        "release" => &icons::FILE_TEXT,
        _ => &icons::LIST_CHECKS,
    };
    instant_interactive(
        col()
            .key(format!("schedule-template-{}", tpl.id))
            .role("button")
            .label(format!("用「{}」新建", tpl.title))
            .w_full()
            .min_w(0.0)
            .min_h(128.0)
            .padding(16.0)
            .gap(10.0)
            .radius(12.0)
            .clip_rounded(12.0)
            .fill(card_bg(t))
            .border(0.5, t.control_border)
            .cursor(cursor)
            .hover(t.hover)
            .press(t.selected)
            .on_press(move |s: &mut DesktopState| {
                s.open_home_schedule_from_template(tpl);
            })
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        el().size(24.0, 24.0)
                            .radius(6.0)
                            .center()
                            .fill(t.field_bg)
                            .border(0.5, t.hairline)
                            .child(icon(tpl_icon, 13.0).color(t.text_secondary)),
                    )
                    .child(text(tpl.title).font(t.ty_ui_medium).color(t.text_primary)),
            )
            .child(
                el().w_full().min_w(0.0).grow(1.0).child(
                    text(tpl.prompt)
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .w_full()
                        .wrap(),
                ),
            )
            .child(
                row()
                    .gap(5.0)
                    .center_y()
                    .child(icon(&icons::CLOCK, 12.0).color(t.text_muted))
                    .child(text(tpl.when_label).font(t.ty_small).color(t.text_muted)),
            ),
    )
}

fn mount_card_overflow_menu(
    bot: &BotSummary,
    routine: &BotRoutineSummary,
    anchor_key: &str,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let status = HomeScheduleStatus::of(routine);
    let rid = routine.id.clone();
    let hid = bot.host_id.clone();
    let bid = bot.id.clone();

    layer.push(
        scrim::<DesktopState>("schedule-card-menu-scrim", |s| {
            s.home_schedules.open_popover = None;
        })
        .fill(Color::TRANSPARENT),
    );

    let run_h = hid.clone();
    let run_b = bid.clone();
    let run_r = rid.clone();
    let edit_h = hid.clone();
    let edit_b = bid.clone();
    let edit_routine = routine.clone();
    let tog_h = hid.clone();
    let tog_b = bid.clone();
    let tog_r = rid.clone();
    let next_enabled = !routine.enabled;
    let del_h = hid;
    let del_b = bid;
    let del_r = rid.clone();

    let mut body = col()
        .key("schedule-card-menu-body")
        .w(164.0)
        .padding(4.0)
        .gap(2.0)
        .child(popover_menu_row(
            format!("schedule-menu-run-{}", rid.0),
            Some(&icons::PLAY),
            "现在运行",
            false,
            false,
            t,
            move |s| s.run_home_schedule_now(run_h.clone(), run_b.clone(), run_r.clone()),
        ))
        .child(popover_menu_row(
            format!("schedule-menu-edit-{}", rid.0),
            Some(&icons::PENCIL),
            "编辑",
            false,
            false,
            t,
            move |s| s.edit_home_schedule(edit_h.clone(), edit_b.clone(), &edit_routine),
        ));

    if status != HomeScheduleStatus::Completed {
        body = body.child(popover_menu_row(
            format!("schedule-menu-toggle-{}", rid.0),
            Some(if routine.enabled {
                &icons::PAUSE
            } else {
                &icons::PLAY
            }),
            if routine.enabled { "暂停" } else { "恢复" },
            false,
            false,
            t,
            move |s| {
                s.toggle_home_schedule(tog_h.clone(), tog_b.clone(), tog_r.clone(), next_enabled)
            },
        ));
    }

    body = body
        .child(el().w_full().py(3.0).child(hairline(t.hairline).w_full()))
        .child(popover_menu_row(
            format!("schedule-menu-delete-{}", rid.0),
            Some(&icons::TRASH),
            "删除",
            false,
            true,
            t,
            move |s| {
                s.home_schedules.open_popover = None;
                s.home_schedules.confirm = Some(HomeScheduleConfirm::Delete {
                    host_id: del_h.clone(),
                    bot_id: del_b.clone(),
                    routine_id: del_r.clone(),
                });
            },
        ));

    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        anchor_key,
        Placement::BottomEnd,
        4.0,
    ));
}

// ---------------------------------------------------------------------------
// Create / Edit Sub-Page (`schedule-create-light/dark.png`)
// ---------------------------------------------------------------------------

fn build_schedule_editor_view(
    state: &DesktopState,
    editing: Option<(&BotSummary, &BotRoutineSummary)>,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let cursor = t.interactive_cursor();
    let is_edit = editing.is_some();
    let form = &state.home_schedules.form;

    // Breadcrumb: `< 定时任务` (and `/ {title}` when editing).
    let mut crumbs = row()
        .key("schedules-editor-crumbs")
        .w_full()
        .gap(6.0)
        .center_y()
        .child(instant_interactive(
            row()
                .key("schedules-editor-back")
                .role("button")
                .label("返回定时任务")
                .h(24.0)
                .px(4.0)
                .gap(4.0)
                .center_y()
                .radius(6.0)
                .cursor(cursor)
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    s.request_home_schedule_back();
                })
                .child(icon(&icons::CHEVRON_LEFT, 13.0).color(t.text_muted))
                .child(text("定时任务").font(t.ty_caption).color(t.text_muted)),
        ));
    if let Some((_, routine)) = editing {
        let crumb_name = if routine.name.trim().is_empty() {
            "没有名字的任务"
        } else {
            routine.name.as_str()
        };
        crumbs = crumbs
            .child(text("/").font(t.ty_caption).color(t.text_muted))
            .child(
                text(crumb_name)
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .truncate(),
            );
    }

    // Header (`新建任务` / `编辑任务`, plus `现在运行` + `...` when editing).
    let mut head_actions = row().gap(8.0).center_y();
    if let Some((bot, routine)) = editing {
        let run_h = bot.host_id.clone();
        let run_b = bot.id.clone();
        let run_r = routine.id.clone();
        let more_open = state.home_schedules.open_popover == Some(HomeSchedulePopover::EditorMore);
        if more_open {
            mount_editor_more_menu(bot, routine, t, layer);
        }
        let run_btn = instant_interactive(
            row()
                .key("schedule-editor-run-now")
                .role("button")
                .label("现在运行")
                .h(34.0)
                .px(14.0)
                .gap(6.0)
                .center_y()
                .radius(17.0)
                .border(0.5, t.control_border)
                .cursor(cursor)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.run_home_schedule_now(run_h.clone(), run_b.clone(), run_r.clone());
                })
                .child(icon(&icons::PLAY, 12.0).color(t.text_primary))
                .child(text("现在运行").font(t.ty_caption).color(t.text_primary)),
        );
        let mut more_btn = el()
            .key("schedule-editor-more")
            .role("button")
            .label("更多操作")
            .size(34.0, 34.0)
            .radius(17.0)
            .center()
            .cursor(cursor)
            .fill(if more_open {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(|s: &mut DesktopState| {
                if s.home_schedules.open_popover == Some(HomeSchedulePopover::EditorMore) {
                    s.home_schedules.open_popover = None;
                } else {
                    s.home_schedules.open_popover = Some(HomeSchedulePopover::EditorMore);
                }
            })
            .child(icon(&icons::MORE_HORIZONTAL, 15.0).color(t.text_secondary));
        if !more_open {
            more_btn = more_btn.hover(t.hover).press(t.selected);
        }
        head_actions = head_actions
            .child(run_btn)
            .child(instant_interactive(more_btn));
    }

    let page_head = row()
        .key("schedule-editor-head")
        .w_full()
        .gap(16.0)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text(if is_edit {
                        "编辑任务"
                    } else {
                        "新建任务"
                    })
                    .font(t.ty_page_title)
                    .color(t.text_primary),
                )
                .child(
                    text(if is_edit {
                        "改时间、要做的事和运行方式"
                    } else {
                        "每次到点，都会在项目里开一个新会话"
                    })
                    .font(t.ty_caption)
                    .color(t.text_muted),
                ),
        )
        .child(head_actions);

    let mut page = col()
        .key("schedule-editor-page")
        .w_full()
        .min_w(0.0)
        .gap(16.0)
        .child(crumbs)
        .child(page_head);
    if !state.appearance.full_width_page {
        page = page.max_w(680.0);
    }

    // Edit sub-tabs (`设置 | 运行记录`).
    if is_edit {
        let active_tab = state.home_schedules.editor_tab;
        let mut tabs_row = row().w_full().gap(8.0).center_y();
        for (tab, key, label) in [
            (
                HomeScheduleEditorTab::Settings,
                "schedule-tab-settings",
                "设置",
            ),
            (
                HomeScheduleEditorTab::History,
                "schedule-tab-history",
                "运行记录",
            ),
        ] {
            let active = active_tab == tab;
            let mut pill = el()
                .key(key)
                .role("button")
                .label(label)
                .h(28.0)
                .px(12.0)
                .radius(14.0)
                .center()
                .cursor(cursor)
                .fill(if active {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.home_schedules.editor_tab = tab;
                    s.home_schedules.open_popover = None;
                })
                .child(text(label).font(t.ty_caption).color(if active {
                    t.text_primary
                } else {
                    t.text_muted
                }));
            if !active {
                pill = pill.hover(t.hover).press(t.selected);
            }
            tabs_row = tabs_row.child(instant_interactive(pill));
        }
        page = page.child(
            col()
                .key("schedule-editor-tabs")
                .w_full()
                .gap(12.0)
                .child(tabs_row)
                .child(hairline(t.hairline).w_full()),
        );
    }

    if let Some((bot, routine)) = editing
        && state.home_schedules.editor_tab == HomeScheduleEditorTab::History
    {
        return page.child(build_schedule_history_view(bot, routine, state, t));
    }

    // Settings Form (`名字` + `什么时候` + `要做什么` composer tray).
    let mut form_col = col().key("schedules-create-form").w_full().gap(20.0);

    // Status chip in Edit mode (matching `ScheduleStatusField` + quick Pause/Resume toggle).
    if let Some((bot, routine)) = editing {
        let status = HomeScheduleStatus::of(routine);
        let dot_color = match status {
            HomeScheduleStatus::Active => t.success,
            HomeScheduleStatus::Paused => t.warning,
            HomeScheduleStatus::Completed => t.text_muted,
        };
        let runs_count = state
            .store
            .bots()
            .routine_runs_for_bot(&bot.host_id, &bot.id)
            .iter()
            .filter(|run| run.routine_id == routine.id)
            .count();
        let mut chip = row()
            .h(34.0)
            .px(12.0)
            .gap(10.0)
            .center_y()
            .radius(10.0)
            .fill(t.field_bg)
            .child(el().size(7.0, 7.0).radius(3.5).fill(dot_color))
            .child(
                text(status.label())
                    .font(t.ty_caption)
                    .color(t.text_primary),
            );
        if status == HomeScheduleStatus::Active
            && let Some(ref next) = routine.next_run_at
        {
            chip = chip.child(
                text(format!("下次 {}", format_home_schedule_time(next)))
                    .font(t.ty_caption)
                    .color(t.text_muted),
            );
        }
        chip = chip.child(
            text(format!("跑了 {runs_count} 次"))
                .font(t.ty_caption)
                .color(t.text_muted),
        );
        let completed_reschedulable = status == HomeScheduleStatus::Completed
            && form.frequency == HomeScheduleFrequency::Custom
            && form.custom_trigger_kind == BotRoutineTriggerKind::Once
            && form
                .validated_schedule()
                .ok()
                .and_then(|(kind, spec)| {
                    let tz = if form.preserved_timezone.trim().is_empty() {
                        crate::state::default_local_timezone_spec()
                    } else {
                        form.preserved_timezone.clone()
                    };
                    pigcode_host::bots::compute_next_run(kind, spec.as_deref(), &tz, Utc::now())
                        .ok()
                        .flatten()
                })
                .is_some();
        if status != HomeScheduleStatus::Completed {
            let tog_h = bot.host_id.clone();
            let tog_b = bot.id.clone();
            let tog_r = routine.id.clone();
            let next_en = !routine.enabled;
            chip = chip.child(
                Switch::new(routine.enabled)
                    .flat()
                    .label(format!("启用 {}", routine.name))
                    .hide_label()
                    .on_toggle(move |s: &mut DesktopState| {
                        s.toggle_home_schedule(
                            tog_h.clone(),
                            tog_b.clone(),
                            tog_r.clone(),
                            next_en,
                        );
                    })
                    .build(&t.kit)
                    .key(format!("schedule-toggle-{}", routine.id.0)),
            );
        } else if completed_reschedulable {
            chip = chip.child(
                text("保存后将按新时间重新启用")
                    .font(t.ty_small)
                    .color(t.success),
            );
        }
        form_col = form_col.child(
            col()
                .key("schedule-editor-status-field")
                .w_full()
                .gap(8.0)
                .child(text("状态").font(t.ty_caption).color(t.text_secondary))
                .child(row().child(chip)),
        );
    }

    // Field 1: 名字
    form_col = form_col.child(
        col()
            .key("schedule-field-name")
            .w_full()
            .gap(8.0)
            .child(text("名字").font(t.ty_caption).color(t.text_secondary))
            .child(
                el().w_full()
                    .h(38.0)
                    .px(12.0)
                    .radius(10.0)
                    .fill(card_bg(t))
                    .border(0.5, t.control_border)
                    .center_y()
                    .child(
                        TextInput::new(&form.name)
                            .plain()
                            .label("名字")
                            .placeholder("没有名字的任务")
                            .width(None)
                            .on_edit(|s: &mut DesktopState| {
                                s.home_schedules.form.error = None;
                                &mut s.home_schedules.form.name
                            })
                            .build(&t.kit)
                            .key("schedule_form_name"),
                    ),
            ),
    );

    // Field 2: 什么时候 (`schedule-box` with inline capsule pills + GMT offset + live `下次：...` preview)
    form_col = form_col.child(build_schedule_rule_field(state, editing, t, layer));

    // Field 3: 要做什么 (nested four-rounded-corner Composer tray matching `schedule-create-light/dark.png`)
    form_col = form_col.child(build_schedule_composer_field(state, editing, t, layer));

    if let Some(ref err) = form.error {
        form_col = form_col.child(
            el().key("schedule-form-error")
                .w_full()
                .child(text(err.clone()).font(t.ty_caption).color(t.danger)),
        );
    }

    page.child(form_col)
}

fn build_schedule_rule_field(
    state: &DesktopState,
    editing: Option<(&BotSummary, &BotRoutineSummary)>,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let form = &state.home_schedules.form;
    let cursor = t.interactive_cursor();
    let open_pop = &state.home_schedules.open_popover;

    let freq_open = *open_pop == Some(HomeSchedulePopover::RuleFrequency);
    if freq_open {
        mount_rule_frequency_popover(form.frequency, t, layer);
    }

    let mut rule_box = row()
        .key("schedule-rule-box")
        .w_full()
        .min_h(42.0)
        .px(8.0)
        .py(6.0)
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .radius(10.0)
        .fill(card_bg(t))
        .border(0.5, t.control_border)
        .child(rule_select_pill(
            "schedule-rule-freq-btn",
            form.frequency.label(),
            freq_open,
            t,
            |s| toggle_popover(s, HomeSchedulePopover::RuleFrequency),
        ));

    match form.frequency {
        HomeScheduleFrequency::Daily | HomeScheduleFrequency::Weekdays => {
            rule_box = append_time_pills(rule_box, form, open_pop, t, layer);
        }
        HomeScheduleFrequency::Weekly => {
            let days_open = *open_pop == Some(HomeSchedulePopover::RuleWeekdays);
            if days_open {
                mount_rule_weekdays_popover(form.weekdays, t, layer);
            }
            let days_text = format_schedule_weekdays(&form.weekdays);
            let days_label = if days_text.is_empty() {
                "星期几".to_owned()
            } else {
                days_text
            };
            rule_box = rule_box.child(rule_select_pill(
                "schedule-rule-weekdays-btn",
                &days_label,
                days_open,
                t,
                |s| toggle_popover(s, HomeSchedulePopover::RuleWeekdays),
            ));
            rule_box = append_time_pills(rule_box, form, open_pop, t, layer);
        }
        HomeScheduleFrequency::Monthly => {
            let md_open = *open_pop == Some(HomeSchedulePopover::RuleMonthDay);
            if md_open {
                mount_rule_monthday_popover(form.month_day, t, layer);
            }
            let md_label = format!("{} 号", form.month_day.clamp(1, 31));
            rule_box = rule_box.child(rule_select_pill(
                "schedule-rule-monthday-btn",
                &md_label,
                md_open,
                t,
                |s| toggle_popover(s, HomeSchedulePopover::RuleMonthDay),
            ));
            rule_box = append_time_pills(rule_box, form, open_pop, t, layer);
        }
        HomeScheduleFrequency::Hourly => {
            let min_open = *open_pop == Some(HomeSchedulePopover::RuleMinute);
            if min_open {
                mount_rule_minute_popover(form.minute, t, layer);
            }
            let min_label = format!("{:02}", form.minute.min(59));
            rule_box = rule_box
                .child(text("第").font(t.ty_caption).color(t.text_secondary))
                .child(rule_select_pill(
                    "schedule-rule-minute-btn",
                    &min_label,
                    min_open,
                    t,
                    |s| toggle_popover(s, HomeSchedulePopover::RuleMinute),
                ))
                .child(text("分").font(t.ty_caption).color(t.text_secondary));
        }
        HomeScheduleFrequency::Custom => {
            let cur_kind = form.custom_trigger_kind;
            let custom_tabs: &[(BotRoutineTriggerKind, &'static str, &'static str)] =
                if cur_kind == BotRoutineTriggerKind::Event {
                    &[
                        (
                            BotRoutineTriggerKind::Interval,
                            "schedule-custom-interval-tab",
                            "按间隔",
                        ),
                        (
                            BotRoutineTriggerKind::Cron,
                            "schedule-custom-cron-tab",
                            "Cron",
                        ),
                        (
                            BotRoutineTriggerKind::Once,
                            "schedule-custom-once-tab",
                            "单次",
                        ),
                        (
                            BotRoutineTriggerKind::Event,
                            "schedule-custom-event-tab",
                            "事件",
                        ),
                    ]
                } else {
                    &[
                        (
                            BotRoutineTriggerKind::Interval,
                            "schedule-custom-interval-tab",
                            "按间隔",
                        ),
                        (
                            BotRoutineTriggerKind::Cron,
                            "schedule-custom-cron-tab",
                            "Cron",
                        ),
                        (
                            BotRoutineTriggerKind::Once,
                            "schedule-custom-once-tab",
                            "单次",
                        ),
                    ]
                };

            for &(tab_kind, tab_key, tab_label) in custom_tabs {
                let active = cur_kind == tab_kind;
                let mut tab_btn = el()
                    .key(tab_key)
                    .role("button")
                    .h(26.0)
                    .px(9.0)
                    .radius(13.0)
                    .center()
                    .cursor(cursor)
                    .fill(if active {
                        t.selected
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press(move |s: &mut DesktopState| {
                        if s.home_schedules.form.custom_trigger_kind == tab_kind {
                            return;
                        }
                        s.home_schedules.form.custom_trigger_kind = tab_kind;
                        if tab_kind == BotRoutineTriggerKind::Cron
                            && s.home_schedules.form.cron_expr.text.trim().is_empty()
                        {
                            s.home_schedules.form.cron_expr.replace_text("0 9 * * *");
                        }
                        s.home_schedules.form.error = None;
                    })
                    .child(text(tab_label).font(t.ty_small).color(if active {
                        t.text_primary
                    } else {
                        t.text_muted
                    }));
                if !active {
                    tab_btn = tab_btn.hover(t.hover).press(t.selected);
                }
                rule_box = rule_box.child(instant_interactive(tab_btn));
            }

            if cur_kind == BotRoutineTriggerKind::Interval {
                let preset_matched = SCHEDULE_PRESETS
                    .iter()
                    .any(|&(mins, _)| u64::from(mins) * 60 == form.interval_secs);
                if !preset_matched {
                    rule_box = rule_box.child(
                        el().key("schedule-preset-custom-exact")
                            .h(26.0)
                            .px(9.0)
                            .radius(13.0)
                            .center()
                            .fill(t.surface_active)
                            .child(
                                text(schedule_label_for_secs(form.interval_secs))
                                    .font(t.ty_small)
                                    .color(t.text_primary),
                            ),
                    );
                }
                for &(mins, label) in SCHEDULE_PRESETS {
                    let secs = u64::from(mins) * 60;
                    let active = form.interval_secs == secs;
                    let mut iv = el()
                        .key(format!("schedule-preset-{mins}"))
                        .role("button")
                        .h(26.0)
                        .px(9.0)
                        .radius(13.0)
                        .center()
                        .cursor(cursor)
                        .fill(if active {
                            t.surface_active
                        } else {
                            Color::TRANSPARENT
                        })
                        .on_press(move |s: &mut DesktopState| {
                            s.home_schedules.form.interval_secs = secs;
                            s.home_schedules.form.error = None;
                        })
                        .child(text(label).font(t.ty_small).color(if active {
                            t.text_primary
                        } else {
                            t.text_muted
                        }));
                    if !active {
                        iv = iv.hover(t.hover).press(t.selected);
                    }
                    rule_box = rule_box.child(instant_interactive(iv));
                }
            } else {
                let (input_label, placeholder) = match cur_kind {
                    BotRoutineTriggerKind::Once => (
                        "执行时间 (RFC3339)",
                        "RFC3339 时间，如 2026-12-09T09:00:00+08:00",
                    ),
                    BotRoutineTriggerKind::Event => ("事件过滤", "可选事件过滤表达式"),
                    _ => ("Cron 表达式", "5 段 Cron，如 0 9 * * 1-5"),
                };
                rule_box = rule_box.child(
                    el().key("schedule-custom-cron-wrap")
                        .grow(1.0)
                        .min_w(160.0)
                        .h(28.0)
                        .px(8.0)
                        .radius(8.0)
                        .fill(t.field_bg)
                        .center_y()
                        .child(
                            TextInput::new(&form.cron_expr)
                                .plain()
                                .label(input_label)
                                .placeholder(placeholder)
                                .width(None)
                                .on_edit(|s: &mut DesktopState| {
                                    s.home_schedules.form.error = None;
                                    &mut s.home_schedules.form.cron_expr
                                })
                                .build(&t.kit)
                                .key("schedule_form_cron"),
                        ),
                );
            }
        }
    }

    // Right-aligned timezone offset resolved from `preserved_timezone` (hidden for Interval & Once).
    let effective_tz = if form.preserved_timezone.trim().is_empty() {
        crate::state::default_local_timezone_spec()
    } else {
        form.preserved_timezone.clone()
    };
    let show_tz = !(form.frequency == HomeScheduleFrequency::Custom
        && matches!(
            form.custom_trigger_kind,
            BotRoutineTriggerKind::Interval | BotRoutineTriggerKind::Once
        ));
    if show_tz {
        rule_box = rule_box.child(el().grow(1.0)).child(
            text(format_schedule_timezone_label(&effective_tz))
                .font(t.ty_small)
                .color(t.text_muted),
        );
    }

    // Live next-run preview using Host's exact `validate_routine_schedule` + `compute_next_run`.
    let (preview_text, preview_err) = match form.validated_schedule() {
        Err(msg) => (msg, true),
        Ok((kind, spec)) => {
            let pinned_next = editing.and_then(|(_, r)| {
                if r.enabled && r.trigger_kind == kind && r.schedule_spec == spec {
                    r.next_run_at.as_deref()
                } else {
                    None
                }
            });
            if let Some(pinned) = pinned_next {
                (
                    format!("下次：{}", format_home_schedule_time(pinned)),
                    false,
                )
            } else {
                match pigcode_host::bots::compute_next_run(
                    kind,
                    spec.as_deref(),
                    &effective_tz,
                    Utc::now(),
                ) {
                    Ok(Some(dt)) => (
                        format!("下次：{}", format_home_schedule_time(&dt.to_rfc3339())),
                        false,
                    ),
                    Ok(None) => ("按这个时间不会再跑了".to_owned(), false),
                    Err(err) => (format!("规则格式有误：{err}"), true),
                }
            }
        }
    };

    col()
        .key("schedule-field-rule")
        .w_full()
        .gap(8.0)
        .child(text("什么时候").font(t.ty_caption).color(t.text_secondary))
        .child(rule_box)
        .child(text(preview_text).font(t.ty_caption).color(if preview_err {
            t.danger
        } else {
            t.text_muted
        }))
}

fn append_time_pills(
    rule_box: El,
    form: &crate::state::HomeScheduleDraftForm,
    open_pop: &Option<HomeSchedulePopover>,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let hour_open = *open_pop == Some(HomeSchedulePopover::RuleHour);
    let min_open = *open_pop == Some(HomeSchedulePopover::RuleMinute);
    if hour_open {
        mount_rule_hour_popover(form.hour, t, layer);
    }
    if min_open {
        mount_rule_minute_popover(form.minute, t, layer);
    }
    let h_label = format!("{:02}", form.hour.min(23));
    let m_label = format!("{:02}", form.minute.min(59));
    rule_box
        .child(rule_select_pill(
            "schedule-rule-hour-btn",
            &h_label,
            hour_open,
            t,
            |s| toggle_popover(s, HomeSchedulePopover::RuleHour),
        ))
        .child(text(":").font(t.ty_caption).color(t.text_muted))
        .child(rule_select_pill(
            "schedule-rule-minute-btn",
            &m_label,
            min_open,
            t,
            |s| toggle_popover(s, HomeSchedulePopover::RuleMinute),
        ))
}

fn rule_select_pill(
    key: &'static str,
    label: &str,
    open: bool,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let mut btn = row()
        .key(key)
        .role("button")
        .label(label.to_owned())
        .h(28.0)
        .px(10.0)
        .gap(5.0)
        .center_y()
        .radius(14.0)
        .fill(if open { t.selected } else { t.field_bg })
        .cursor(t.interactive_cursor())
        .on_press(on_press)
        .child(
            text(label.to_owned())
                .font(t.ty_caption)
                .color(t.text_primary),
        )
        .child(icon(&icons::CHEVRON_DOWN, 11.0).color(t.text_muted));
    if !open {
        btn = btn.hover(t.hover).press(t.selected);
    }
    instant_interactive(btn)
}

fn build_schedule_composer_field(
    state: &DesktopState,
    editing: Option<(&BotSummary, &BotRoutineSummary)>,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let form = &state.home_schedules.form;
    let is_edit = editing.is_some();
    let cursor = t.interactive_cursor();

    let active_host_id = editing
        .map(|(bot, _)| bot.host_id.0.clone())
        .or_else(|| form.host_id.clone())
        .or_else(|| state.local_host_id.as_ref().map(|h| h.0.clone()))
        .or_else(|| state.hosts.first().map(|h| h.id.clone()))
        .unwrap_or_else(|| state.selected_host_id.clone());
    let active_host_name = state
        .host_meta(&active_host_id)
        .map(|h| h.name.clone())
        .unwrap_or_else(|| active_host_id.clone());
    let active_host_dot = host_dot_color_for(state, &active_host_id, t);

    let (selected_proj_name, selected_proj_missing) = match form.project_id.as_deref() {
        Some(pid) if !pid.trim().is_empty() => match state.project_by_id(pid) {
            Some(p) => (p.name.clone(), false),
            None => ("原项目已不可用".to_owned(), true),
        },
        _ => ("不绑定项目".to_owned(), false),
    };

    let proj_open = state.home_schedules.open_popover == Some(HomeSchedulePopover::FormProject);
    let host_open = state.home_schedules.open_popover == Some(HomeSchedulePopover::FormHost);
    if proj_open {
        mount_form_project_popover(
            state,
            &active_host_id,
            editing.map(|(bot, _)| bot),
            t,
            layer,
        );
    }
    if host_open {
        mount_form_host_popover(state, &active_host_id, t, layer);
    }

    let effective_bot = state.home_schedule_effective_bot(&active_host_id, editing.map(|(b, _)| b));
    let agent_selector = crate::ui::model_picker::build_schedule_agent_selector(
        state,
        &active_host_id,
        effective_bot,
        t,
        layer,
    );

    let prompt_ready = !form.prompt.text.trim().is_empty() && form.validated_schedule().is_ok();
    let can_submit = !form.submitting && prompt_ready && (!is_edit || form.is_dirty());
    let submit_label = if form.submitting {
        if is_edit {
            "正在保存…"
        } else {
            "正在创建…"
        }
    } else if is_edit {
        "保存"
    } else {
        "创建任务"
    };

    let mut submit_btn = el()
        .key("schedule-form-save")
        .role("button")
        .label(submit_label)
        .h(30.0)
        .px(14.0)
        .radius(15.0)
        .center()
        .fill(if can_submit {
            t.primary_bg
        } else {
            t.surface_active
        })
        .cursor(if can_submit { cursor } else { Cursor::Default })
        .child(text(submit_label).font(t.ty_caption).color(if can_submit {
            t.primary_fg
        } else {
            t.text_muted
        }));
    if can_submit {
        submit_btn = submit_btn.on_press(|s: &mut DesktopState| {
            s.submit_home_schedule();
        });
    }
    let submit_btn = instant_interactive(submit_btn);

    let mut inner_footer = row().w_full().min_w(0.0).gap(10.0).center_y();
    if let Some((bot, _)) = editing
        && !is_scheduled_assistant_slug(&bot.slug)
    {
        inner_footer = inner_footer.child(
            row()
                .shrink()
                .min_w(0.0)
                .max_w(160.0)
                .h(24.0)
                .px(8.0)
                .gap(5.0)
                .center_y()
                .radius(12.0)
                .fill(t.field_bg)
                .child(icon(&icons::BOT, 12.0).color(t.text_secondary))
                .child(
                    text(bot.name.clone())
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                ),
        );
    }
    inner_footer = inner_footer
        .child(el().grow(1.0))
        .child(agent_selector)
        .child(submit_btn);

    // Inner elevated white/dark card (all four corners rounded 16px, matching `schedule-create-light/dark.png`).
    let inner_card = col()
        .key("schedule-composer-card")
        .w_full()
        .radius(16.0)
        .fill(card_bg(t))
        .border(0.5, t.hairline)
        .px(14.0)
        .pt(12.0)
        .pb(10.0)
        .gap(10.0)
        .child(
            TextArea::new(&form.prompt)
                .plain()
                .label("要做什么")
                .placeholder("比如：总结今天的改动，列成 6 条以内")
                .width(None)
                .rows(4)
                .on_edit(|s: &mut DesktopState| {
                    s.home_schedules.form.error = None;
                    &mut s.home_schedules.form.prompt
                })
                .build(&t.kit)
                .key("schedule_form_prompt"),
        )
        .child(inner_footer);

    // Bottom tray bar inside outer gray frame: project picker | host badge/picker ... 独立会话 toggle.
    let mut proj_trigger = row()
        .key("schedule-form-project-btn")
        .role("button")
        .label("所属项目")
        .shrink()
        .min_w(0.0)
        .max_w(220.0)
        .h(26.0)
        .px(8.0)
        .gap(5.0)
        .center_y()
        .radius(8.0)
        .cursor(cursor)
        .fill(if proj_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| toggle_popover(s, HomeSchedulePopover::FormProject))
        .child(icon(&icons::FOLDER, 12.5).color(if selected_proj_missing {
            t.warning
        } else {
            t.text_secondary
        }))
        .child(
            text(selected_proj_name)
                .font(t.ty_caption)
                .color(if selected_proj_missing {
                    t.warning
                } else {
                    t.text_primary
                })
                .truncate()
                .shrink()
                .min_w(0.0),
        )
        .child(icon(&icons::CHEVRON_DOWN, 10.5).color(t.text_muted));
    if !proj_open {
        proj_trigger = proj_trigger.hover(t.hover).press(t.selected);
    }

    let can_switch_host = !is_edit && state.hosts.len() > 1;
    let host_widget = if can_switch_host {
        let mut hbtn = row()
            .key("schedule-form-host-btn")
            .role("button")
            .label("运行主机")
            .shrink()
            .min_w(0.0)
            .max_w(180.0)
            .h(26.0)
            .px(8.0)
            .gap(5.0)
            .center_y()
            .radius(8.0)
            .cursor(cursor)
            .fill(if host_open {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(|s: &mut DesktopState| toggle_popover(s, HomeSchedulePopover::FormHost))
            .child(icon(&icons::LAPTOP, 12.5).color(t.text_secondary))
            .child(el().size(6.0, 6.0).radius(3.0).fill(active_host_dot))
            .child(
                text(active_host_name.clone())
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            )
            .child(icon(&icons::CHEVRON_DOWN, 10.5).color(t.text_muted));
        if !host_open {
            hbtn = hbtn.hover(t.hover).press(t.selected);
        }
        instant_interactive(hbtn)
    } else {
        row()
            .key("schedule-form-host-badge")
            .shrink()
            .min_w(0.0)
            .max_w(180.0)
            .h(26.0)
            .px(6.0)
            .gap(5.0)
            .center_y()
            .child(icon(&icons::LAPTOP, 12.5).color(t.text_muted))
            .child(el().size(6.0, 6.0).radius(3.0).fill(active_host_dot))
            .child(
                text(active_host_name.clone())
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            )
    };

    let isolated = form.session_mode == BotRoutineSessionMode::Isolated;
    let tray_bar = row()
        .key("schedule-composer-tray")
        .w_full()
        .h(38.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .child(instant_interactive(proj_trigger))
        .child(el().w(1.0).h(14.0).fill(t.hairline).a11y_hidden())
        .child(host_widget)
        .child(el().grow(1.0))
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(text("独立会话").font(t.ty_small).color(t.text_muted))
                .child(
                    Switch::new(isolated)
                        .flat()
                        .label("每次运行开启独立会话")
                        .hide_label()
                        .on_toggle(|s: &mut DesktopState| {
                            s.home_schedules.form.session_mode =
                                if s.home_schedules.form.session_mode
                                    == BotRoutineSessionMode::Isolated
                                {
                                    BotRoutineSessionMode::ReuseSideThread
                                } else {
                                    BotRoutineSessionMode::Isolated
                                };
                        })
                        .build(&t.kit)
                        .key("schedule-form-isolated-switch"),
                ),
        );

    let outer_tray = col()
        .key("schedule-composer-outer")
        .w_full()
        .radius(18.0)
        .fill(t.field_bg)
        .border(0.5, t.control_border)
        .px(2.0)
        .pt(2.0)
        .pb(0.0)
        .child(inner_card)
        .child(tray_bar);

    let mut field = col()
        .key("schedule-field-prompt")
        .w_full()
        .gap(8.0)
        .child(text("要做什么").font(t.ty_caption).color(t.text_secondary))
        .child(outer_tray);
    if !is_edit {
        field = field.child(
            text(format!(
                "此任务将保存并由「{active_host_name}」按计划调度执行。"
            ))
            .font(t.ty_caption)
            .color(t.text_muted),
        );
    }
    field
}

// ---------------------------------------------------------------------------
// Edit -> History Tab (`schedule-history.tsx` & `schedules.css`)
// ---------------------------------------------------------------------------

fn build_schedule_history_view(
    bot: &BotSummary,
    routine: &BotRoutineSummary,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let runs: Vec<&BotRoutineRunSummary> = state
        .store
        .bots()
        .routine_runs_for_bot(&bot.host_id, &bot.id)
        .iter()
        .filter(|run| run.routine_id == routine.id)
        .collect();

    if runs.is_empty() {
        return el()
            .key("schedule-runs-empty")
            .w_full()
            .min_h(120.0)
            .radius(12.0)
            .border(0.5, t.control_border)
            .center()
            .child(text("还没运行过").font(t.ty_caption).color(t.text_muted));
    }

    let header = row()
        .key("schedule-runs-thead")
        .w_full()
        .h(34.0)
        .px(16.0)
        .gap(12.0)
        .center_y()
        .fill(t.field_bg)
        .child(text("时间").font(t.ty_small).color(t.text_muted).w(140.0))
        .child(text("状态").font(t.ty_small).color(t.text_muted).grow(1.0))
        .child(text("用时").font(t.ty_small).color(t.text_muted).w(76.0));

    let mut table = col()
        .key("schedule-runs-table")
        .w_full()
        .radius(12.0)
        .clip_rounded(12.0)
        .border(0.5, t.control_border)
        .fill(card_bg(t))
        .child(header);

    for run in runs {
        let (st_label, st_color) = run_status_meta(run.status, t);
        let duration = format_run_duration(&run.started_at, run.finished_at.as_deref());

        let mut status_cell = row()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(6.0)
            .center_y()
            .child(el().size(7.0, 7.0).radius(3.5).fill(st_color))
            .child(text(st_label).font(t.ty_caption).color(st_color));
        if let Some(ref summary) = run.summary
            && !summary.trim().is_empty()
        {
            status_cell = status_cell.child(
                text(summary.trim().to_owned())
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .truncate(),
            );
        }

        table = table
            .child(
                hairline(t.hairline)
                    .w_full()
                    .key(format!("schedule-run-sep-{}", run.id.0)),
            )
            .child(
                row()
                    .key(format!("schedule-run-row-{}", run.id.0))
                    .w_full()
                    .h(46.0)
                    .px(16.0)
                    .gap(12.0)
                    .center_y()
                    .child(
                        text(format_home_schedule_time(&run.started_at))
                            .font(t.ty_caption)
                            .color(t.text_primary)
                            .w(140.0),
                    )
                    .child(status_cell)
                    .child(
                        text(duration)
                            .font(t.ty_caption)
                            .color(t.text_muted)
                            .w(76.0),
                    ),
            );
    }

    table
}

// ---------------------------------------------------------------------------
// Anchored Popovers & Modal Confirm Dialogs
// ---------------------------------------------------------------------------

fn toggle_popover(s: &mut DesktopState, pop: HomeSchedulePopover) {
    if s.home_schedules.open_popover.as_ref() == Some(&pop) {
        s.home_schedules.open_popover = None;
    } else {
        s.home_schedules.open_popover = Some(pop);
    }
}

fn mount_editor_more_menu(
    bot: &BotSummary,
    routine: &BotRoutineSummary,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let status = HomeScheduleStatus::of(routine);
    let hid = bot.host_id.clone();
    let bid = bot.id.clone();
    let rid = routine.id.clone();

    layer.push(
        scrim::<DesktopState>("schedule-editor-more-scrim", |s| {
            s.home_schedules.open_popover = None;
        })
        .fill(Color::TRANSPARENT),
    );

    let tog_h = hid.clone();
    let tog_b = bid.clone();
    let tog_r = rid.clone();
    let next_enabled = !routine.enabled;
    let del_h = hid;
    let del_b = bid;
    let del_r = rid;

    let mut body = col()
        .key("schedule-editor-more-body")
        .w(160.0)
        .padding(4.0)
        .gap(2.0);
    if status != HomeScheduleStatus::Completed {
        body = body
            .child(popover_menu_row(
                "schedule-editor-toggle",
                Some(if routine.enabled {
                    &icons::PAUSE
                } else {
                    &icons::PLAY
                }),
                if routine.enabled { "暂停" } else { "恢复" },
                false,
                false,
                t,
                move |s| {
                    s.toggle_home_schedule(
                        tog_h.clone(),
                        tog_b.clone(),
                        tog_r.clone(),
                        next_enabled,
                    );
                },
            ))
            .child(el().w_full().py(3.0).child(hairline(t.hairline).w_full()));
    }
    body = body.child(popover_menu_row(
        "schedule-editor-delete",
        Some(&icons::TRASH),
        "删除",
        false,
        true,
        t,
        move |s| {
            s.home_schedules.open_popover = None;
            s.home_schedules.confirm = Some(HomeScheduleConfirm::Delete {
                host_id: del_h.clone(),
                bot_id: del_b.clone(),
                routine_id: del_r.clone(),
            });
        },
    ));

    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "schedule-editor-more",
        Placement::BottomEnd,
        4.0,
    ));
}

fn mount_rule_frequency_popover(
    current: HomeScheduleFrequency,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    layer.push(
        scrim::<DesktopState>("schedule-freq-scrim", |s| {
            s.home_schedules.open_popover = None;
        })
        .fill(Color::TRANSPARENT),
    );
    let mut body = col()
        .key("schedule-freq-menu")
        .w(140.0)
        .padding(4.0)
        .gap(2.0);
    for &freq in HomeScheduleFrequency::ALL {
        let selected = freq == current;
        body = body.child(popover_menu_row(
            format!("schedule-freq-opt-{freq:?}"),
            None,
            freq.label(),
            selected,
            false,
            t,
            move |s| {
                s.home_schedules.form.frequency = freq;
                s.home_schedules.form.error = None;
                s.home_schedules.open_popover = None;
            },
        ));
    }
    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "schedule-rule-freq-btn",
        Placement::BottomStart,
        4.0,
    ));
}

fn mount_rule_weekdays_popover(mask: [bool; 7], t: &PigcodeTheme, layer: &mut Vec<El>) {
    layer.push(
        scrim::<DesktopState>("schedule-weekdays-scrim", |s| {
            s.home_schedules.open_popover = None;
        })
        .fill(Color::TRANSPARENT),
    );
    let mut body = col()
        .key("schedule-weekdays-menu")
        .w(140.0)
        .padding(4.0)
        .gap(2.0);
    for &(idx, _, _, long_label) in SCHEDULE_WEEKDAYS {
        let selected = mask[idx];
        body = body.child(popover_menu_row(
            format!("schedule-weekday-opt-{idx}"),
            None,
            long_label,
            selected,
            false,
            t,
            move |s| {
                s.home_schedules.form.weekdays[idx] = !s.home_schedules.form.weekdays[idx];
                s.home_schedules.form.error = None;
            },
        ));
    }
    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "schedule-rule-weekdays-btn",
        Placement::BottomStart,
        4.0,
    ));
}

fn mount_rule_monthday_popover(current_day: u8, t: &PigcodeTheme, layer: &mut Vec<El>) {
    layer.push(
        scrim::<DesktopState>("schedule-monthday-scrim", |s| {
            s.home_schedules.open_popover = None;
        })
        .fill(Color::TRANSPARENT),
    );
    let mut grid = col().key("schedule-monthday-menu").padding(8.0).gap(4.0);
    for week in 0u8..5 {
        let mut r = row().gap(4.0).center_y();
        for col_idx in 0u8..7 {
            let day = week * 7 + col_idx + 1;
            if day <= 31 {
                let selected = day == current_day;
                r = r.child(popover_grid_cell(
                    format!("schedule-monthday-opt-{day}"),
                    format!("{day}"),
                    selected,
                    30.0,
                    28.0,
                    t,
                    move |s| {
                        s.home_schedules.form.month_day = day;
                        s.home_schedules.form.error = None;
                        s.home_schedules.open_popover = None;
                    },
                ));
            } else {
                r = r.child(el().size(30.0, 28.0).a11y_hidden());
            }
        }
        grid = grid.child(r);
    }
    let surface = popover::raised(&t.kit, grid, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "schedule-rule-monthday-btn",
        Placement::BottomStart,
        4.0,
    ));
}

fn mount_rule_hour_popover(current_hour: u8, t: &PigcodeTheme, layer: &mut Vec<El>) {
    layer.push(
        scrim::<DesktopState>("schedule-hour-scrim", |s| {
            s.home_schedules.open_popover = None;
        })
        .fill(Color::TRANSPARENT),
    );
    let mut grid = col().key("schedule-hour-menu").padding(8.0).gap(4.0);
    for r_idx in 0u8..6 {
        let mut r = row().gap(4.0).center_y();
        for c_idx in 0u8..4 {
            let h = r_idx * 4 + c_idx;
            let selected = h == current_hour;
            r = r.child(popover_grid_cell(
                format!("schedule-hour-opt-{h:02}"),
                format!("{h:02}"),
                selected,
                38.0,
                28.0,
                t,
                move |s| {
                    s.home_schedules.form.hour = h;
                    s.home_schedules.form.error = None;
                    s.home_schedules.open_popover = None;
                },
            ));
        }
        grid = grid.child(r);
    }
    let surface = popover::raised(&t.kit, grid, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "schedule-rule-hour-btn",
        Placement::BottomStart,
        4.0,
    ));
}

fn mount_rule_minute_popover(current_min: u8, t: &PigcodeTheme, layer: &mut Vec<El>) {
    layer.push(
        scrim::<DesktopState>("schedule-minute-scrim", |s| {
            s.home_schedules.open_popover = None;
        })
        .fill(Color::TRANSPARENT),
    );
    let mut grid = col().key("schedule-minute-menu").padding(8.0).gap(3.0);
    for r_idx in 0u8..10 {
        let mut r = row().gap(3.0).center_y();
        for c_idx in 0u8..6 {
            let m = r_idx * 6 + c_idx;
            let selected = m == current_min;
            r = r.child(popover_grid_cell(
                format!("schedule-minute-opt-{m:02}"),
                format!("{m:02}"),
                selected,
                34.0,
                24.0,
                t,
                move |s| {
                    s.home_schedules.form.minute = m;
                    s.home_schedules.form.error = None;
                    s.home_schedules.open_popover = None;
                },
            ));
        }
        grid = grid.child(r);
    }
    let surface = popover::raised(&t.kit, grid, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "schedule-rule-minute-btn",
        Placement::BottomStart,
        4.0,
    ));
}

fn popover_grid_cell(
    key: String,
    label: String,
    selected: bool,
    w: f32,
    h: f32,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let mut cell = el()
        .key(key)
        .role("button")
        .label(label.clone())
        .size(w, h)
        .radius(6.0)
        .center()
        .cursor(t.interactive_cursor())
        .fill(if selected {
            t.primary_bg
        } else {
            Color::TRANSPARENT
        })
        .on_press(on_press)
        .child(text(label).font(t.ty_caption).color(if selected {
            t.primary_fg
        } else {
            t.text_primary
        }));
    if !selected {
        cell = cell.hover(t.hover).press(t.selected);
    }
    instant_interactive(cell)
}

fn mount_form_project_popover(
    state: &DesktopState,
    active_host_id: &str,
    editing_bot: Option<&BotSummary>,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    layer.push(
        scrim::<DesktopState>("schedule-project-scrim", |s| {
            s.home_schedules.open_popover = None;
        })
        .fill(Color::TRANSPARENT),
    );
    let current = state.home_schedules.form.project_id.as_deref();
    let allowed_projects: Option<Vec<String>> = editing_bot.and_then(|bot| {
        if is_scheduled_assistant_slug(&bot.slug)
            || bot.permission_level != pigcode_protocol::BotPermissionLevel::Workspace
        {
            return None;
        }
        state
            .store
            .bots()
            .bot_detail(&bot.host_id, &bot.id)
            .map(|detail| {
                detail
                    .linked_project_ids
                    .iter()
                    .map(|p| p.0.clone())
                    .collect()
            })
    });
    let mut body = col()
        .key("schedule-project-menu")
        .w(220.0)
        .max_h(260.0)
        .padding(4.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for proj in state.projects.iter().filter(|p| {
        p.host_id == active_host_id
            && allowed_projects.as_ref().is_none_or(|allowed| {
                allowed.iter().any(|id| id == &p.id) || current == Some(p.id.as_str())
            })
    }) {
        let pid = proj.id.clone();
        let selected = current == Some(proj.id.as_str());
        body = body.child(popover_menu_row(
            format!("schedule-project-opt-{}", proj.id),
            Some(&icons::FOLDER),
            proj.name.clone(),
            selected,
            false,
            t,
            move |s| s.set_home_schedule_form_project(Some(pid.clone())),
        ));
    }
    body = body.child(popover_menu_row(
        "schedule-project-opt-none",
        None,
        "不绑定项目",
        current.is_none(),
        false,
        t,
        |s| s.set_home_schedule_form_project(None),
    ));

    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "schedule-form-project-btn",
        Placement::TopStart,
        6.0,
    ));
}

fn mount_form_host_popover(
    state: &DesktopState,
    active_host_id: &str,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    layer.push(
        scrim::<DesktopState>("schedule-host-scrim", |s| {
            s.home_schedules.open_popover = None;
        })
        .fill(Color::TRANSPARENT),
    );
    let mut body = col()
        .key("schedule-host-menu")
        .w(210.0)
        .padding(4.0)
        .gap(2.0);
    for host in &state.hosts {
        let hid = host.id.clone();
        let selected = host.id == active_host_id;
        body = body.child(popover_menu_row(
            format!("schedule-host-opt-{}", host.id),
            Some(&icons::LAPTOP),
            host.name.clone(),
            selected,
            false,
            t,
            move |s| s.set_home_schedule_form_host(hid.clone()),
        ));
    }
    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "schedule-form-host-btn",
        Placement::TopStart,
        6.0,
    ));
}

fn mount_schedule_confirm_dialog(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let Some(confirm) = state.home_schedules.confirm.clone() else {
        return;
    };
    let cursor = t.interactive_cursor();
    let scrim_alpha = if t.dark { 0.56 } else { 0.34 };
    layer.push(
        scrim::<DesktopState>("schedule-confirm-scrim", |s| {
            s.home_schedules.confirm = None;
        })
        .fill(Color::BLACK.alpha(scrim_alpha)),
    );

    let (title, description, confirm_label, confirm_key) = match &confirm {
        HomeScheduleConfirm::Delete { .. } => (
            "删除这个任务？",
            "任务和运行记录会删掉，已有的会话还在",
            "删除",
            "schedule-confirm-delete-btn",
        ),
        HomeScheduleConfirm::DiscardEdits => (
            "不保存就离开？",
            "离开这一页，刚才的修改就没了",
            "不保存",
            "schedule-confirm-discard-btn",
        ),
    };

    let cancel_btn = instant_interactive(
        el().key("schedule-confirm-cancel-btn")
            .role("button")
            .label("取消")
            .h(34.0)
            .px(14.0)
            .radius(17.0)
            .center()
            .cursor(cursor)
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| {
                s.home_schedules.confirm = None;
            })
            .child(text("取消").font(t.ty_caption).color(t.text_primary)),
    );

    let confirm_btn = instant_interactive(
        el().key(confirm_key)
            .role("button")
            .label(confirm_label)
            .h(34.0)
            .px(16.0)
            .radius(17.0)
            .center()
            .fill(t.danger)
            .cursor(cursor)
            .on_press(move |s: &mut DesktopState| match confirm.clone() {
                HomeScheduleConfirm::Delete {
                    host_id,
                    bot_id,
                    routine_id,
                } => s.delete_home_schedule(host_id, bot_id, routine_id),
                HomeScheduleConfirm::DiscardEdits => s.close_home_schedule_form(),
            })
            .child(text(confirm_label).font(t.ty_caption).color(Color::WHITE)),
    );

    let dialog = col()
        .key("schedule-confirm-dialog")
        .w(380.0)
        .padding(20.0)
        .gap(12.0)
        .radius(14.0)
        .fill(if t.dark { t.elevated_bg } else { t.content_bg })
        .border(0.5, t.control_border)
        .on_press(|_: &mut DesktopState| {})
        .child(text(title).font(t.ty_heading).color(t.text_primary))
        .child(text(description).font(t.ty_caption).color(t.text_muted))
        .child(
            row()
                .w_full()
                .pt(6.0)
                .justify_end()
                .gap(8.0)
                .child(cancel_btn)
                .child(confirm_btn),
        );

    layer.push(
        el().key("schedule-confirm-wrap")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .child(dialog),
    );
}

fn popover_menu_row(
    key: impl Into<String>,
    leading: Option<&'static Icon>,
    label: impl Into<String>,
    selected: bool,
    danger: bool,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let fg = if danger { t.danger } else { t.text_primary };
    let ic_fg = if danger { t.danger } else { t.text_secondary };
    let mut r = row()
        .key(key)
        .role("button")
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .cursor(t.interactive_cursor())
        .fill(if selected {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(on_press);
    if !selected {
        r = r.hover(t.hover).press(t.selected);
    }
    if let Some(ic) = leading {
        r = r.child(icon(ic, 13.0).color(ic_fg));
    }
    r = r.child(
        text(label.into())
            .font(t.ty_caption)
            .color(fg)
            .grow(1.0)
            .truncate(),
    );
    if selected {
        r = r.child(icon(&icons::CHECK, 12.5).color(t.text_primary));
    }
    instant_interactive(r)
}

// ---------------------------------------------------------------------------
// Formatting & Visual Helpers
// ---------------------------------------------------------------------------

fn card_bg(t: &PigcodeTheme) -> Color {
    t.settings_card_bg
}

fn host_dot_color_for(state: &DesktopState, host_id: &str, t: &PigcodeTheme) -> Color {
    let preset = state
        .host_meta(host_id)
        .map(|h| h.dot)
        .unwrap_or(HostDotColor::Blue);
    preset.color(t.dark)
}

fn format_schedule_timezone_label(tz: &str) -> String {
    let trimmed = tz.trim();
    if let Ok(offset) = pigcode_host::bots::parse_timezone_offset(trimmed) {
        let offset_secs = offset.local_minus_utc();
        let sign = if offset_secs >= 0 { '+' } else { '-' };
        let abs = offset_secs.unsigned_abs();
        let hours = abs / 3600;
        let mins = (abs % 3600) / 60;
        return format!("GMT{sign}{hours:02}:{mins:02}");
    }
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    let offset_secs = Local::now().offset().local_minus_utc();
    let sign = if offset_secs >= 0 { '+' } else { '-' };
    let abs = offset_secs.unsigned_abs();
    let hours = abs / 3600;
    let mins = (abs % 3600) / 60;
    format!("GMT{sign}{hours:02}:{mins:02}")
}

fn format_home_schedule_time(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        let local = dt.with_timezone(&Local);
        let today = Local::now().date_naive();
        let target_date = local.date_naive();
        if target_date == today {
            local.format("今天 %H:%M").to_string()
        } else if target_date == today + Duration::days(1) {
            local.format("明天 %H:%M").to_string()
        } else if target_date == today - Duration::days(1) {
            local.format("昨天 %H:%M").to_string()
        } else {
            local.format("%m月%d日 %H:%M").to_string()
        }
    } else {
        trimmed.to_owned()
    }
}

fn format_run_duration(started_at: &str, finished_at: Option<&str>) -> String {
    let Some(end_raw) = finished_at else {
        return "—".to_owned();
    };
    let (Ok(start), Ok(end)) = (
        DateTime::parse_from_rfc3339(started_at.trim()),
        DateTime::parse_from_rfc3339(end_raw.trim()),
    ) else {
        return "—".to_owned();
    };
    let secs = (end - start).num_seconds().max(0);
    if secs < 60 {
        format!("{secs} 秒")
    } else if secs < 3600 {
        let m = secs / 60;
        let s = secs % 60;
        if s == 0 {
            format!("{m} 分")
        } else {
            format!("{m} 分 {s} 秒")
        }
    } else {
        format!("{} 小时 {} 分", secs / 3600, (secs % 3600) / 60)
    }
}

fn run_status_meta(status: BotRoutineRunStatus, t: &PigcodeTheme) -> (&'static str, Color) {
    match status {
        BotRoutineRunStatus::Running => ("进行中", t.primary_bg),
        BotRoutineRunStatus::QuietOk | BotRoutineRunStatus::Notified => ("成功", t.success),
        BotRoutineRunStatus::Failed => ("失败", t.danger),
        BotRoutineRunStatus::SkippedPrecheck
        | BotRoutineRunStatus::SkippedQuota
        | BotRoutineRunStatus::SkippedEstop => ("已跳过", t.warning),
    }
}

fn truncate_two_lines(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = collapsed.chars().take(max_chars).collect();
    if collapsed.chars().count() > max_chars {
        out.push('…');
    }
    out
}
