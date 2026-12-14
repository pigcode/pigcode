//! Device-local calendar. A due date is an ISO civil day, never a UTC instant.
use super::{
    TaskAction,
    chrome::{control, toolbar_button},
    state::KbTabState,
    tasks::Filter,
};
use crate::{
    state::DesktopState,
    ui::{icons, theme::PigcodeTheme},
};
use chrono::{Datelike, Days, Months, NaiveDate};
use pigcode_protocol::kb::{KbTaskItem, KbTaskSetCheckedParams};
use rune::{Anim, Color, El, Key, KeyEvent, ScrollSpec, Tx, col, el, hairline, icon, row, text};

pub(super) fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

#[derive(Clone)]
enum Target {
    Capture,
    Item(String, KbTaskSetCheckedParams),
}

pub(crate) struct Deadline {
    target: Target,
    initial: Option<String>,
    focus: NaiveDate,
    trigger: String,
}

impl DesktopState {
    fn kb_pick_deadline(&mut self, date: Option<String>) {
        let Some(picker) = self.kb.deadline.take() else {
            return;
        };
        if picker.initial == date {
            return;
        }
        match picker.target {
            Target::Capture => self.kb_set_capture_date(date),
            Target::Item(id, target) => self.kb_edit_task(
                &id,
                target,
                TaskAction::Deadline {
                    before: picker.initial,
                    after: date,
                },
            ),
        }
    }
    fn kb_move_month(&mut self, forward: bool) {
        if let Some(picker) = &mut self.kb.deadline {
            let next = if forward {
                picker.focus.checked_add_months(Months::new(1))
            } else {
                picker.focus.checked_sub_months(Months::new(1))
            };
            if let Some(date) = next.filter(|d| (1..=9999).contains(&d.year())) {
                picker.focus = date;
            }
        }
    }
    pub(crate) fn kb_deadline_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(picker) = &mut self.kb.deadline else {
            return false;
        };
        match ev.key {
            Key::Escape => self.kb.deadline = None,
            Key::Left | Key::Right | Key::Up | Key::Down => {
                let n = match ev.key {
                    Key::Up => -7,
                    Key::Down => 7,
                    Key::Left => -1,
                    _ => 1,
                };
                let date = picker.focus + chrono::Duration::days(n);
                if (1..=9999).contains(&date.year()) {
                    picker.focus = date;
                    tx.focus_when_shown(format!("kb-date-{date}"), false);
                }
            }
            Key::Enter
                if tx.focused().is_none_or(|k| {
                    k.strip_prefix("kb-date-")
                        .is_some_and(pigcode_kb::tasks::valid_task_date)
                        || k == "kb-deadline-picker"
                }) =>
            {
                let current = picker.focus.to_string();
                self.kb_pick_deadline(Some(current));
            }
            _ => return false,
        }
        tx.instant();
        true
    }
}

fn description(date: &str) -> String {
    let day = today();
    if date == day.to_string() {
        "今天".into()
    } else if date == (day + Days::new(1)).to_string() {
        "明天".into()
    } else if let Ok(value) = date.parse::<NaiveDate>()
        && value.year() == day.year()
    {
        value.format("%-m 月 %-d 日").to_string()
    } else {
        date.to_owned()
    }
}

fn button(key: String, due: Option<String>, target: Target, done: bool, t: &PigcodeTheme) -> El {
    let capture = matches!(target, Target::Capture);
    let has_date = due.is_some();
    let color = if !done && due.as_ref().is_some_and(|d| d < &today().to_string()) {
        t.danger
    } else {
        t.text_secondary
    };
    let label = due
        .as_ref()
        .map_or_else(|| "设置到期日".to_owned(), |d| format!("修改到期日 · {d}"));
    let mut button = control(
        row()
            .key(key.clone())
            .role("button")
            .label(label.clone())
            .help(label)
            .center_y()
            .h(28.)
            .px(6.)
            .gap(4.)
            .child(icon(&icons::CALENDAR, 13.).color(color).a11y_hidden())
            .children((due.is_some() || capture).then(|| {
                text(due.as_deref().map_or_else(|| "到期日".into(), description))
                    .font(t.ty_caption)
                    .color(color)
            }))
            .on_press_tx(move |s: &mut DesktopState, tx| {
                let focus = due
                    .as_deref()
                    .and_then(|d| d.parse().ok())
                    .unwrap_or_else(today);
                s.kb.deadline = Some(Deadline {
                    target: target.clone(),
                    initial: due.clone(),
                    focus,
                    trigger: key.clone(),
                });
                tx.focus_when_shown(format!("kb-date-{focus}"), false);
                tx.instant();
            }),
        false,
        t,
    );
    if !capture && !has_date {
        button = button
            .group_opacity(0.8, 1.)
            .group_motion(Anim::INSTANT, Anim::INSTANT);
    }
    button
}
pub(super) fn capture_button(due: Option<String>, t: &PigcodeTheme) -> El {
    button("kb-capture-date".into(), due, Target::Capture, false, t)
}
pub(super) fn task_button(
    tab: &KbTabState,
    pane: usize,
    idx: usize,
    item: &KbTaskItem,
    t: &PigcodeTheme,
) -> El {
    let params = KbTaskSetCheckedParams {
        kb_id: tab.kb_id.clone(),
        rel_path: item.rel_path.clone(),
        block_index: item.block_index,
        checked: item.checked,
        base_revision: item.revision,
        expected_sha256: item.content_sha256.clone(),
    };
    button(
        format!("kb-task-date-p{pane}-{idx}"),
        item.due_date.clone(),
        Target::Item(tab.id.clone(), params),
        item.checked,
        t,
    )
}

