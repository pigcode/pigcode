//! Views scoped to the assistant workbench.

use rune::{El, ScrollSpec, SurfaceFit, col, el, hairline, icon, row, text};

use crate::state::{DesktopState, WorkbenchTabKind};
use crate::ui::icons;
use crate::ui::settings::{instant_interactive, pill_secondary_btn};
use crate::ui::theme::PigcodeTheme;
use crate::ui::workbench::new_tab_surface_card;
use pigcode_computer_use::DesktopLeaseOwner;
use pigcode_protocol::{BotTaskState, ThreadId};

pub(crate) fn build_launcher(state: &DesktopState, t: &PigcodeTheme) -> El {
    let cards = [
        new_tab_surface_card(
            "bot-wb-launch-browser",
            &icons::GLOBE,
            "浏览器",
            "",
            None,
            t,
            |s| s.open_workbench_browser(None),
        ),
        new_tab_surface_card(
            "bot-wb-launch-computer",
            &icons::MONITOR_COG,
            "电脑",
            "",
            None,
            t,
            |s| s.open_bot_workbench_tool(WorkbenchTabKind::BotComputer),
        ),
        new_tab_surface_card(
            "bot-wb-launch-files",
            &icons::FOLDER,
            "文件",
            "",
            None,
            t,
            |s| s.open_bot_workbench_tool(WorkbenchTabKind::Files),
        ),
        new_tab_surface_card(
            "bot-wb-launch-topics",
            &icons::MESSAGE_SQUARE,
            "话题",
            "",
            None,
            t,
            |s| s.open_bot_workbench_tool(WorkbenchTabKind::BotTopics),
        ),
        new_tab_surface_card(
            "bot-wb-launch-terminal",
            &icons::TERMINAL,
            "终端",
            "",
            None,
            t,
            |s| {
                s.open_new_workbench_terminal();
            },
        ),
        new_tab_surface_card(
            "bot-wb-launch-settings",
            &icons::SETTINGS,
            "助手设置",
            "",
            None,
            t,
            |s| s.open_bot_drawer_page(crate::state::BotDrawerPage::Root),
        ),
    ];
    let list = col().w_full().max_w(420.0).gap(8.0).children(cards);
    col()
        .key("bot-workbench-launcher")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .padding(18.0)
        .items_center()
        .children(state.selected_bot_summary().is_some().then_some(list))
}

