//! Note-grouped task list with one shared source of truth.
use super::{Filter, TaskAction, TaskList, source};
use crate::state::DesktopState;
use crate::ui::kb::deadline;
use crate::ui::kb::{
    ICON_SPLIT_H,
    chrome::{self, control, toolbar_button},
    state::{KbTabState, filename_stem_from_rel_path},
};
use crate::ui::{icons, settings::instant_interactive, theme::PigcodeTheme};
use pigcode_protocol::kb::{KbTaskItem, KbTaskListResult, KbTaskSetCheckedParams};
use rune::{Anim, El, Icon, Key, ScrollSpec, Tx, col, el, hairline, icon, row, text};
use rune_kit::TextInput;

pub(crate) static ICON_TASK: Icon = Icon {
    name: "kb-task-outline",
    view: 24.,
    body: r#"<rect x="3.5" y="3.5" width="17" height="17" rx="4" stroke="currentColor" stroke-width="1.7" fill="none"/><path d="M7.6 12.1l3 3L16.8 9" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round" stroke-linecap="round"/>"#,
};

pub(super) fn scroll_key(pane: usize, id: &str) -> String {
    format!("kb-tasks-scroll-p{pane}-{id}")
}

fn search(tab: &KbTabState, list: &TaskList, pane: usize, t: &PigcodeTheme) -> El {
    let id = tab.id.clone();
    let edit = id.clone();
    let change = id.clone();
    let clear = id.clone();
    let field = TextInput::new(&list.query)
        .plain()
        .width(None)
        .label("搜索待办或来源笔记")
        .placeholder("搜索待办或来源笔记")
        .on_edit(move |s: &mut DesktopState| {
            if let Some(tb) = s.kb.tabs.iter_mut().find(|tab| tab.id == edit)
                && let Some(list) = tb.tasks.as_mut()
            {
                &mut list.query
            } else {
                &mut s.kb.fallback_edit
            }
        })
        .on_change(move |s: &mut DesktopState, tx| s.kb_task_query_changed(pane, &change, tx))
        .on_key(move |s: &mut DesktopState, ev, tx| {
            let Some(list) = s.tasks_mut(&id) else {
                return false;
            };
            if list.query.preedit().is_some() {
                return false;
            }
            match ev.key {
                Key::Escape if list.picking => {
                    list.picking = false;
                    true
                }
                Key::Escape if !list.query.text.is_empty() => {
                    list.query.replace_text("");
                    s.kb_task_query_changed(pane, &id, tx);
                    true
                }
                Key::Escape => {
                    tx.focus("kb-workspace-root", false);
                    true
                }
                Key::Enter => {
                    s.kb_load_tasks(&id);
                    true
                }
                _ => false,
            }
        })
        .build(&t.kit)
        .key(format!("kb-task-search-p{pane}"));
    row()
        .gap(6.)
        .h(32.)
        .center_y()
        .radius(9.)
        .px(9.)
        .fill(t.field_bg)
        .child(
            icon(&icons::SEARCH, 13.)
                .color(t.text_secondary)
                .a11y_hidden(),
        )
        .child(el().min_w(0.).grow(1.).shrink().center_y().child(field))
        .child(source::button(tab, list, pane, t))
        .children((!list.query.text.is_empty()).then(|| {
            toolbar_button(
                format!("kb-task-clear-p{pane}"),
                "清除搜索",
                &icons::CLOSE,
                false,
                t,
            )
            .size(19., 19.)
            .on_press_tx(move |s: &mut DesktopState, tx| {
                if let Some(list) = s.tasks_mut(&clear) {
                    list.query.replace_text("");
                    s.kb_task_query_changed(pane, &clear, tx);
                    tx.focus(format!("kb-task-search-p{pane}"), false);
                }
            })
        }))
}

