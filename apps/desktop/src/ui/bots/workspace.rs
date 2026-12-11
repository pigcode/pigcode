//! Views scoped to the assistant workbench.

use rune::{Anim, El, ScrollSpec, col, el, hairline, icon, row, text};

use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::settings::{instant_interactive, pill_secondary_btn};
use crate::ui::theme::PigcodeTheme;
use pigcode_protocol::{BotTaskState, BotTaskSummary};

pub(crate) fn build_topics(state: &DesktopState, t: &PigcodeTheme) -> El {
    let (Some(bot), Some(pane)) = (state.selected_bot_summary(), state.bot_workbench.as_ref())
    else {
        return el();
    };
    let search = &pane.topic_search;
    let query = search.text.trim().to_lowercase();
    let mut list = col().w_full().gap(2.0);
    let mut any = false;
    let tasks = state.store.bots().tasks_for_bot(&bot.host_id, &bot.id);
    for archived in [false, true] {
        let mut first = true;
        for task in tasks.iter().filter(|task| {
            (task.state == BotTaskState::Archived) == archived
                && bot.home_thread_id.as_ref() != Some(&task.thread_id)
                && state.bot_topic_has_conversation(task)
                && (query.is_empty() || task.title.to_lowercase().contains(&query))
        }) {
            if first && archived {
                list = list.child(
                    row()
                        .w_full()
                        .px(9.0)
                        .pt(12.0)
                        .pb(4.0)
                        .child(text("已归档").font(t.ty_small).color(t.text_muted)),
                );
            }
            first = false;
            any = true;
            if let Some((editing, draft)) = &state.bot_topic_rename
                && editing == &task.thread_id
            {
                list = list.child(
                    row()
                        .w_full()
                        .h(36.0)
                        .pl(9.0)
                        .pr(5.0)
                        .gap(3.0)
                        .center_y()
                        .radius(8.0)
                        .fill(t.settings_input_bg)
                        .border(0.5, t.control_border)
                        .child(
                            el().grow(1.0).shrink().min_w(0.0).child(
                                rune_kit::TextInput::new(draft)
                                    .plain()
                                    .width(None)
                                    .height(26.0)
                                    .label("话题名称")
                                    .on_edit(|s: &mut DesktopState| {
                                        &mut s.bot_topic_rename.as_mut().expect("active edit").1
                                    })
                                    .on_submit(|s: &mut DesktopState, _| {
                                        s.submit_bot_topic_rename()
                                    })
                                    .build(&t.kit)
                                    .key("bot-topic-rename-input"),
                            ),
                        )
                        .child(
                            topic_action("bot-topic-rename-save", "保存", &icons::CHECK, t)
                                .on_press(|s: &mut DesktopState| s.submit_bot_topic_rename()),
                        )
                        .child(
                            topic_action("bot-topic-rename-cancel", "取消", &icons::CLOSE, t)
                                .on_press(|s: &mut DesktopState| s.bot_topic_rename = None),
                        ),
                );
            } else {
                list = list.child(topic_row(task, state, t));
            }
        }
    }
    if !any {
        list = list.child(
            col()
                .w_full()
                .items_center()
                .pt(44.0)
                .gap(10.0)
                .child(icon(&icons::MESSAGE_SQUARE, 22.0).color(t.text_muted))
                .child(
                    text(if query.is_empty() {
                        "发送第一条消息后，话题会出现在这里"
                    } else {
                        "没有匹配的话题"
                    })
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
                ),
        );
    }
    let search_bar = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(30.0)
        .px(9.0)
        .center_y()
        .radius(9.0)
        .fill(t.settings_input_bg)
        .border(0.5, t.control_border)
        .child(
            el().grow(1.0).shrink().min_w(0.0).child(
                rune_kit::TextInput::new(search)
                    .plain()
                    .label("搜索话题")
                    .placeholder("搜索话题")
                    .leading_icon(&icons::SEARCH)
                    .text_style(t.ty_caption)
                    .height(24.0)
                    .width(None)
                    .on_edit(|s: &mut DesktopState| {
                        &mut s.bot_workbench.as_mut().expect("active panel").topic_search
                    })
                    .build(&t.kit)
                    .key("bot-topic-search"),
            ),
        )
        .children((!search.text.is_empty()).then(|| {
            topic_action("bot-topic-search-clear", "清除搜索", &icons::CLOSE, t).on_press(
                |s: &mut DesktopState| {
                    if let Some(pane) = &mut s.bot_workbench {
                        pane.topic_search.replace_text("");
                    }
                },
            )
        }));
    col()
        .key("bot-workbench-topics")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(
            row()
                .w_full()
                .px(12.0)
                .pt(12.0)
                .pb(8.0)
                .gap(7.0)
                .center_y()
                .child(search_bar)
                .child(instant_interactive(
                    row()
                        .key("bot-topics-new")
                        .role("button")
                        .label("新建话题")
                        .help("新建话题")
                        .h(30.0)
                        .px(8.0)
                        .gap(4.0)
                        .center_y()
                        .radius(8.0)
                        .cursor(t.interactive_cursor())
                        .hover(t.hover)
                        .press(t.selected)
                        .on_press(|s: &mut DesktopState| s.open_blank_bot_topic())
                        .child(icon(&icons::PLUS, 14.0).color(t.text_primary))
                        .child(text("新建").font(t.ty_caption).color(t.text_primary)),
                )),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .px(8.0)
                .pb(10.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
        )
}

fn topic_action(
    key: impl Into<String>,
    label: &'static str,
    glyph: &'static rune::Icon,
    t: &PigcodeTheme,
) -> El {
    instant_interactive(
        el().key(key.into())
            .role("button")
            .label(label)
            .help(label)
            .help_above()
            .size(23.0, 23.0)
            .radius(6.0)
            .center()
            .cursor(t.interactive_cursor())
            .hover(t.selected)
            .child(icon(glyph, 13.0).color(t.text_secondary)),
    )
}

fn topic_row(task: &BotTaskSummary, state: &DesktopState, t: &PigcodeTheme) -> El {
    let id = task.thread_id.clone();
    let selected = state.bots.active_side_thread_id.as_ref() == Some(&id);
    let archived = task.state == BotTaskState::Archived;
    let approval = state
        .store
        .thread(&id)
        .and_then(|thread| thread.pending_kind)
        == Some(pigcode_protocol::PendingRequestKind::Approval);
    let (status, ink) = match task.state {
        BotTaskState::Archived => ("只读".into(), t.text_muted),
        _ if approval => ("待审批".into(), t.warning),
        BotTaskState::Running => ("运行中".into(), t.success),
        BotTaskState::Queued => ("排队中".into(), t.text_secondary),
        BotTaskState::Idle if task.unread => ("未读".into(), t.text_primary),
        BotTaskState::Idle => (super::format_short_bot_time(&task.updated_at), t.text_muted),
    };
    let rename_id = id.clone();
    let title = task.title.clone();
    let toggle_id = id.clone();
    let (toggle, glyph) = if archived {
        ("恢复", &icons::UNDO)
    } else {
        ("归档", &icons::ARCHIVE)
    };
    let actions = row()
        .key(format!("bot-topic-actions-{}", id.0))
        .pin(None, Some(0.0), Some(0.0), Some(0.0))
        .gap(2.0)
        .center_y()
        .group_opacity(0.0, 1.0)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .child(
            topic_action(
                format!("bot-topic-rename-{}", id.0),
                "重命名",
                &icons::PENCIL,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.bot_topic_rename = Some((rename_id.clone(), rune::TextEdit::new(&title)));
                tx.focus_when_shown("bot-topic-rename-input", true);
            }),
        )
        .child(
            topic_action(format!("bot-topic-archive-{}", id.0), toggle, glyph, t).on_press(
                move |s: &mut DesktopState| s.archive_bot_side_task(toggle_id.clone(), !archived),
            ),
        );
    let trailing = el()
        .size(51.0, 24.0)
        .child(
            row()
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .justify_end()
                .center_y()
                .pr(3.0)
                .group_opacity(1.0, 0.0)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .child(text(status).font(t.ty_small).color(ink).truncate()),
        )
        .child(actions);
    let base = row()
        .key(format!("bot-topic-{}", id.0))
        .role("button")
        .label(task.title.clone())
        .help(task.title.clone())
        .w_full()
        .h(36.0)
        .radius(8.0)
        .pl(10.0)
        .pr(6.0)
        .gap(8.0)
        .center_y()
        .hover_group_pointer()
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
        .cursor(t.interactive_cursor())
        .on_press(move |s: &mut DesktopState| s.select_bot_topic_from_list(Some(id.clone())))
        .child(
            icon(
                if task.worktree_id.is_some() {
                    &icons::GIT_BRANCH
                } else {
                    &icons::MESSAGE_SQUARE
                },
                14.0,
            )
            .color(if selected {
                t.text_primary
            } else {
                t.text_muted
            }),
        )
        .child(
            text(task.title.clone())
                .font(if selected || task.unread {
                    t.ty_ui_medium
                } else {
                    t.ty_ui
                })
                .color(if archived && !selected {
                    t.text_secondary
                } else {
                    t.text_primary
                })
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(trailing);
    instant_interactive(if selected {
        base.fill(t.selected)
    } else {
        base.hover(t.hover)
    })
}

pub(crate) fn build_settings(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    super::drawer::build_bot_settings_drawer(state, t, layer)
        .w_full()
        .min_w(0.0)
}

pub(crate) fn build_files(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let Some(pane) = &state.bot_workbench else {
        return el();
    };
    let Some(home) = &pane.home_dir else {
        return col()
            .key("bot-workbench-files-unavailable")
            .grow(1.0)
            .w_full()
            .center()
            .padding(20.0)
            .child(
                text(pane.remote_home_label.as_ref().map_or(
                    "当前主机的助手文件目录不可用".to_owned(),
                    |path| format!("助手目录位于绑定主机\n{path}"),
                ))
                .font(t.ty_caption)
                .color(t.text_muted)
                .wrap(),
            );
    };
    let on_home = &pane.panel.files.root == home;
    let mut header = row()
        .w_full()
        .px(8.0)
        .py(6.0)
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(pill_secondary_btn(
            "bot-files-home",
            "助手目录",
            None,
            on_home,
            t,
            |s| s.select_bot_workspace_root(false),
        ));
    if pane.topic_dir.as_ref().is_some_and(|dir| dir != home) {
        header = header.child(pill_secondary_btn(
            "bot-files-topic",
            "话题目录",
            None,
            !on_home,
            t,
            |s| s.select_bot_workspace_root(true),
        ));
    }
    col()
        .key("bot-workbench-files")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(header)
        .child(hairline(t.hairline).w_full())
        .child(crate::ui::file_viewer::build_files_tab_body(
            state, t, layer,
        ))
}