pub(crate) fn build_topics(state: &DesktopState, t: &PigcodeTheme) -> El {
    let Some(bot) = state.selected_bot_summary() else {
        return el();
    };
    let main = topic_row(
        "bot-topic-home".into(),
        "主对话",
        None,
        state.bots.active_side_thread_id.is_none(),
        t,
        |s| s.select_bot_topic_from_list(None),
    );
    let mut list =
        col()
            .w_full()
            .gap(5.0)
            .child(
                row()
                    .w_full()
                    .gap(5.0)
                    .center_y()
                    .child(main)
                    .child(pill_secondary_btn(
                        "bot-topics-archive-main",
                        "归档主对话",
                        None,
                        false,
                        t,
                        |s| {
                            s.close_all_bot_popovers();
                            s.bots.clear_confirmations();
                            s.bots.clear_history_modal_open = true;
                        },
                    )),
            );
    let tasks = state.store.bots().tasks_for_bot(&bot.host_id, &bot.id);
    for archived in [false, true] {
        let matching = tasks.iter().filter(|task| {
            (task.state == BotTaskState::Archived) == archived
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

pub(crate) fn build_computer(state: &DesktopState, t: &PigcodeTheme) -> El {
    let Some((host_id, thread_id)) = state.active_bot_thread_id() else {
        return el();
    };
    let name = state
        .hosts
        .iter()
        .find(|host| host.id == host_id.0)
        .map_or(host_id.0.as_str(), |host| host.name.as_str());
    let local_host = state.local_host_id.as_ref() == Some(&host_id);
    let captured = &state.workbench.computer_use_pane;
    let mut body = col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .padding(12.0)
        .gap(10.0);
    body = body.child(
        text(format!("{name} · 真实桌面"))
            .font(t.ty_ui_medium)
            .color(t.text_primary),
    );
    if !local_host {
        return body.key("bot-workbench-computer").child(
            text("请在绑定主机的 Pigcode 桌面端查看画面并接管电脑。")
                .font(t.ty_caption)
                .color(t.text_muted)
                .wrap(),
        );
    }
    let windows = state.cua_pip.visible_windows_for_thread(&thread_id.0);
    if let Some(window) = windows
        .iter()
        .rev()
        .find(|window| window.kind == crate::state::AutomationPreviewKind::ComputerUse)
    {
        if let Some(preview) = captured.window_preview(&window.preview_cache_key()) {
            body = body.child(
                el().w_full()
                    .grow(1.0)
                    .min_h(120.0)
                    .pixels_fit(&preview.pixels, SurfaceFit::Fit),
            );
        }
        let id = window.id.clone();
        body = body.child(pill_secondary_btn(
            "bot-computer-focus",
            "聚焦目标窗口",
            None,
            false,
            t,
            move |s| {
                s.handle_cua_pip_action(
                    &thread_id.0,
                    &id,
                    super::super::cua_pip_overlay::CuaPipAction::FocusTargetApp,
                );
            },
        ));
    } else {
        body = body.child(
            text("等待当前话题使用电脑")
                .font(t.ty_caption)
                .color(t.text_muted)
                .wrap(),
        );
    }
    let holding = state.bot_desktop_lease.is_some();
    let owner = state
        .desktop_leases
        .as_ref()
        .and_then(|leases| leases.owner("direct-host"));
    let status = match owner {
        Some(DesktopLeaseOwner::User) => "用户已接管".into(),
        Some(DesktopLeaseOwner::Thread(owner)) => {
            let bots = state.store.bots();
            let owner = ThreadId(owner);
            let label = bots.bots_for_host(&host_id).iter().find_map(|bot| {
                if bot.home_thread_id.as_ref() == Some(&owner) {
                    return Some(format!("{} · 主对话", bot.name));
                }
                bots.tasks_for_bot(&host_id, &bot.id)
                    .iter()
                    .find(|task| task.thread_id == owner)
                    .map(|task| format!("{} · {}", bot.name, task.title))
            });
            let label = label.or_else(|| {
                state
                    .store
                    .thread(&owner)
                    .filter(|thread| thread.host_id == host_id)
                    .map(|thread| thread.title.clone())
            });
            match label.filter(|name| !name.trim().is_empty()) {
                Some(label) => format!("正在使用电脑 · {label}"),
                None => "其他会话正在使用电脑".into(),
            }
        }
        None => "电脑空闲".into(),
    };
    body = body.child(text(status).font(t.ty_caption).color(t.text_muted).wrap());
    if !state.is_active_bot_thread_archived() {
        body = body.child(pill_secondary_btn(
            "bot-computer-takeover",
            if holding {
                "交还控制"
            } else {
                "接管电脑"
            },
            None,
            holding,
            t,
            |s| s.toggle_bot_desktop_takeover(),
        ));
    }
    if !captured.has_core_permissions() {
        body = body.child(pill_secondary_btn(
            "bot-computer-permissions",
            "电脑权限设置",
            None,
            false,
            t,
            |s| s.open_settings(crate::state::SettingsSection::ComputerUse),
        ));
    }
    body.key("bot-workbench-computer").child(pill_secondary_btn(
        "bot-computer-stop",
        if captured.kill_switch_tripped() {
            "恢复电脑控制"
        } else {
            "急停电脑控制"
        },
        None,
        false,
        t,
        |s| s.toggle_cua_kill_switch(),
    ))
}
