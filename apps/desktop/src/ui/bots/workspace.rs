//! Views scoped to the assistant workbench.

use rune::{El, ScrollSpec, col, el, hairline, icon, row, text};

use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::settings::{instant_interactive, pill_secondary_btn};
use crate::ui::theme::PigcodeTheme;
use pigcode_protocol::BotTaskState;

pub(crate) fn build_topics(state: &DesktopState, t: &PigcodeTheme) -> El {
    let Some(bot) = state.selected_bot_summary() else {
        return el();
    };
    let mut list = col().w_full().gap(5.0);
    let tasks = state.store.bots().tasks_for_bot(&bot.host_id, &bot.id);
    if !tasks.iter().any(|task| {
        bot.home_thread_id.as_ref() != Some(&task.thread_id)
            && state.bot_topic_has_conversation(task)
    }) {
        list = list.child(
            text("发送第一条消息后，话题会出现在这里")
                .font(t.ty_caption)
                .color(t.text_muted),
        );
    }
    for archived in [false, true] {
        let matching = tasks.iter().filter(|task| {
            (task.state == BotTaskState::Archived) == archived
                && bot.home_thread_id.as_ref() != Some(&task.thread_id)
                && state.bot_topic_has_conversation(task)
        });
        if archived && matching.clone().next().is_some() {
            list = list
                .child(hairline(t.hairline).w_full())
                .child(text("已归档").font(t.ty_small).color(t.text_muted));
        }
        for task in matching {
            let id = task.thread_id.clone();
            if let Some((editing, draft)) = &state.bot_topic_rename
                && editing == &id
            {
                list = list.child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .flex_wrap()
                        .child(
                            rune_kit::TextInput::new(draft)
                                .plain()
                                .label("话题名称")
                                .on_edit(|s: &mut DesktopState| {
                                    &mut s.bot_topic_rename.as_mut().expect("active edit").1
                                })
                                .on_submit(|s: &mut DesktopState, _| s.submit_bot_topic_rename())
                                .build(&t.kit),
                        )
                        .child(pill_secondary_btn(
                            "bot-topic-rename-save",
                            "保存",
                            None,
                            false,
                            t,
                            |s| s.submit_bot_topic_rename(),
                        ))
                        .child(pill_secondary_btn(
                            "bot-topic-rename-cancel",
                            "取消",
                            None,
                            false,
                            t,
                            |s| {
                                s.bot_topic_rename = None;
                            },
                        )),
                );
                continue;
            }
            let rename_id = id.clone();
            let rename_title = task.title.clone();
            let current = state.bots.active_side_thread_id.as_ref() == Some(&id);
            let pending_approval = state
                .store
                .thread(&id)
                .and_then(|thread| thread.pending_kind)
                == Some(pigcode_protocol::PendingRequestKind::Approval);
            let status = match task.state {
                BotTaskState::Archived => Some("只读"),
                _ if pending_approval => Some("待审批"),
                BotTaskState::Running => Some("运行中"),
                BotTaskState::Queued => Some("排队中"),
                BotTaskState::Idle if task.unread => Some("未读"),
                BotTaskState::Idle => None,
            };
            let restore_id = id.clone();
            let open_row = topic_row(
                format!("bot-topic-{}", id.0),
                &task.title,
                status,
                current,
                t,
                move |s| s.select_bot_topic_from_list(Some(id.clone())),
            );
            let toggle = if archived { "恢复" } else { "归档" };
            list = list.child(
                row()
                    .w_full()
                    .gap(5.0)
                    .center_y()
                    .child(open_row)
                    .child(pill_secondary_btn(
                        format!("bot-topic-rename-{}", rename_id.0),
                        "重命名",
                        None,
                        false,
                        t,
                        move |s| {
                            s.bot_topic_rename =
                                Some((rename_id.clone(), rune::TextEdit::new(&rename_title)));
                        },
                    ))
                    .child(pill_secondary_btn(
                        format!("bot-topic-archive-{}", restore_id.0),
                        toggle,
                        None,
                        false,
                        t,
                        move |s| s.archive_bot_side_task(restore_id.clone(), !archived),
                    )),
            );
        }
    }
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
                .py(8.0)
                .gap(6.0)
                .flex_wrap()
                .center_y()
                .child(
                    text("话题")
                        .font(t.ty_ui_semibold)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(pill_secondary_btn(
                    "bot-topics-project-new",
                    "项目话题",
                    None,
                    false,
                    t,
                    |s| s.open_create_side_task_modal(),
                ))
                .child(pill_secondary_btn(
                    "bot-topics-new",
                    "新建话题",
                    Some(&icons::PLUS),
                    false,
                    t,
                    |s| s.open_blank_bot_topic(),
                )),
        )
        .child(hairline(t.hairline).w_full())
        .child(
            col()
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .padding(9.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
        )
}

fn topic_row(
    key: String,
    title: &str,
    status: Option<&str>,
    selected: bool,
    t: &PigcodeTheme,
    press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let base = row()
        .key(key)
        .role("button")
        .label(title.to_owned())
        .help(title.to_owned())
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .radius(7.0)
        .min_h(32.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .fill(if selected {
            t.selected
        } else {
            rune::Color::TRANSPARENT
        })
        .cursor(t.interactive_cursor())
        .on_press(press)
        .child(icon(&icons::MESSAGE_SQUARE, 13.0).color(t.text_muted))
        .child(
            text(title.to_owned())
                .font(t.ty_caption)
                .color(t.text_primary)
                .grow(1.0)
                .shrink()
                .truncate(),
        )
        .children(status.map(|label| text(label.to_owned()).font(t.ty_small).color(t.text_muted)));
    instant_interactive(if selected { base } else { base.hover(t.hover) })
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