pub(super) fn bell(s: &DesktopState, tab: &KbTabState, pane: usize, t: &PigcodeTheme) -> El {
    let host = tab.host_id.clone();
    let kb = tab.kb_id.clone();
    let on = s.kb.local.reminds(&host, &kb, None);
    let label = if on {
        "关闭本机到期提醒"
    } else {
        "在知识库中提醒今天与逾期的待办"
    };
    toolbar_button(
        format!("kb-task-reminder-p{pane}"),
        label,
        &icons::BELL,
        on,
        t,
    )
    .checked(on)
    .on_press(move |s: &mut DesktopState| {
        if !s.kb.local.can_write() {
            s.show_toast("本机存储不可用，无法设置提醒。");
            return;
        }
        let active = s.kb.local.toggle_reminder(host.clone(), kb.clone());
        if active {
            s.kb_load_task_overview(&kb);
            s.show_toast("已开启本库提醒。侧栏会显示今天到期和逾期的待办。");
        } else {
            s.show_toast("已关闭本库到期提醒");
        }
    })
}

pub(super) fn reminder(s: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    let lib = s.kb.active_kb()?;
    if !s
        .kb
        .local
        .reminds(&lib.host_id, &lib.id, Some(&today().to_string()))
    {
        return None;
    }
    let page = s.kb.caches.get(&lib.id)?.task_overview.as_ref()?;
    let overdue = page.overdue?;
    let due = page.due_today?;
    if overdue + due == 0 {
        return None;
    }
    let host = lib.host_id.clone();
    let kb = lib.id.clone();
    let mut strip = row()
        .key("kb-due-reminder")
        .role("group")
        .label("到期提醒")
        .w_full()
        .pl(23.)
        .pr(4.)
        .center_y()
        .gap(3.);
    for (n, key, filter, color) in [
        (overdue, "overdue", Filter::Overdue, t.danger),
        (due, "today", Filter::Today, t.text_primary),
    ] {
        if n == 0 {
            continue;
        }
        let title = format!("{} {n}", filter.title());
        strip = strip.child(control(
            row()
                .key(format!("kb-reminder-{key}"))
                .role("button")
                .label(format!("查看{title} 项待办"))
                .px(7.)
                .h(28.)
                .center_y()
                .gap(6.)
                .shrink()
                .min_w(0.)
                .child(
                    text(title)
                        .font(t.ty_caption)
                        .color(color)
                        .shrink()
                        .truncate(),
                )
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    s.kb_apply_task_filter(filter, "", tx);
                    tx.instant();
                }),
            false,
            t,
        ));
    }
    Some(
        strip.child(el().grow(1.)).child(
            toolbar_button(
                "kb-reminder-dismiss",
                "今天不再提醒",
                &icons::CLOSE,
                false,
                t,
            )
            .on_press(move |s: &mut DesktopState| {
                s.kb.local.dismiss(&host, &kb, today().to_string())
            }),
        ),
    )
}

fn preset(key: &str, label: &str, date: Option<NaiveDate>, t: &PigcodeTheme) -> El {
    control(
        el().key(format!("kb-date-{key}"))
            .h(29.)
            .px(8.)
            .center()
            .role("button")
            .label(label)
            .child(text(label).font(t.ty_caption).color(t.text_primary))
            .on_press(move |s: &mut DesktopState| s.kb_pick_deadline(date.map(|d| d.to_string()))),
        false,
        t,
    )
}