fn switch_filter(s: &mut DesktopState, id: &str, pane: usize, value: Filter, tx: &mut Tx) {
    s.kb_focus_pane(pane);
    if let Some(list) = s.tasks_mut(id)
        && list.filter != value
    {
        list.filter = value;
        list.offsets.clear();
        list.error = None;
        list.page = None;
        s.kb_load_tasks(id);
        tx.scroll_to_instant(scroll_key(pane, id), 0., 0.);
        tx.instant();
    }
}

fn filters(tab: &KbTabState, list: &TaskList, pane: usize, compact: bool, t: &PigcodeTheme) -> El {
    let mut group = row()
        .key(format!("kb-task-filters-p{pane}"))
        .role("tablist")
        .label("按完成状态筛选")
        .gap(3.)
        .center_y()
        .flex_wrap();
    for (value, key, title) in [
        (Filter::Open, "open", "未完成"),
        (Filter::Today, "today", "今天"),
        (Filter::Overdue, "overdue", "逾期"),
        (Filter::Done, "done", "已完成"),
        (Filter::All, "all", "全部"),
    ] {
        let active = list.filter == value;
        let id = tab.id.clone();
        let total = list.page.as_ref().map(|p| value.total(p));
        let label = total.map_or_else(|| title.to_owned(), |n| format!("{title} {n}"));
        group = group.child(control(
            row()
                .key(format!("kb-task-{key}-p{pane}"))
                .role("tab")
                .checked(active)
                .label(label)
                .h(29.)
                .px(if compact { 7. } else { 10. })
                .gap(6.)
                .center_y()
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    switch_filter(s, &id, pane, value, tx);
                })
                .child(text(title).font(t.ty_caption).color(if active {
                    t.text_primary
                } else {
                    t.text_secondary
                }))
                .children(
                    total.map(|n| text(n.to_string()).font(t.ty_small).color(t.text_secondary)),
                ),
            active,
            t,
        ));
    }
    group
}

/// Counts on the page cover the search and source directory, before
/// applying the status tab. Distinguish zero results from no open tasks.
fn empty(
    tab: &KbTabState,
    list: &TaskList,
    page: &KbTaskListResult,
    pane: usize,
    t: &PigcodeTheme,
) -> El {
    let scoped = !list.joined_query().is_empty();
    let (label, next) = if page.total == 0 {
        (
            if scoped {
                "没有匹配的待办"
            } else {
                "还没有待办"
            }
            .into(),
            None,
        )
    } else {
        let message = match list.filter {
            Filter::Today => "今天没有到期的待办".into(),
            Filter::Overdue => "没有逾期的待办".into(),
            Filter::Done => "还没有完成的待办".into(),
            Filter::Open if scoped => format!("匹配的 {} 项待办均已完成", page.total),
            Filter::Open => "待办已全部完成".into(),
            Filter::All => "当前页没有待办".into(),
        };
        (
            message,
            Some(if page.remaining > 0 {
                Filter::Open
            } else {
                Filter::Done
            }),
        )
    };
    let key = match list.filter {
        Filter::Today => "today",
        Filter::Overdue => "overdue",
        _ => "other",
    };
    let mut content = col()
        .py(34.)
        .w_full()
        .gap(10.)
        .items_center()
        .child(icon(&ICON_TASK, 24.).color(t.text_muted).a11y_hidden())
        .child(
            text(label)
                .key(format!("kb-task-empty-{key}-p{pane}"))
                .font(t.ty_ui_medium)
                .wrap_anywhere()
                .color(t.text_primary),
        );
    if page.total == 0 && !scoped {
        return content.child(
            text("在任意笔记中输入「- [ ] 任务内容」，保存后即可在这里查看。")
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap_anywhere(),
        );
    }
    if !list.loading && list.pending.is_none() && list.read_error.is_none() {
        let id = tab.id.clone();
        let action = next.map_or_else(
            || "清除搜索和目录筛选".to_owned(),
            |filter| format!("查看{}（{}）", filter.title(), filter.total(page)),
        );
        content = content.child(instant_interactive(
            row()
                .key(format!("kb-task-empty-action-p{pane}"))
                .role("button")
                .label(action.clone())
                .h(28.)
                .px(10.)
                .center_y()
                .radius(6.)
                .fill(t.field_bg)
                .hover(t.hover)
                .press(t.selected)
                .cursor(t.interactive_cursor())
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    if let Some(filter) = next {
                        switch_filter(s, &id, pane, filter, tx);
                    } else {
                        s.kb_focus_pane(pane);
                        if let Some(list) = s.tasks_mut(&id) {
                            list.folder = None;
                            list.picking = false;
                            list.query.replace_text("");
                            s.kb_task_query_changed(pane, &id, tx);
                            tx.focus(format!("kb-task-search-p{pane}"), false);
                        }
                    }
                })
                .child(text(action).font(t.ty_caption).color(t.text_primary)),
        ));
    }
    content
}