pub(crate) fn mount(s: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let Some(picker) = &s.kb.deadline else {
        return;
    };
    let now = today();
    let month = picker.focus.with_day(1).expect("first of month");
    let first = month - Days::new(u64::from(month.weekday().num_days_from_monday()));
    let header = row()
        .w_full()
        .center_y()
        .gap(5.)
        .child(
            text(picker.focus.format("%Y 年 %-m 月").to_string())
                .font(t.ty_ui_semibold)
                .color(t.text_primary)
                .grow(1.),
        )
        .child(
            toolbar_button("kb-date-prev", "上个月", &icons::CHEVRON_LEFT, false, t)
                .on_press(|s: &mut DesktopState| s.kb_move_month(false)),
        )
        .child(
            toolbar_button("kb-date-next", "下个月", &icons::CHEVRON_RIGHT, false, t)
                .on_press(|s: &mut DesktopState| s.kb_move_month(true)),
        )
        .child(
            toolbar_button("kb-date-close", "取消到期日修改", &icons::CLOSE, false, t)
                .on_press(|s: &mut DesktopState| s.kb.deadline = None),
        );
    let mut weekdays = row().gap(3.);
    for name in ["一", "二", "三", "四", "五", "六", "日"] {
        weekdays = weekdays.child(
            el().w(32.)
                .h(22.)
                .center()
                .child(text(name).font(t.ty_small).color(t.text_muted)),
        );
    }
    let mut days = col()
        .w_full()
        .gap(3.)
        .role("grid")
        .label("选择到期日")
        .child(weekdays);
    for week in 0..6 {
        if week > 0 && (first + Days::new(week * 7)).month() != month.month() {
            break;
        }
        let mut line = row().w_full().gap(3.).role("row");
        for day in 0..7 {
            let date = first + Days::new(week * 7 + day);
            let selected = picker.initial.as_deref() == Some(date.to_string().as_str());
            let color = if selected || date == now || date.month() == month.month() {
                t.text_primary
            } else {
                t.text_muted
            };
            let mut cell = control(
                el().key(format!("kb-date-{date}"))
                    .role("gridcell")
                    .label(date.to_string())
                    .w(32.)
                    .h(28.)
                    .center()
                    .checked(selected)
                    .focusable(true)
                    .child(
                        text(date.day().to_string())
                            .font(if date == now || selected {
                                t.ty_ui_semibold
                            } else {
                                t.ty_caption
                            })
                            .color(color),
                    )
                    .on_press(move |s: &mut DesktopState| {
                        s.kb_pick_deadline(Some(date.to_string()))
                    }),
                selected,
                t,
            );
            if date == now {
                cell = cell.border(1., t.text_secondary);
            }
            if !(1..=9999).contains(&date.year()) {
                cell = cell.inert().opacity(0.);
            }
            line = line.child(cell);
        }
        days = days.child(line);
    }
    let actions = row()
        .w_full()
        .center_y()
        .gap(4.)
        .child(preset("today", "今天", Some(now), t))
        .child(preset("tomorrow", "明天", now.succ_opt(), t))
        .child(preset("week", "一周后", Some(now + Days::new(7)), t))
        .child(el().grow(1.))
        .children(
            picker
                .initial
                .is_some()
                .then(|| preset("clear", "清除", None, t)),
        );
    let card = col()
        .key("kb-deadline-picker")
        .role("dialog")
        .label("设置到期日")
        .w(270.)
        .min_h(0.)
        .shrink()
        .radius(13.)
        .clip_rounded(13.)
        .fill(t.elevated_bg.alpha(1.))
        .border(0.5, t.hairline)
        .box_shadow(t.overlay_shadow_ambient)
        .box_shadow(t.overlay_shadow_key)
        .modal(true, |s: &mut DesktopState| s.kb.deadline = None)
        .focus_return(picker.trigger.clone())
        .on_key_preview(|s: &mut DesktopState, ev, tx| s.kb_deadline_key(ev, tx))
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col()
                .w_full()
                .padding(14.)
                .gap(8.)
                .child(header)
                .child(days)
                .child(hairline(t.hairline).w_full().a11y_hidden())
                .child(actions),
        );
    layer.push(
        el().key("kb-date-scrim")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .fill(Color::BLACK.alpha(if t.dark { 0.36 } else { 0.12 }))
            .a11y_hidden()
            .on_press(|s: &mut DesktopState| s.kb.deadline = None),
    );
    layer.push(
        col()
            .key("kb-date-layer")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .padding(12.)
            .center()
            .child(card),
    );
}