pub(crate) fn build(
    state: &DesktopState,
    tab: &KbTabState,
    pane: usize,
    width: f32,
    t: &PigcodeTheme,
) -> El {
    let Some(list) = tab.tasks.as_deref() else {
        return el();
    };
    let compact = width < 710.;
    let pad = if compact { 16. } else { 32. };
    let id = tab.id.clone();
    let retry = id.clone();
    let summary = if list.loading && list.page.is_none() {
        "正在读取…".to_owned()
    } else if list.pending.is_some() {
        "保存中…".to_owned()
    } else if let Some(page) = &list.page {
        if list.joined_query().is_empty() {
            format!(
                "已完成 {} / {}",
                page.total.saturating_sub(page.remaining),
                page.total
            )
        } else {
            format!(
                "匹配 {} 项 · 已完成 {} 项",
                page.total,
                Filter::Done.total(page)
            )
        }
    } else {
        String::new()
    };
    let header = row()
        .w_full()
        .center_y()
        .gap(10.)
        .child(
            text("待办事项")
                .font(if compact {
                    t.ty_heading
                } else {
                    t.ty_page_title
                })
                .color(t.text_primary),
        )
        .child(
            text(summary)
                .font(t.ty_caption)
                .color(t.text_secondary)
                .min_w(0.)
                .grow(1.)
                .shrink()
                .truncate(),
        )
        .children(
            (list.query.preedit().is_none()
                && (!list.joined_query().is_empty() || list.filter != Filter::Open))
                .then(|| {
                    use crate::ui::kb::saved_search::{SavedSearch, View, pin};
                    pin(
                        state,
                        format!("kb-task-pin-p{pane}"),
                        SavedSearch {
                            property: None,
                            host: tab.host_id.clone(),
                            kb: tab.kb_id.clone(),
                            query: list.joined_query(),
                            view: View::Tasks(list.filter),
                        },
                        t,
                    )
                }),
        )
        .child(deadline::bell(state, tab, pane, t))
        .children(list.undo.clone().map(|(params, action)| {
            let undo = id.clone();
            toolbar_button(
                format!("kb-task-undo-p{pane}"),
                if action == TaskAction::Checkbox {
                    "撤销上次勾选"
                } else {
                    "撤销到期日修改"
                },
                &icons::UNDO,
                false,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_focus_pane(pane);
                s.kb_edit_task(&undo, params.clone(), action.clone());
                tx.instant();
            })
        }))
        .child(
            toolbar_button(
                format!("kb-task-new-p{pane}"),
                "快速添加待办",
                &icons::PLUS,
                false,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_focus_pane(pane);
                s.kb_open_capture(true, tx);
            }),
        )
        .child(
            toolbar_button(
                format!("kb-task-reload-p{pane}"),
                "刷新待办",
                &icons::REFRESH,
                false,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_focus_pane(pane);
                if let Some(list) = s.tasks_mut(&retry) {
                    list.error = None;
                }
                s.kb_load_tasks(&retry);
                tx.instant();
            }),
        );
    let chooser = filters(tab, list, pane, compact, t);
    let input = search(tab, list, pane, t);
    let controls = if compact {
        col()
            .w_full()
            .gap(8.)
            .child(input.w_full())
            .child(chooser.w_full())
    } else {
        row()
            .w_full()
            .center_y()
            .gap(12.)
            .child(chooser.shrink().min_w(0.))
            .child(el().grow(1.))
            .child(input.w(220.).min_w(120.).shrink())
    };
    let mut content = col()
        .key(format!("kb-task-body-p{pane}"))
        .w_full()
        .max_w(804.)
        .px(pad)
        .pt(if compact { 18. } else { 30. })
        .pb(48.)
        .gap(14.)
        .child(header)
        .child(controls)
        .children(source::chooser(state, tab, list, pane, t));
    if let Some(error) = list.error.as_ref().or(list.read_error.as_ref()) {
        content = content.child(
            row()
                .key(format!("kb-task-error-p{pane}"))
                .role("alert")
                .label(error.clone())
                .w_full()
                .center_y()
                .gap(6.)
                .child(
                    icon(&icons::ALERT_CIRCLE, 13.)
                        .color(t.danger)
                        .a11y_hidden(),
                )
                .child(
                    text(error.clone())
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .wrap_anywhere()
                        .shrink()
                        .min_w(0.),
                ),
        );
    }
    if let Some(page) = &list.page {
        let count = list.filter.total(page);
        let mut items = col()
            .key(format!("kb-task-match-p{pane}-{}", page.total))
            .w_full();
        if page.items.is_empty() {
            items = items.child(empty(tab, list, page, pane, t));
        }
        for (index, item) in page.items.iter().enumerate() {
            let path = &item.rel_path;
            let first = index == 0 || page.items[index - 1].rel_path != *path;
            if first {
                let dir = path.rsplit_once('/').map(|(p, _)| p.replace('/', " / "));
                items = items.child(
                    row()
                        .w_full()
                        .gap(6.)
                        .center_y()
                        .pt(if index == 0 { 6. } else { 18. })
                        .pb(6.)
                        .child(
                            icon(&icons::FILE_TEXT, 13.)
                                .color(t.text_muted)
                                .a11y_hidden(),
                        )
                        .child(
                            text(filename_stem_from_rel_path(path))
                                .font(t.ty_ui_medium)
                                .color(t.text_primary)
                                .help_when_truncated(path.clone())
                                .shrink()
                                .min_w(0.)
                                .truncate(),
                        )
                        .children(dir.map(|folder| {
                            text(folder.clone())
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .help_when_truncated(folder)
                                .min_w(0.)
                                .shrink()
                                .truncate()
                        })),
                );
            }
            items = items
                .child(hairline(t.hairline).w_full().a11y_hidden())
                .child(task_row(tab, pane, index, item, list, t));
        }
        content = content.child(items);
        if list.offset() > 0 || page.next_offset.is_some() {
            let go = |next: bool| {
                let (name, label, glyph) = if next {
                    ("next", "下一页", &icons::CHEVRON_RIGHT)
                } else {
                    ("prev", "上一页", &icons::CHEVRON_LEFT)
                };
                let id = id.clone();
                toolbar_button(format!("kb-task-{name}-p{pane}"), label, glyph, false, t)
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        let Some(list) = s.tasks_mut(&id) else {
                            return;
                        };
                        if list.loading {
                            return;
                        }
                        if next {
                            if let Some(offset) = list.page.as_ref().and_then(|p| p.next_offset) {
                                list.offsets.push(offset);
                            }
                        } else {
                            list.offsets.pop();
                        }
                        s.kb_load_tasks(&id);
                        tx.scroll_to_instant(scroll_key(pane, &id), 0., 0.);
                        tx.instant();
                    })
            };
            content = content.child(
                row()
                    .w_full()
                    .gap(10.)
                    .center()
                    .children((list.offset() > 0).then(|| go(false)))
                    .child(
                        text(format!(
                            "{}–{} / {count}",
                            list.offset() + 1,
                            list.offset() as usize + page.items.len()
                        ))
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                    )
                    .children(page.next_offset.map(|_| go(true))),
            );
        }
    }
    col()
        .key(scroll_key(pane, &id))
        .grow(1.)
        .shrink()
        .min_h(0.)
        .w_full()
        .items_center()
        .focus_return("kb-workspace-root")
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content)
}

fn task_row(
    tab: &KbTabState,
    pane: usize,
    idx: usize,
    item: &KbTaskItem,
    list: &TaskList,
    t: &PigcodeTheme,
) -> El {
    let name = chrome::excerpt(&item.label);
    let name = if name.trim().is_empty() {
        "未命名待办".to_owned()
    } else {
        name
    };
    let done = item.checked;
    let id = tab.id.clone();
    let params = KbTaskSetCheckedParams {
        kb_id: tab.kb_id.clone(),
        rel_path: item.rel_path.clone(),
        block_index: item.block_index,
        checked: !done,
        base_revision: item.revision,
        expected_sha256: item.content_sha256.clone(),
    };
    let toggle = instant_interactive(
        el().key(format!("kb-task-toggle-p{pane}-{idx}"))
            .role("checkbox")
            .label(format!("{} {name}", if done { "重新打开" } else { "完成" }))
            .checked(done)
            .size(29., 29.)
            .radius(6.)
            .cursor(t.interactive_cursor())
            .center()
            .child(chrome::task_mark(done, t))
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_focus_pane(pane);
                s.kb_edit_task(&id, params.clone(), TaskAction::Checkbox);
                tx.instant();
            }),
    );
    let open = |beside: bool| {
        let item = item.clone();
        let kb = tab.kb_id.clone();
        move |s: &mut DesktopState, tx: &mut Tx| {
            tx.focus("kb-workspace-root", false);
            s.kb_open_task_source(&kb, &item, pane, beside || tx.mods().cmd || tx.mods().ctrl);
            tx.instant();
        }
    };
    let help = format!("{} · 第 {} 行", item.rel_path, item.line);
    let main = instant_interactive(
        row()
            .key(format!("kb-task-open-p{pane}-{idx}"))
            .role("button")
            .label(format!("在原文中查看 {name}"))
            .help(help)
            .cursor(t.interactive_cursor())
            .min_h(35.)
            .grow(1.)
            .min_w(0.)
            .shrink()
            .py(8.)
            .center_y()
            .on_press_tx(open(false))
            .child(
                text(name)
                    .font(t.ty_ui)
                    .color(if done {
                        t.text_secondary
                    } else {
                        t.text_primary
                    })
                    .wrap_anywhere()
                    .max_lines(3)
                    .shrink()
                    .grow(1.)
                    .min_w(0.),
            ),
    );
    let open_beside = toolbar_button(
        format!("kb-task-beside-p{pane}-{idx}"),
        "在另一侧查看原文",
        &ICON_SPLIT_H,
        false,
        t,
    )
    .group_opacity(0., 1.)
    .group_motion(Anim::INSTANT, Anim::INSTANT)
    .on_press_tx(open(true));
    row()
        .w_full()
        .center_y()
        .py(3.)
        .gap(4.)
        .radius(6.)
        .hover_group()
        .hover(t.hover)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .child(
            if list.pending.is_some() || list.loading || list.read_error.is_some() {
                toggle.inert().aria_disabled(true).opacity(0.55)
            } else {
                toggle
            },
        )
        .child(main)
        .children(
            list.page
                .as_ref()
                .is_some_and(|p| p.due_today.is_some())
                .then(|| {
                    let date = deadline::task_button(tab, pane, idx, item, t);
                    if list.pending.is_some() || list.loading || list.read_error.is_some() {
                        date.inert().aria_disabled(true)
                    } else {
                        date
                    }
                }),
        )
        .child(open_beside)
}
