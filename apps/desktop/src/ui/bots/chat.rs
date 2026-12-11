//! Center Bot Chat pane (`ui/bots/chat.rs`):
//! - 44px flat header with Bot identity badge, inline thread tabs (`主对话`, active parallel side
//!   threads with `WT` badge, `+` launch side thread, `已归档 ▾` popover), optional pinned-message
//!   bar, quick model chip, host indicator, and right `[⚙]` settings drawer toggle.
//! - Global `ESTOP` banner when engaged on the active Bot's Host.
//! - Dedicated OpenBot-style IM bubble conversation stream (`ui/bots/transcript.rs`).
//! - Inline pending approval card, `AskUserQuestion` card, and `Needs you` decision cards.
//! - OpenBot-inspired rounded bottom composer (`+` menu, quote-reply banner, attachments/`$skill`
//!   chips, queued messages pill, context usage ring, and send/stop button).

use pigcode_client::is_item_snoozed_at;
use pigcode_protocol::{
    ApprovalDecision as ProtoApprovalDecision, BotItemStatus, BotItemSummary, BotSummary,
    BotTaskState, BotTaskSummary, HostId, PendingRequestKind, PendingRequestView, ThreadId,
};
use rune::{
    Color, El, FileDialogOptions, Key, LineCap, ScrollSpec, Shape, SurfaceFit, TextEdit, canvas,
    col, el, hairline, icon, row, text,
};
use rune_kit::{Placement, TextArea, TextInput, popover, scrim};

use crate::host_bridge::BridgeCommand;
use crate::state::{BotDrawerPage, DesktopState, RunningSendMode};
use crate::ui::bots::build_bot_avatar;
use crate::ui::bots::transcript::build_bot_im_transcript;
use crate::ui::icons;
use crate::ui::settings::{
    instant_interactive, pill_primary_btn, pill_secondary_btn, quiet_text_btn,
};
use crate::ui::theme::PigcodeTheme;
use crate::ui::transcript::TRANSCRIPT_DOCK_W;

pub fn build_bot_chat_pane(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let Some(bot) = state.selected_bot_summary().cloned() else {
        return build_no_bot_selected_view(t);
    };

    let tasks: Vec<BotTaskSummary> = state
        .store
        .bots()
        .tasks_for_bot(&bot.host_id, &bot.id)
        .to_vec();
    let active_tasks: Vec<&BotTaskSummary> = tasks
        .iter()
        .filter(|task| task.state != BotTaskState::Archived)
        .collect();
    let archived_tasks: Vec<&BotTaskSummary> = tasks
        .iter()
        .filter(|task| task.state == BotTaskState::Archived)
        .collect();

    let header = build_chat_top_bar(&bot, &active_tasks, &archived_tasks, state, t, layer);

    let estop = state.store.bots().estop_for_host(&bot.host_id);
    let estop_banner = estop
        .filter(|e| e.engaged)
        .map(|e| build_estop_banner(&bot.host_id, e.reason.as_deref(), t));

    let running = state.is_active_bot_thread_running();
    let active_tid = state.active_bot_thread_id().map(|(_, tid)| tid);
    let is_side_thread = state.bots.active_side_thread_id.is_some();

    let pinned_bar = active_tid
        .as_ref()
        .and_then(|tid| build_pinned_messages_bar(&bot.host_id, tid, state, t, layer));

    let transcript_el = if let Some(tid) = active_tid.as_ref() {
        build_bot_im_transcript(&bot, state, tid, running, is_side_thread, t, layer)
    } else {
        col()
            .grow(1.0)
            .w_full()
            .center()
            .gap(8.0)
            .child(icon(&icons::BOT, 28.0).color(t.text_muted.alpha(0.65)))
            .child(
                text(format!("正在准备「{}」的主对话…", bot.name))
                    .font(t.ty_caption)
                    .color(t.text_muted),
            )
    };

    let pending_approval = active_tid.as_ref().and_then(|tid| {
        state.store.timeline(tid).and_then(|tl| {
            tl.pending_requests
                .iter()
                .find(|req| req.kind == PendingRequestKind::Approval)
                .cloned()
        })
    });
    let pending_question = active_tid.as_ref().and_then(|tid| {
        state.store.timeline(tid).and_then(|tl| {
            tl.pending_requests
                .iter()
                .find(|req| req.kind == PendingRequestKind::Question)
                .cloned()
        })
    });
    let active_archived_task = state.bots.active_side_thread_id.as_ref().and_then(|tid| {
        archived_tasks
            .iter()
            .find(|task| &task.thread_id == tid)
            .copied()
    });

    let now_ms = crate::state::now_unix_ms();
    let needs_you_items: Vec<BotItemSummary> = state
        .store
        .bots()
        .items_for_bot(&bot.host_id, &bot.id)
        .into_iter()
        .filter(|item| item.status == BotItemStatus::NeedsYou && !is_item_snoozed_at(item, now_ms))
        .cloned()
        .collect();

    let mut dock_col = col()
        .key("bots-bottom-dock")
        .w_full()
        .px(24.0)
        .pt(6.0)
        .pb(14.0)
        .gap(10.0)
        .items_center();

    if let Some(req) = pending_approval {
        dock_col = dock_col.child(build_bot_approval_card(
            &bot.host_id,
            &req,
            state.bots.expanded_approval_ids.contains(&req.id),
            state.appearance.full_width_page,
            t,
        ));
    }

    if let Some(req) = pending_question {
        dock_col = dock_col.child(build_bot_question_card(&bot.host_id, &req, state, t));
    }

    if !needs_you_items.is_empty() {
        let mut cards = col()
            .key("bots-needs-you-stack")
            .w_full()
            .max_h(340.0)
            .gap(8.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        if !state.appearance.full_width_page {
            cards = cards.max_w(TRANSCRIPT_DOCK_W);
        }
        for item in &needs_you_items {
            cards = cards.child(build_needs_you_card(item, state, t, layer));
        }
        dock_col = dock_col.child(cards);
    }

    if let Some(tid) = active_tid.as_ref()
        && let Some(failed_list) =
            state
                .bots
                .failed_bot_sends
                .get(&(bot.host_id.clone(), bot.id.clone(), tid.clone()))
        && !failed_list.is_empty()
    {
        for failed in failed_list {
            let hid_r = bot.host_id.clone();
            let bid_r = bot.id.clone();
            let tid_r = tid.clone();
            let sid_r = failed.send_id;
            let hid_d = bot.host_id.clone();
            let bid_d = bot.id.clone();
            let tid_d = tid.clone();
            let sid_d = failed.send_id;
            let mut summary_parts: Vec<String> = Vec::new();
            let raw_preview: String = failed.raw_text.trim().chars().take(32).collect();
            if !raw_preview.is_empty() {
                let ellipsis = if failed.raw_text.trim().chars().count() > 32 {
                    "…"
                } else {
                    ""
                };
                summary_parts.push(format!("「{raw_preview}{ellipsis}」"));
            }
            if !failed.images.is_empty() {
                summary_parts.push(format!("{} 张图片", failed.images.len()));
            }
            if !failed.skills.is_empty() {
                summary_parts.push(format!("{} 个技能", failed.skills.len()));
            }
            if failed.reply_quote.is_some() {
                summary_parts.push("含引用".to_owned());
            }
            let payload_tag = if summary_parts.is_empty() {
                String::new()
            } else {
                format!(" {}", summary_parts.join(" · "))
            };
            let err_label = failed
                .error
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|e| format!("消息发送失败{payload_tag}：{e}"))
                .unwrap_or_else(|| format!("消息发送失败{payload_tag}（已保留独立发送记录）"));
            let banner_key = format!("bot-failed-send-recovery-banner-{}", failed.send_id);
            let retry_key = format!("bot-failed-send-retry-btn-{}", failed.send_id);
            let dismiss_key = format!("bot-failed-send-dismiss-btn-{}", failed.send_id);
            let mut failed_banner = row()
                .key(banner_key)
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .radius(10.0)
                .fill(t.danger.alpha(if t.dark { 0.16 } else { 0.08 }))
                .border(0.5, t.danger.alpha(0.32))
                .child(icon(&icons::SHIELD_ALERT, 13.5).color(t.danger))
                .child(
                    text(err_label)
                        .font(t.ty_caption)
                        .color(t.danger)
                        .wrap()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(pill_secondary_btn(
                    retry_key,
                    "直接重试",
                    None,
                    false,
                    t,
                    move |s| {
                        s.retry_failed_bot_send(hid_r.clone(), bid_r.clone(), tid_r.clone(), sid_r)
                    },
                ))
                .child(quiet_text_btn(
                    dismiss_key,
                    "忽略",
                    t.text_muted,
                    t,
                    move |s| {
                        s.dismiss_failed_bot_send(
                            hid_d.clone(),
                            bid_d.clone(),
                            tid_d.clone(),
                            sid_d,
                        )
                    },
                ));
            if !state.appearance.full_width_page {
                failed_banner = failed_banner.max_w(TRANSCRIPT_DOCK_W);
            }
            dock_col = dock_col.child(failed_banner);
        }
    }

    if let Some(archived_task) = active_archived_task {
        dock_col = dock_col.child(build_archived_thread_banner(
            archived_task.thread_id.clone(),
            archived_task.is_archived_topic,
            state.appearance.full_width_page,
            t,
        ));
    } else {
        dock_col = dock_col.child(build_bot_composer(
            &bot,
            active_tid.as_ref(),
            running,
            state,
            t,
            layer,
        ));
    }

    col()
        .key("bots-chat-pane")
        .grow(1.0)
        .shrink()
        .min_w(320.0)
        .h_full()
        .fill(t.pane_bg)
        .child(header)
        .child(hairline(t.hairline).w_full())
        .children(estop_banner)
        .children(pinned_bar)
        .child(transcript_el)
        .child(dock_col)
}

fn build_no_bot_selected_view(t: &PigcodeTheme) -> El {
    col()
        .key("bots-chat-empty-pane")
        .grow(1.0)
        .shrink()
        .min_w(320.0)
        .h_full()
        .fill(t.pane_bg)
        .center()
        .gap(12.0)
        .child(icon(&icons::BOT, 34.0).color(t.text_muted.alpha(0.7)))
        .child(
            text("选择或创建一个 Bot 开始协作")
                .font(t.ty_heading)
                .color(t.text_primary),
        )
        .child(
            text("每个 Bot 拥有独立主对话、并行隔离 Worktree 侧线程、定时例程与持久记忆")
                .font(t.ty_caption)
                .color(t.text_muted),
        )
        .child(el().h(4.0))
        .child(pill_primary_btn(
            "bots-center-create-btn",
            "新建 Bot",
            t,
            |s| s.open_create_bot_modal(),
        ))
}

fn build_chat_top_bar(
    bot: &BotSummary,
    active_tasks: &[&BotTaskSummary],
    archived_tasks: &[&BotTaskSummary],
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let main_active = state.bots.active_side_thread_id.is_none();

    let mut main_tab = row()
        .key("bot-tab-main")
        .role("tab")
        .label("主对话")
        .cursor(t.interactive_cursor())
        .h(28.0)
        .px(10.0)
        .gap(5.0)
        .center_y()
        .radius(8.0)
        .fill(if main_active {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| s.select_bot_thread(None))
        .child(text("主对话").font(t.ty_caption).color(if main_active {
            t.text_primary
        } else {
            t.text_muted
        }));
    if bot.main_unread && !main_active {
        main_tab = main_tab.child(el().size(5.5, 5.5).radius(2.75).fill(t.primary_bg));
    }
    if !main_active {
        main_tab = main_tab.hover(t.hover).press(t.selected);
    }

    let bot_identity = row()
        .key("bot-header-identity")
        .gap(7.0)
        .center_y()
        .child(build_bot_avatar(bot, 22.0, 6.0, None, t))
        .child(
            text(bot.name.clone())
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .truncate()
                .max_w(136.0),
        );

    let mut tabs_bar = row()
        .key("bot-thread-tabs")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(4.0)
        .center_y()
        .scroll_x()
        .child(bot_identity)
        .child(el().w(1.0).h(14.0).mx(4.0).fill(t.hairline).a11y_hidden())
        .child(instant_interactive(main_tab));

    for task in active_tasks {
        let is_active = state.bots.active_side_thread_id.as_ref() == Some(&task.thread_id);
        let tid = task.thread_id.clone();

        let status_dot = match task.state {
            BotTaskState::Running => Some(t.success),
            BotTaskState::Queued => Some(t.warning),
            BotTaskState::Idle if task.unread && !is_active => Some(t.primary_bg),
            _ => None,
        };

        let mut tab = row()
            .key(format!("bot-tab-side-{}", task.thread_id.0))
            .role("tab")
            .label(task.title.clone())
            .cursor(t.interactive_cursor())
            .h(28.0)
            .px(9.0)
            .gap(5.0)
            .center_y()
            .radius(8.0)
            .fill(if is_active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| {
                s.select_bot_thread(Some(tid.clone()));
            });

        if let Some(dot_col) = status_dot {
            tab = tab.child(el().size(5.5, 5.5).radius(2.75).fill(dot_col));
        }
        tab = tab.child(
            text(task.title.clone())
                .font(t.ty_caption)
                .color(if is_active {
                    t.text_primary
                } else {
                    t.text_muted
                })
                .truncate()
                .max_w(140.0),
        );
        if task.worktree_id.is_some() {
            tab = tab.child(
                row()
                    .key(format!("bot-tab-wt-badge-{}", task.thread_id.0))
                    .h(17.0)
                    .px(5.0)
                    .gap(3.0)
                    .radius(5.0)
                    .center_y()
                    .fill(t.success.alpha(if t.dark { 0.18 } else { 0.12 }))
                    .child(icon(&icons::GIT_BRANCH, 10.0).color(t.success))
                    .child(text("WT").font(t.ty_small).color(t.success)),
            );
        }
        if !is_active {
            tab = tab.hover(t.hover).press(t.selected);
        }
        tabs_bar = tabs_bar.child(instant_interactive(tab));
    }

    // `+` launch new parallel side thread button.
    let new_side_btn = instant_interactive(
        el().key("bot-new-side-task-btn")
            .role("button")
            .label("新建话题")
            .help("新建话题")
            .cursor(t.interactive_cursor())
            .size(26.0, 26.0)
            .radius(7.0)
            .center()
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| s.open_blank_bot_topic())
            .child(icon(&icons::PLUS, 13.0).color(t.text_secondary)),
    );
    tabs_bar = tabs_bar.child(new_side_btn);

    // `历史与归档 ▾` popover button (clearly covers both archived main topics & archived side tasks).
    if !archived_tasks.is_empty() {
        let arch_open = state.bots.archived_popover_open;
        let mut arch_btn = row()
            .key("bot-archived-popover-btn")
            .role("button")
            .label("历史话题与归档侧线程")
            .cursor(t.interactive_cursor())
            .h(26.0)
            .px(8.0)
            .gap(4.0)
            .center_y()
            .radius(7.0)
            .fill(if arch_open {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(|s: &mut DesktopState| {
                let next = !s.bots.archived_popover_open;
                s.close_all_bot_popovers();
                s.bots.archived_popover_open = next;
            })
            .child(
                text(format!("历史与归档 ({})", archived_tasks.len()))
                    .font(t.ty_small)
                    .color(if arch_open {
                        t.text_primary
                    } else {
                        t.text_muted
                    }),
            )
            .child(icon(&icons::CHEVRON_DOWN, 10.5).color(t.text_muted));
        if !arch_open {
            arch_btn = arch_btn.hover(t.hover).press(t.selected);
        }
        tabs_bar = tabs_bar.child(instant_interactive(arch_btn));

        if arch_open {
            mount_archived_tasks_popover(archived_tasks, t, layer);
        }
    }

    // Right cluster: optional archive active side thread + host chip + `[⚙]` drawer toggle.
    let mut right_cluster = row().gap(6.0).center_y();

    if let Some(active_side_tid) = state.bots.active_side_thread_id.as_ref()
        && active_tasks
            .iter()
            .any(|tk| &tk.thread_id == active_side_tid)
    {
        let tid_archive = active_side_tid.clone();
        right_cluster = right_cluster.child(quiet_text_btn(
            "bot-archive-active-side-btn",
            "归档",
            t.text_muted,
            t,
            move |s| s.archive_bot_side_task(tid_archive.clone(), true),
        ));
    }

    if let Some(wt_task) = state.active_bot_worktree_task() {
        let wt_branch = wt_task
            .worktree_id
            .as_ref()
            .and_then(|wid| {
                wt_task.project_id.as_ref().and_then(|pid| {
                    state
                        .store
                        .worktrees_for_project(pid)
                        .iter()
                        .find(|wt| &wt.id == wid)
                        .and_then(|wt| wt.branch.clone())
                })
            })
            .or_else(|| {
                wt_task.project_id.as_ref().and_then(|pid| {
                    state
                        .projects
                        .iter()
                        .find(|p| p.host_id == wt_task.host_id.0 && p.id == pid.0)
                        .and_then(|p| p.default_branch.clone())
                })
            });
        if let Some(branch) = wt_branch {
            right_cluster = right_cluster.child(
                row()
                    .key("bot-chat-wt-branch-chip")
                    .help(format!("Worktree 分支：{branch}"))
                    .h(24.0)
                    .px(8.0)
                    .gap(4.0)
                    .center_y()
                    .radius(12.0)
                    .fill(t.success.alpha(if t.dark { 0.18 } else { 0.11 }))
                    .child(icon(&icons::GIT_BRANCH, 11.0).color(t.success))
                    .child(
                        text(branch)
                            .font(t.ty_small)
                            .color(t.success)
                            .truncate()
                            .max_w(118.0),
                    ),
            );
        }
        if !state.show_workbench() {
            right_cluster = right_cluster.child(instant_interactive(
                row()
                    .key("bot-workbench-toggle")
                    .role("button")
                    .label("打开侧线程工作台（改动与检查点）")
                    .help("打开侧线程工作台（Diff 与 Checkpoint 检查点）")
                    .cursor(t.interactive_cursor())
                    .h(28.0)
                    .px(7.0)
                    .gap(5.0)
                    .radius(7.0)
                    .center_y()
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(|s: &mut DesktopState| s.toggle_workbench())
                    .child(icon(&icons::PANEL_RIGHT, 14.5).color(t.text_secondary))
                    .child(text("工作台").font(t.ty_caption).color(t.text_secondary)),
            ));
        }
    }

    let compact_header =
        state.show_workbench() || state.bots.drawer_open || state.workbench_full_avail() < 760.0;

    // Active model chip (P2-5): strictly distinguishes Adapter-reported actual executed model
    // (`ThreadSummary.observed_model_id` bound to the latest run) vs planned start model
    // (`RunStarted.model_id`) vs configured default (`bot.default_model_id`).
    let model_display = resolve_bot_header_model_display(state, bot);
    let model_chip_label = model_display.label;
    let model_chip_help = model_display.help;

    // Working scope chip (P2-8): shows active thread working directory scope (`BotHome` vs bound project).
    let active_side_task = state.bots.active_side_thread_id.as_ref().and_then(|tid| {
        state
            .store
            .bots()
            .tasks_for_bot(&bot.host_id, &bot.id)
            .iter()
            .find(|tk| &tk.thread_id == tid)
    });
    let linked_count = state
        .store
        .bots()
        .bot_detail(&bot.host_id, &bot.id)
        .map_or(0, |d| d.linked_project_ids.len());
    let (scope_chip_label, scope_chip_help) = if let Some(task) = active_side_task {
        if let Some(pid) = task.project_id.as_ref() {
            let proj_name = state
                .projects
                .iter()
                .find(|p| p.host_id == task.host_id.0 && p.id == pid.0)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| pid.0.clone());
            if task.worktree_id.is_some() {
                (
                    format!("{proj_name} · WT"),
                    format!("当前工作范围：项目「{proj_name}」（独立 Git Worktree 隔离）"),
                )
            } else {
                (
                    proj_name.clone(),
                    format!("当前工作范围：项目「{proj_name}」（共享工作目录）"),
                )
            }
        } else {
            (
                "BotHome".to_owned(),
                "当前工作范围：Bot 专属主目录 (BotHome)".to_owned(),
            )
        }
    } else if linked_count > 0 {
        (
            format!("BotHome · {linked_count}项目"),
            format!("当前工作范围：Bot 专属主目录 (BotHome)，已关联 {linked_count} 个授权项目"),
        )
    } else {
        (
            "BotHome".to_owned(),
            "当前工作范围：Bot 专属主目录 (BotHome)".to_owned(),
        )
    };

    if !compact_header {
        right_cluster = right_cluster.child(instant_interactive(
            row()
                .key("bot-chat-model-chip")
                .role("button")
                .label(model_chip_help.clone())
                .help(model_chip_help)
                .cursor(t.interactive_cursor())
                .h(24.0)
                .px(8.0)
                .gap(4.0)
                .center_y()
                .radius(12.0)
                .fill(t.field_bg)
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    s.bots.drawer_open = true;
                    s.open_bot_drawer_page(BotDrawerPage::Root);
                })
                .child(icon(&icons::CPU, 11.0).color(t.text_muted))
                .child(
                    text(model_chip_label)
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .truncate()
                        .max_w(132.0),
                ),
        ));
        right_cluster = right_cluster.child(instant_interactive(
            row()
                .key("bot-chat-scope-chip")
                .role("button")
                .label(scope_chip_help.clone())
                .help(scope_chip_help)
                .cursor(t.interactive_cursor())
                .h(24.0)
                .px(8.0)
                .gap(4.0)
                .center_y()
                .radius(12.0)
                .fill(t.field_bg)
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    s.bots.drawer_open = true;
                    s.open_bot_drawer_page(BotDrawerPage::Root);
                })
                .child(icon(&icons::FOLDER, 11.0).color(t.text_muted))
                .child(
                    text(scope_chip_label)
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .truncate()
                        .max_w(108.0),
                ),
        ));
    }

    if let Some(host) = state.host_meta(&bot.host_id.0) {
        let compact = state.show_workbench()
            && state.workbench_full_avail() - state.current_workbench().width < 440.0;
        right_cluster = right_cluster.child(
            row()
                .key("bot-chat-host-chip")
                .help(host.name.clone())
                .h(24.0)
                .px(8.0)
                .gap(5.0)
                .center_y()
                .radius(12.0)
                .fill(t.field_bg)
                .child(el().size(6.0, 6.0).radius(3.0).fill(host.dot.color(t.dark)))
                .children((!compact).then(|| {
                    text(host.name.clone())
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .truncate()
                        .max_w(108.0)
                })),
        );
    }

    let drawer_open = state.bots.drawer_open;
    let mut gear_btn = el()
        .key("bot-drawer-toggle")
        .role("button")
        .label("Bot 设置")
        .help("Bot 设置")
        .cursor(t.interactive_cursor())
        .size(28.0, 28.0)
        .radius(7.0)
        .center()
        .fill(if drawer_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| s.toggle_bot_drawer())
        .child(icon(&icons::SETTINGS, 15.0).color(if drawer_open {
            t.text_primary
        } else {
            t.text_secondary
        }));
    if !drawer_open {
        gear_btn = gear_btn.hover(t.hover).press(t.selected);
    }
    right_cluster = right_cluster.child(instant_interactive(gear_btn));

    row()
        .key("bots-chat-topbar")
        .w_full()
        .h(44.0)
        .px(14.0)
        .gap(10.0)
        .center_y()
        .child(tabs_bar)
        .child(right_cluster)
}

fn mount_archived_tasks_popover(
    archived: &[&BotTaskSummary],
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    layer.push(scrim::<DesktopState>("bot-archived-scrim", |s| {
        s.bots.archived_popover_open = false;
    }));

    let archived_topics: Vec<&BotTaskSummary> = archived
        .iter()
        .copied()
        .filter(|task| task.is_archived_topic)
        .collect();
    let archived_sides: Vec<&BotTaskSummary> = archived
        .iter()
        .copied()
        .filter(|task| !task.is_archived_topic)
        .collect();

    let mut list_col = col().w(292.0).padding(6.0).gap(2.0);
    let append_group =
        |col_el: El, heading: &str, items: &[&BotTaskSummary], restore_label: &str| {
            if items.is_empty() {
                return col_el;
            }
            let mut out = col_el.child(
                el().w_full()
                    .px(8.0)
                    .pt(4.0)
                    .pb(2.0)
                    .child(text(heading).font(t.ty_small).color(t.text_muted)),
            );
            for task in items {
                let tid_view = task.thread_id.clone();
                let tid_restore = task.thread_id.clone();
                let tid_key = task.thread_id.0.as_str();
                out = out.child(
                    row()
                        .key(format!("bot-archived-item-{tid_key}"))
                        .w_full()
                        .h(32.0)
                        .px(8.0)
                        .gap(6.0)
                        .center_y()
                        .radius(7.0)
                        .child(instant_interactive(
                            row()
                                .role("button")
                                .cursor(t.interactive_cursor())
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0)
                                .h(26.0)
                                .px(4.0)
                                .radius(6.0)
                                .center_y()
                                .hover(t.hover)
                                .on_press(move |s: &mut DesktopState| {
                                    s.select_bot_thread(Some(tid_view.clone()));
                                })
                                .child(
                                    text(task.title.clone())
                                        .font(t.ty_caption)
                                        .color(t.text_primary)
                                        .truncate(),
                                ),
                        ))
                        .child(quiet_text_btn(
                            format!("bot-archived-restore-{tid_key}"),
                            restore_label,
                            t.text_secondary,
                            t,
                            move |s| s.archive_bot_side_task(tid_restore.clone(), false),
                        )),
                );
            }
            out
        };

    list_col = append_group(list_col, "历史主话题", &archived_topics, "恢复为侧线程");
    if !archived_topics.is_empty() && !archived_sides.is_empty() {
        list_col = list_col.child(hairline(t.hairline).w_full().my(2.0));
    }
    list_col = append_group(list_col, "已归档侧线程", &archived_sides, "恢复");

    let surface = popover::raised(&t.kit, list_col, 10.0)
        .key("bot-archived-popover")
        .on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "bot-archived-popover-btn",
        Placement::BottomStart,
        6.0,
    ));
}

pub(super) fn build_estop_banner(host_id: &HostId, reason: Option<&str>, t: &PigcodeTheme) -> El {
    let hid = host_id.clone();
    let msg = match reason.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => format!(
            "全局急停 (ESTOP) 已启动：{r} · 已冻结全部后台/定时/群聊/连接器运行（仅保留主人直聊）"
        ),
        None => {
            "全局急停 (ESTOP) 已启动，该主机全部后台/定时/群聊/连接器运行已冻结（仅保留主人直聊）"
                .into()
        }
    };
    col()
        .key("bot-estop-banner")
        .w_full()
        .child(
            row()
                .w_full()
                .px(16.0)
                .py(9.0)
                .gap(10.0)
                .center_y()
                .fill(t.danger.alpha(if t.dark { 0.14 } else { 0.08 }))
                .child(icon(&icons::SHIELD_ALERT, 15.0).color(t.danger))
                .child(
                    text(msg)
                        .font(t.ty_caption)
                        .color(t.danger)
                        .grow(1.0)
                        .wrap(),
                )
                .child(pill_secondary_btn(
                    "bot-estop-disengage-btn",
                    "解除急停",
                    None,
                    false,
                    t,
                    move |s| s.set_host_estop(hid.clone(), false, None),
                )),
        )
        .child(hairline(t.hairline).w_full())
}

fn build_bot_approval_card(
    host_id: &HostId,
    req: &PendingRequestView,
    is_expanded: bool,
    full_width_page: bool,
    t: &PigcodeTheme,
) -> El {
    let approval = req.approval.as_ref();
    let tool_name = approval
        .map(|a| a.tool_name.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("工具调用");
    let first_summary_line = approval.and_then(|a| a.summary.as_deref()).and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let first_line = trimmed
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or(trimmed);
        let has_more_lines = trimmed.lines().count() > 1;
        let char_count = first_line.chars().count();
        const MAX_TITLE_SUMMARY_CHARS: usize = 72;
        if char_count > MAX_TITLE_SUMMARY_CHARS {
            let clipped: String = first_line.chars().take(MAX_TITLE_SUMMARY_CHARS).collect();
            Some(format!("{clipped}…"))
        } else if has_more_lines {
            Some(format!("{first_line}…"))
        } else {
            Some(first_line.to_owned())
        }
    });
    let title = first_summary_line
        .map(|s| format!("允许 {tool_name}：{s}？"))
        .unwrap_or_else(|| format!("允许执行 {tool_name}？"));
    // Anti-truncation safeguard (`bots-architecture.md` §3 / §6):
    // Payloads > 2,000 chars or > 24 lines MUST offer a real expandable full preview and MUST NOT
    // silently truncate behind a fake hint while allowing blind click-through approval.
    const COLLAPSE_MAX_CHARS: usize = 2_000;
    const COLLAPSE_MAX_LINES: usize = 24;
    const MAX_RENDERABLE_CHARS: usize = 128_000;
    fn format_bounded_pretty_json<T: serde::Serialize>(
        value: &T,
        max_chars: usize,
    ) -> Option<(String, bool)> {
        struct BoundedWriter {
            buf: Vec<u8>,
            byte_cap: usize,
            truncated: bool,
        }
        impl std::io::Write for BoundedWriter {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                if self.truncated {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "preview cap reached",
                    ));
                }
                let remaining = self.byte_cap.saturating_sub(self.buf.len());
                if data.len() > remaining {
                    self.buf.extend_from_slice(&data[..remaining]);
                    self.truncated = true;
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "preview cap reached",
                    ));
                }
                self.buf.extend_from_slice(data);
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let byte_cap = max_chars.saturating_mul(4);
        let mut writer = BoundedWriter {
            buf: Vec::with_capacity(byte_cap.min(8192)),
            byte_cap,
            truncated: false,
        };
        let _written = serde_json::to_writer_pretty(&mut writer, value);
        // Trim any partial trailing UTF-8 sequence if truncated mid-codepoint.
        let mut valid_len = writer.buf.len();
        while valid_len > 0 && std::str::from_utf8(&writer.buf[..valid_len]).is_err() {
            valid_len -= 1;
        }
        let text = String::from_utf8_lossy(&writer.buf[..valid_len]).into_owned();
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed == "{}" || trimmed == "null" {
            return None;
        }
        let exceeded = writer.truncated || text.chars().count() > max_chars;
        if exceeded {
            let out: String = text.chars().take(max_chars).collect();
            Some((out, true))
        } else {
            Some((text, false))
        }
    }
    struct BorrowedExtraMap<'a>(Vec<(&'a str, &'a serde_json::Value)>);
    impl serde::Serialize for BorrowedExtraMap<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeMap;
            let mut map = serializer.serialize_map(Some(self.0.len()))?;
            for (k, v) in &self.0 {
                map.serialize_entry(k, v)?;
            }
            map.end()
        }
    }
    let (full_detail, unrenderably_large) = approval
        .and_then(|a| a.command.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let mut exceeded = s.chars().count() > MAX_RENDERABLE_CHARS;
            let mut base = if exceeded {
                s.chars().take(MAX_RENDERABLE_CHARS).collect()
            } else {
                s.to_owned()
            };
            // Lazily format extra input fields ONLY for shell commands, borrowing values without
            // cloning large JSON payloads.
            let extra_preview = approval.and_then(|a| a.input.as_ref()).and_then(|v| {
                if let Some(obj) = v.as_object() {
                    let entries: Vec<(&str, &serde_json::Value)> = obj
                        .iter()
                        .filter(|(k, _)| {
                            !matches!(
                                k.to_ascii_lowercase().as_str(),
                                "command" | "description" | "timeout"
                            )
                        })
                        .map(|(k, val)| (k.as_str(), val))
                        .collect();
                    if entries.is_empty() {
                        None
                    } else {
                        format_bounded_pretty_json(
                            &BorrowedExtraMap(entries),
                            MAX_RENDERABLE_CHARS / 2,
                        )
                    }
                } else if !v.is_null() {
                    format_bounded_pretty_json(v, MAX_RENDERABLE_CHARS / 2)
                } else {
                    None
                }
            });
            if let Some((extra, extra_exceeded)) = extra_preview {
                exceeded |= extra_exceeded;
                base.push_str("\n\n附加参数：\n");
                base.push_str(&extra);
            }
            (base, exceeded)
        })
        .or_else(|| {
            approval
                .and_then(|a| a.input.as_ref())
                .and_then(|v| format_bounded_pretty_json(v, MAX_RENDERABLE_CHARS))
        })
        .unwrap_or_else(|| (format!("工具：{tool_name}"), false));

    let total_chars = full_detail.chars().count();
    let total_lines = full_detail.lines().count();
    let requires_expand =
        unrenderably_large || total_chars > COLLAPSE_MAX_CHARS || total_lines > COLLAPSE_MAX_LINES;
    let detail_preview = if !requires_expand || is_expanded {
        if unrenderably_large {
            format!(
                "{full_detail}\n\n[内容超过 {MAX_RENDERABLE_CHARS} 字符上限，无法完整审阅，禁止盲批]"
            )
        } else {
            full_detail
        }
    } else {
        let line_clipped: String = full_detail
            .lines()
            .take(COLLAPSE_MAX_LINES)
            .collect::<Vec<_>>()
            .join("\n");
        let clipped: String = line_clipped.chars().take(COLLAPSE_MAX_CHARS).collect();
        format!(
            "{clipped}\n…（仅展示前部分内容，共 {total_chars} 字符 / {total_lines} 行，请展开查看完整内容）"
        )
    };
    let approve_blocked_unexpanded = requires_expand && !is_expanded;
    let approve_blocked = unrenderably_large || approve_blocked_unexpanded;

    let hid_once = host_id.clone();
    let rid_once = req.id.clone();
    let hid_sess = host_id.clone();
    let rid_sess = req.id.clone();
    let hid_deny = host_id.clone();
    let rid_deny = req.id.clone();
    let rid_expand = req.id.clone();

    let mut card = col()
        .key(format!("bot-approval-card-{}", req.id.0))
        .w_full()
        .padding(14.0)
        .gap(10.0)
        .radius(14.0)
        .fill(t.elevated_bg)
        .border(0.5, t.control_border)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::HAND, 15.0).color(t.warning))
                .child(
                    text(title)
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    if !full_width_page {
        card = card.max_w(TRANSCRIPT_DOCK_W);
    }

    if !detail_preview.is_empty() {
        card = card.child(
            col()
                .key(format!("bot-approval-preview-{}", req.id.0))
                .w_full()
                .max_h(if is_expanded { 320.0 } else { 180.0 })
                .px(10.0)
                .py(8.0)
                .radius(8.0)
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text(detail_preview)
                        .font(t.ty_cv_mono)
                        .color(t.text_primary)
                        .wrap()
                        .selectable(true)
                        .selection_color(t.selection_bg),
                ),
        );
    }

    if requires_expand {
        let toggle_label = if is_expanded {
            "收起完整内容".to_owned()
        } else {
            format!("展开完整内容（{total_chars} 字符 / {total_lines} 行）")
        };
        card = card.child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .gap(8.0)
                .child(
                    text(if unrenderably_large {
                        "内容超出安全展示上限，已禁止盲批"
                    } else if !is_expanded {
                        "内容较长，需展开核对后方可允许"
                    } else {
                        "已展示完整内容，请核对后操作"
                    })
                    .font(t.ty_caption)
                    .color(if unrenderably_large {
                        t.danger
                    } else {
                        t.warning
                    })
                    .grow(1.0)
                    .wrap(),
                )
                .child(pill_secondary_btn(
                    format!("bot-approval-expand-{}", req.id.0),
                    toggle_label,
                    None,
                    false,
                    t,
                    move |s| {
                        if !s.bots.expanded_approval_ids.remove(&rid_expand) {
                            s.bots.expanded_approval_ids.insert(rid_expand.clone());
                        }
                    },
                )),
        );
    }

    let mut actions = row().w_full().justify_end().gap(8.0).center_y();
    actions = actions.child(quiet_text_btn(
        format!("bot-approval-deny-{}", req.id.0),
        "拒绝",
        t.danger,
        t,
        move |s| {
            s.bots.expanded_approval_ids.remove(&rid_deny);
            s.send_bridge(BridgeCommand::RespondApproval {
                host_id: hid_deny.clone(),
                request_id: rid_deny.clone(),
                decision: ProtoApprovalDecision::Deny,
                reason: None,
            });
        },
    ));
    if !approve_blocked {
        if req
            .approval
            .as_ref()
            .is_some_and(|a| a.allows_session_grant)
        {
            actions = actions.child(pill_secondary_btn(
                format!("bot-approval-session-{}", req.id.0),
                "会话内允许",
                None,
                false,
                t,
                move |s| {
                    s.bots.expanded_approval_ids.remove(&rid_sess);
                    s.send_bridge(BridgeCommand::RespondApproval {
                        host_id: hid_sess.clone(),
                        request_id: rid_sess.clone(),
                        decision: ProtoApprovalDecision::AllowForSession,
                        reason: None,
                    });
                },
            ));
        }
        actions = actions.child(pill_primary_btn(
            format!("bot-approval-once-{}", req.id.0),
            "允许一次",
            t,
            move |s| {
                s.bots.expanded_approval_ids.remove(&rid_once);
                s.send_bridge(BridgeCommand::RespondApproval {
                    host_id: hid_once.clone(),
                    request_id: rid_once.clone(),
                    decision: ProtoApprovalDecision::AllowOnce,
                    reason: None,
                });
            },
        ));
    }

    card.child(actions)
}

fn build_bot_question_card(
    host_id: &HostId,
    req: &PendingRequestView,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let questions = req.questions.clone().unwrap_or_default();
    let mut card = col()
        .key(format!("bot-question-card-{}", req.id.0))
        .w_full()
        .padding(14.0)
        .gap(10.0)
        .radius(14.0)
        .fill(t.elevated_bg)
        .border(0.5, t.control_border)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::BOT, 15.0).color(t.primary_bg))
                .child(
                    text("Bot 需要你回答问题以继续")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .grow(1.0),
                ),
        );
    if !state.appearance.full_width_page {
        card = card.max_w(TRANSCRIPT_DOCK_W);
    }

    for q in &questions {
        let mut q_block = col()
            .key(format!("bot-question-item-{}-{}", req.id.0, q.id))
            .w_full()
            .gap(6.0);
        if let Some(header) = q.header.as_deref().filter(|s| !s.trim().is_empty()) {
            q_block = q_block.child(
                text(header.to_owned())
                    .font(t.ty_caption)
                    .color(t.text_muted),
            );
        }
        q_block = q_block.child(
            text(q.question.clone())
                .font(t.ty_ui)
                .color(t.text_body)
                .wrap(),
        );
        if !q.options.is_empty() {
            let selected_labels = state
                .bots
                .pending_question_selected
                .get(&q.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut opts_row = row().w_full().gap(6.0).center_y().scroll_x();
            for (opt_idx, opt) in q.options.iter().enumerate() {
                let is_sel = selected_labels.iter().any(|s| s == &opt.label);
                let qid = q.id.clone();
                let lbl = opt.label.clone();
                let multi = q.multi_select;
                let mut chip = el()
                    .key(format!("bot-q-opt-{}-{}-{opt_idx}", req.id.0, q.id))
                    .role("button")
                    .cursor(t.interactive_cursor())
                    .h(28.0)
                    .px(10.0)
                    .radius(8.0)
                    .center()
                    .fill(if is_sel { t.selected } else { t.content_bg })
                    .border(0.5, t.control_border)
                    .on_press(move |s: &mut DesktopState| {
                        s.toggle_bot_question_option(&qid, &lbl, multi);
                    })
                    .child(text(opt.label.clone()).font(t.ty_caption).color(if is_sel {
                        t.text_primary
                    } else {
                        t.text_secondary
                    }));
                if !is_sel {
                    chip = chip.hover(t.hover).press(t.selected);
                }
                opts_row = opts_row.child(instant_interactive(chip));
            }
            q_block = q_block.child(opts_row);
        }

        let empty_edit = TextEdit::new("");
        let edit_ref = state
            .bots
            .pending_question_custom
            .get(&q.id)
            .unwrap_or(&empty_edit);
        let qid_edit = q.id.clone();
        q_block = q_block.child(
            el().w_full()
                .h(32.0)
                .px(10.0)
                .radius(16.0)
                .center_y()
                .fill(t.settings_input_bg)
                .border(0.5, t.control_border)
                .child(
                    TextInput::new(edit_ref)
                        .plain()
                        .label("自定义回答")
                        .placeholder("或输入自定义回答…")
                        .text_style(t.ty_caption)
                        .height(26.0)
                        .width(None)
                        .on_edit(move |s: &mut DesktopState| {
                            s.bots
                                .pending_question_custom
                                .entry(qid_edit.clone())
                                .or_insert_with(|| TextEdit::new(""))
                        })
                        .build(&t.kit),
                ),
        );
        card = card.child(q_block);
    }

    let hid_submit = host_id.clone();
    let rid_submit = req.id.clone();
    let qs_submit = questions;
    card.child(row().w_full().justify_end().child(pill_primary_btn(
        format!("bot-question-submit-{}", req.id.0),
        "提交回答",
        t,
        move |s| {
            s.submit_bot_pending_question(hid_submit.clone(), rid_submit.clone(), qs_submit.clone())
        },
    )))
}

fn build_archived_thread_banner(
    thread_id: pigcode_protocol::ThreadId,
    is_archived_topic: bool,
    full_width_page: bool,
    t: &PigcodeTheme,
) -> El {
    let (banner_copy, restore_label) = if is_archived_topic {
        ("此历史主话题已归档（只读回访）", "恢复为侧线程")
    } else {
        ("此侧线程已归档（只读）", "恢复侧线程")
    };
    let mut bar = row()
        .key("bot-archived-thread-banner")
        .w_full()
        .min_h(44.0)
        .px(14.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .radius(14.0)
        .fill(t.field_bg)
        .border(0.5, t.hairline)
        .child(
            text(banner_copy)
                .font(t.ty_caption)
                .color(t.text_muted)
                .grow(1.0),
        )
        .child(pill_secondary_btn(
            "bot-archived-banner-restore-btn",
            restore_label,
            None,
            false,
            t,
            move |s| s.archive_bot_side_task(thread_id.clone(), false),
        ));
    if !full_width_page {
        bar = bar.max_w(TRANSCRIPT_DOCK_W);
    }
    bar
}

fn build_needs_you_card(
    item: &BotItemSummary,
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let item_composite_key = (item.host_id.clone(), item.id.clone());
    let item_key = format!("{}-{}", item.host_id.0, item.id.0);
    let snooze_trigger_key = format!("bot-item-snooze-btn-{item_key}");
    let snooze_open = state.bots.snooze_menu_item_id.as_ref() == Some(&item_composite_key);

    let item_key_snooze = item_composite_key.clone();
    let mut snooze_btn = row()
        .key(snooze_trigger_key.clone())
        .role("button")
        .label("延后处理")
        .cursor(t.interactive_cursor())
        .h(26.0)
        .px(8.0)
        .gap(4.0)
        .center_y()
        .radius(7.0)
        .fill(if snooze_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut DesktopState| {
            let currently_open = s.bots.snooze_menu_item_id.as_ref() == Some(&item_key_snooze);
            s.close_all_bot_popovers();
            if !currently_open {
                s.bots.snooze_menu_item_id = Some(item_key_snooze.clone());
            }
        })
        .child(icon(&icons::CLOCK, 12.0).color(t.text_muted))
        .child(text("延后").font(t.ty_small).color(t.text_secondary))
        .child(icon(&icons::CHEVRON_DOWN, 10.0).color(t.text_muted));
    if !snooze_open {
        snooze_btn = snooze_btn.hover(t.hover).press(t.selected);
    }

    if snooze_open {
        layer.push(scrim::<DesktopState>("bot-snooze-scrim", |s| {
            s.bots.snooze_menu_item_id = None;
        }));
        let mut menu_col = col().w(128.0).padding(5.0).gap(2.0);
        for &(label, mins) in &[("15 分钟", 15u32), ("1 小时", 60u32), ("3 小时", 180u32)] {
            let hid = item.host_id.clone();
            let iid = item.id.clone();
            menu_col = menu_col.child(instant_interactive(
                row()
                    .key(format!("bot-snooze-opt-{item_key}-{mins}"))
                    .role("button")
                    .cursor(t.interactive_cursor())
                    .w_full()
                    .h(28.0)
                    .px(9.0)
                    .center_y()
                    .radius(6.0)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(move |s: &mut DesktopState| {
                        s.snooze_bot_item(hid.clone(), iid.clone(), mins);
                    })
                    .child(text(label).font(t.ty_caption).color(t.text_primary)),
            ));
        }
        let surface = popover::raised(&t.kit, menu_col, 10.0)
            .key(format!("bot-snooze-popover-{item_key}"))
            .on_press(|_: &mut DesktopState| {});
        layer.push(popover::anchored(
            &t.kit,
            surface,
            &snooze_trigger_key,
            Placement::TopEnd,
            6.0,
        ));
    }

    let header = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            el().h(20.0)
                .px(7.0)
                .radius(10.0)
                .center()
                .fill(t.warning.alpha(if t.dark { 0.20 } else { 0.14 }))
                .child(text("待处理").font(t.ty_small).color(t.warning)),
        )
        .child(
            text(format!("#{}", item.number))
                .font(t.ty_caption)
                .color(t.text_muted),
        )
        .child(
            text(item.title.clone())
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(instant_interactive(snooze_btn));

    let prompt_text = item
        .question
        .as_ref()
        .map(|q| q.prompt.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(item.description.as_str());

    let mut card = col()
        .key(format!("bot-needs-you-card-{item_key}"))
        .w_full()
        .padding(14.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.settings_card_bg)
        .border(1.0, t.settings_card_border)
        .child(header);

    if !prompt_text.trim().is_empty() {
        card = card.child(
            col()
                .key(format!("bot-needs-you-prompt-{item_key}"))
                .w_full()
                .max_h(150.0)
                .px(10.0)
                .py(8.0)
                .radius(8.0)
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text(prompt_text.to_owned())
                        .font(t.ty_cv_mono_sm)
                        .color(t.text_body)
                        .selectable(true)
                        .wrap(),
                ),
        );
    }

    // One-click quick options (highlighting `recommended_index` with primary tint).
    if let Some(q) = &item.question
        && !q.options.is_empty()
    {
        let mut opts_row = row().w_full().gap(8.0).center_y().flex_wrap();
        for (idx, opt_label) in q.options.iter().enumerate() {
            let idx_u32 = idx as u32;
            let is_rec = q.recommended_index == Some(idx_u32);
            let hid = item.host_id.clone();
            let iid = item.id.clone();
            let version = item.version;
            let display_label = if is_rec {
                format!("{opt_label}（推荐）")
            } else {
                opt_label.clone()
            };
            let btn = if is_rec {
                pill_primary_btn(
                    format!("bot-item-opt-{item_key}-{idx}"),
                    display_label,
                    t,
                    move |s| {
                        s.answer_bot_item(hid.clone(), iid.clone(), version, Some(idx_u32), None);
                    },
                )
            } else {
                pill_secondary_btn(
                    format!("bot-item-opt-{item_key}-{idx}"),
                    display_label,
                    None,
                    false,
                    t,
                    move |s| {
                        s.answer_bot_item(hid.clone(), iid.clone(), version, Some(idx_u32), None);
                    },
                )
            };
            opts_row = opts_row.child(btn);
        }
        card = card.child(opts_row);
    }

    // Inline free-text reply bar when allowed.
    let allow_free = item.question.as_ref().is_none_or(|q| q.allow_free_text);
    if allow_free {
        let empty_edit = TextEdit::new("");
        let edit_ref = state
            .bots
            .item_reply_edits
            .get(&item_composite_key)
            .unwrap_or(&empty_edit);
        let key_edit = item_composite_key.clone();
        let key_send = item_composite_key;
        let hid_send = item.host_id.clone();
        let iid_send = item.id.clone();
        let version_send = item.version;

        let input_wrap = el()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(32.0)
            .px(10.0)
            .radius(16.0)
            .center_y()
            .fill(t.settings_input_bg)
            .border(0.5, t.control_border)
            .child(
                TextInput::new(edit_ref)
                    .plain()
                    .label("自定义回复")
                    .placeholder("或输入自定义指令回复…")
                    .text_style(t.ty_caption)
                    .height(26.0)
                    .width(None)
                    .on_edit(move |s: &mut DesktopState| {
                        s.bots
                            .item_reply_edits
                            .entry(key_edit.clone())
                            .or_insert_with(|| TextEdit::new(""))
                    })
                    .build(&t.kit),
            );

        let reply_btn = pill_secondary_btn(
            format!("bot-item-reply-btn-{item_key}"),
            "回复",
            None,
            false,
            t,
            move |s| {
                let text = s
                    .bots
                    .item_reply_edits
                    .get(&key_send)
                    .map(|e| e.text.clone())
                    .unwrap_or_default();
                s.answer_bot_item(
                    hid_send.clone(),
                    iid_send.clone(),
                    version_send,
                    None,
                    Some(text),
                );
            },
        );

        card = card.child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(input_wrap)
                .child(reply_btn),
        );
    }

    card
}

fn build_pinned_messages_bar(
    host_id: &HostId,
    thread_id: &ThreadId,
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> Option<El> {
    let pins = state
        .bots
        .pinned_messages
        .get(&(host_id.clone(), thread_id.clone()))?;
    if pins.is_empty() {
        return None;
    }
    let latest = pins.last()?;
    let open = state.bots.pinned_popover_open;

    if open {
        layer.push(scrim::<DesktopState>("bot-pinned-scrim", |s| {
            s.bots.pinned_popover_open = false;
        }));
        let mut menu = col()
            .w(320.0)
            .max_h(260.0)
            .padding(8.0)
            .gap(4.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        for (idx, pin) in pins.iter().rev().enumerate() {
            if idx > 0 {
                menu = menu.child(hairline(t.hairline).w_full());
            }
            let hid_rm = host_id.clone();
            let tid_rm = thread_id.clone();
            let mk_rm = pin.message_key.clone();
            let author_rm = pin.author_name.clone();
            let prev_rm = pin.preview.clone();
            let tid_jump = thread_id.clone();
            let mk_jump = pin.message_key.clone();
            let msg_available = state.store.timeline(thread_id).is_some_and(|tl| {
                tl.projected_turns().iter().any(|turn| {
                    format!("bot:{}", turn.key) == pin.message_key
                        || format!("user:{}", turn.key) == pin.message_key
                })
            });
            let mut body_col =
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(
                                text(pin.author_name.clone())
                                    .font(t.ty_small)
                                    .color(t.text_muted),
                            )
                            .children((!msg_available).then(|| {
                                text("（已归档或未加载）").font(t.ty_small).color(t.warning)
                            })),
                    )
                    .child(
                        text(pin.preview.clone())
                            .font(t.ty_caption)
                            .color(if msg_available {
                                t.text_primary
                            } else {
                                t.text_muted
                            })
                            .truncate(),
                    );
            body_col = body_col
                .role("button")
                .cursor(t.interactive_cursor())
                .on_press(move |s: &mut DesktopState| {
                    s.jump_to_pinned_bot_message(tid_jump.clone(), mk_jump.clone());
                });
            menu = menu.child(
                row()
                    .key(format!("bot-pinned-item-{}", pin.message_key))
                    .w_full()
                    .py(6.0)
                    .px(6.0)
                    .gap(8.0)
                    .radius(6.0)
                    .center_y()
                    .hover(t.hover)
                    .child(body_col)
                    .child(instant_interactive(
                        el().key(format!("bot-pinned-unpin-{}", pin.message_key))
                            .role("button")
                            .label("取消置顶")
                            .cursor(t.interactive_cursor())
                            .size(22.0, 22.0)
                            .radius(6.0)
                            .center()
                            .hover(t.hover)
                            .press(t.selected)
                            .on_press(move |s: &mut DesktopState| {
                                s.toggle_bot_pin_message(
                                    hid_rm.clone(),
                                    tid_rm.clone(),
                                    mk_rm.clone(),
                                    author_rm.clone(),
                                    prev_rm.clone(),
                                );
                            })
                            .child(icon(&icons::CLOSE, 11.0).color(t.text_muted)),
                    )),
            );
        }
        let surface = popover::raised(&t.kit, menu, 10.0)
            .key("bot-pinned-popover")
            .on_press(|_: &mut DesktopState| {});
        layer.push(popover::anchored(
            &t.kit,
            surface,
            "bot-pinned-bar-trigger",
            Placement::BottomStart,
            4.0,
        ));
    }

    let mut trigger_row = row()
        .key("bot-pinned-bar-trigger")
        .role("button")
        .label("查看置顶消息")
        .cursor(t.interactive_cursor())
        .w_full()
        .h(32.0)
        .px(16.0)
        .gap(8.0)
        .center_y()
        .fill(if open { t.selected } else { t.content_bg })
        .on_press(|s: &mut DesktopState| {
            let next = !s.bots.pinned_popover_open;
            s.close_all_bot_popovers();
            s.bots.pinned_popover_open = next;
        })
        .child(icon(&icons::PIN, 12.0).color(t.text_secondary))
        .child(
            text(format!("已置顶 ({})", pins.len()))
                .font(t.ty_small)
                .color(t.text_secondary),
        )
        .child(
            text(latest.preview.clone())
                .font(t.ty_caption)
                .color(t.text_muted)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(icon(&icons::CHEVRON_DOWN, 11.0).color(t.text_muted));
    if !open {
        trigger_row = trigger_row.hover(t.hover).press(t.selected);
    }
    let trigger = instant_interactive(trigger_row);

    Some(
        col()
            .key("bot-pinned-bar")
            .w_full()
            .child(trigger)
            .child(hairline(t.hairline).w_full()),
    )
}

fn bot_context_ring_icon(
    used_pct: Option<f32>,
    ring_color: Color,
    track_color: Color,
    size: f32,
) -> El {
    let cx = size * 0.5;
    let cy = size * 0.5;
    let stroke_w = 1.6_f32;
    let r = (size - stroke_w) * 0.5 - 0.5;
    let segments = 32usize;
    let full_ring: Vec<[f32; 2]> = (0..segments)
        .map(|i| {
            let a =
                -std::f32::consts::FRAC_PI_2 + (i as f32 / segments as f32) * std::f32::consts::TAU;
            [cx + r * a.cos(), cy + r * a.sin()]
        })
        .collect();

    let mut shape = Shape::new().stroke_with(
        full_ring.clone(),
        true,
        stroke_w,
        LineCap::Round,
        track_color,
    );
    if let Some(pct) = used_pct {
        let clamped = pct.clamp(0.0, 100.0);
        if clamped >= 99.5 {
            shape = shape.stroke_with(full_ring, true, stroke_w, LineCap::Round, ring_color);
        } else if clamped > 0.0 {
            let frac = (clamped / 100.0).max(0.05);
            let steps = ((frac * segments as f32).ceil() as usize).max(5);
            let sweep = frac * std::f32::consts::TAU;
            let arc_pts: Vec<[f32; 2]> = (0..=steps)
                .map(|i| {
                    let a = -std::f32::consts::FRAC_PI_2 + (i as f32 / steps as f32) * sweep;
                    [cx + r * a.cos(), cy + r * a.sin()]
                })
                .collect();
            shape = shape.stroke(arc_pts, stroke_w, ring_color);
        }
    }
    canvas(shape).size(size, size).a11y_hidden()
}

fn format_bot_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn mount_bot_composer_add_menu(t: &PigcodeTheme, layer: &mut Vec<El>) {
    layer.push(scrim::<DesktopState>("bot-composer-add-scrim", |s| {
        s.bots.composer_add_menu_open = false;
    }));

    let menu = col()
        .w(204.0)
        .padding(5.0)
        .gap(2.0)
        .child(instant_interactive(
            row()
                .key("bot-composer-add-files")
                .role("button")
                .cursor(t.interactive_cursor())
                .w_full()
                .h(32.0)
                .px(9.0)
                .gap(8.0)
                .center_y()
                .radius(7.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(|s: &mut DesktopState, tx| {
                    s.bots.composer_add_menu_open = false;
                    let options = FileDialogOptions {
                        title: "选择要发送的图片".into(),
                        ..Default::default()
                    }
                    .filter("图片", &["png", "jpg", "jpeg", "webp", "gif"]);
                    tx.pick_files(options, |s: &mut DesktopState, result, _tx| match result {
                        Ok(Some(files)) => {
                            let _ = s.attach_bot_picked_file_handles(files);
                        }
                        Ok(None) => {}
                        Err(err) => s.show_toast(format!("打开文件选择器失败：{err}")),
                    });
                })
                .child(icon(&icons::FILE_IMAGE, 14.0).color(t.text_secondary))
                .child(
                    text("添加图片附件")
                        .font(t.ty_caption)
                        .color(t.text_primary),
                ),
        ))
        .child(instant_interactive(
            row()
                .key("bot-composer-add-skill")
                .role("button")
                .cursor(t.interactive_cursor())
                .w_full()
                .h(32.0)
                .px(9.0)
                .gap(8.0)
                .center_y()
                .radius(7.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    s.bots.composer_add_menu_open = false;
                    s.bots.composer_skill_picker_open = true;
                    s.bots.composer_skill_search_edit.replace_text("");
                    if let Some((host_id, _)) = s.bots.selected_bot.clone() {
                        s.ensure_host_skills_loaded(&host_id);
                    }
                })
                .child(icon(&icons::SPARK, 14.0).color(t.text_secondary))
                .child(
                    text("插入技能 ($skill)")
                        .font(t.ty_caption)
                        .color(t.text_primary),
                ),
        ))
        .child(instant_interactive(
            row()
                .key("bot-composer-add-side-thread")
                .role("button")
                .cursor(t.interactive_cursor())
                .w_full()
                .h(32.0)
                .px(9.0)
                .gap(8.0)
                .center_y()
                .radius(7.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    s.bots.composer_add_menu_open = false;
                    s.open_create_side_task_modal();
                })
                .child(icon(&icons::GIT_BRANCH, 14.0).color(t.text_secondary))
                .child(
                    text("新建项目话题")
                        .font(t.ty_caption)
                        .color(t.text_primary),
                ),
        ))
        .child(hairline(t.hairline).w_full())
        .child(instant_interactive(
            row()
                .key("bot-composer-new-chat")
                .role("button")
                .cursor(t.interactive_cursor())
                .w_full()
                .h(32.0)
                .px(9.0)
                .gap(8.0)
                .center_y()
                .radius(7.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    s.bots.composer_add_menu_open = false;
                    s.bots.clear_confirmations();
                    s.bots.clear_history_modal_open = true;
                })
                .child(icon(&icons::REFRESH, 13.5).color(t.text_secondary))
                .child(
                    text("归档主对话并新建")
                        .font(t.ty_caption)
                        .color(t.text_primary),
                ),
        ));

    let surface = popover::raised(&t.kit, menu, 10.0)
        .key("bot-composer-add-popover")
        .on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "bot-composer-add-btn",
        Placement::TopStart,
        8.0,
    ));
}

fn mount_bot_composer_skill_picker(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    layer.push(scrim::<DesktopState>("bot-composer-skill-scrim", |s| {
        s.bots.composer_skill_picker_open = false;
    }));

    let q = state
        .bots
        .composer_skill_search_edit
        .text
        .trim()
        .to_ascii_lowercase();
    let bot_skills: Vec<_> = state
        .bots
        .selected_bot
        .as_ref()
        .map(|(hid, bid)| {
            state
                .store
                .bots()
                .skills_for_bot(hid, bid)
                .iter()
                .filter(|sk| {
                    q.is_empty()
                        || sk.slug.to_ascii_lowercase().contains(&q)
                        || sk.name.to_ascii_lowercase().contains(&q)
                        || sk.description.to_ascii_lowercase().contains(&q)
                })
                .take(12)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let global_skills_slice = state
        .bots
        .selected_bot
        .as_ref()
        .map(|(hid, _)| state.global_skills_for_host(hid))
        .unwrap_or(state.settings.skills.as_slice());
    let skills: Vec<_> = global_skills_slice
        .iter()
        .filter(|sk| {
            q.is_empty()
                || sk.name.to_ascii_lowercase().contains(&q)
                || sk.description.to_ascii_lowercase().contains(&q)
        })
        .take(24)
        .collect();

    let search = el()
        .w_full()
        .h(30.0)
        .px(8.0)
        .radius(8.0)
        .center_y()
        .fill(t.field_bg)
        .child(
            TextInput::new(&state.bots.composer_skill_search_edit)
                .plain()
                .label("搜索技能")
                .placeholder("搜索技能名称或描述…")
                .leading_icon(&icons::SEARCH)
                .text_style(t.ty_caption)
                .height(24.0)
                .width(None)
                .on_edit(|s: &mut DesktopState| &mut s.bots.composer_skill_search_edit)
                .build(&t.kit),
        );

    let mut list = col().w_full().max_h(220.0).gap(2.0).scroll(ScrollSpec {
        stick_bottom: false,
    });

    if bot_skills.is_empty() && skills.is_empty() {
        list = list.child(
            el().px(8.0)
                .py(12.0)
                .child(text("暂无匹配技能").font(t.ty_caption).color(t.text_muted)),
        );
    } else {
        for bsk in bot_skills {
            let skill_id = format!("bot-skill:{}", bsk.slug);
            let selected = state.bots.composer_skills.iter().any(|r| r.id == skill_id);
            let bsk_clone = bsk.clone();
            let mut item = row()
                .key(format!("bot-home-skill-pick-{}", bsk.slug))
                .role("button")
                .cursor(t.interactive_cursor())
                .w_full()
                .px(8.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .radius(7.0)
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.attach_bot_home_skill_to_composer(&bsk_clone);
                })
                .child(icon(&icons::BOT, 13.0).color(t.text_secondary))
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(1.5)
                        .child(
                            text(format!("${} · 专属", bsk.slug))
                                .font(t.ty_caption)
                                .color(t.text_primary)
                                .truncate(),
                        )
                        .children((!bsk.description.trim().is_empty()).then(|| {
                            text(bsk.description.clone())
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .truncate()
                        })),
                );
            if selected {
                item = item.child(icon(&icons::CHECK, 12.0).color(t.text_primary));
            } else {
                item = item.hover(t.hover).press(t.selected);
            }
            list = list.child(instant_interactive(item));
        }
        for sk in skills {
            let selected = state.bots.composer_skills.iter().any(|r| r.id == sk.id);
            let sk_clone = sk.clone();
            let mut item = row()
                .key(format!("bot-skill-pick-{}", sk.id))
                .role("button")
                .cursor(t.interactive_cursor())
                .w_full()
                .px(8.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .radius(7.0)
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.attach_bot_composer_skill(&sk_clone);
                })
                .child(icon(&icons::SPARK, 13.0).color(t.text_secondary))
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(1.5)
                        .child(
                            text(format!("${}", sk.name))
                                .font(t.ty_caption)
                                .color(t.text_primary)
                                .truncate(),
                        )
                        .children((!sk.description.trim().is_empty()).then(|| {
                            text(sk.description.clone())
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .truncate()
                        })),
                );
            if selected {
                item = item.child(icon(&icons::CHECK, 12.0).color(t.text_primary));
            } else {
                item = item.hover(t.hover).press(t.selected);
            }
            list = list.child(instant_interactive(item));
        }
    }

    let body = col()
        .w(276.0)
        .padding(8.0)
        .gap(8.0)
        .child(search)
        .child(list);
    let surface = popover::raised(&t.kit, body, 12.0)
        .key("bot-composer-skill-popover")
        .on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "bot-composer-add-btn",
        Placement::TopStart,
        8.0,
    ));
}

fn mount_bot_composer_context_popover(
    usage: Option<&pigcode_protocol::ThreadContextUsage>,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    layer.push(scrim::<DesktopState>("bot-composer-ctx-scrim", |s| {
        s.bots.composer_context_popover_open = false;
    }));

    let mut body = col().w(240.0).padding(12.0).gap(10.0);
    body = body.child(
        row().w_full().center_y().child(
            text("对话上下文")
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .grow(1.0),
        ),
    );

    if let Some(u) = usage {
        let pct_str = u
            .context_window
            .filter(|&w| w > 0)
            .map(|w| {
                let pct = ((u.context_used_tokens as f64 / w as f64) * 100.0).clamp(0.0, 100.0);
                format!(
                    "{} / {} ({:.0}%)",
                    format_bot_tokens(u.context_used_tokens),
                    format_bot_tokens(w),
                    pct.round()
                )
            })
            .unwrap_or_else(|| format!("{} tokens", format_bot_tokens(u.context_used_tokens)));
        body = body
            .child(text(pct_str).font(t.ty_caption).color(t.text_secondary))
            .child(
                text(format!(
                    "累计输入 {} · 输出 {}",
                    format_bot_tokens(u.total_input_tokens),
                    format_bot_tokens(u.total_output_tokens)
                ))
                .font(t.ty_small)
                .color(t.text_muted),
            );
    } else {
        body = body.child(
            text("当前对话上下文很轻，尚无高占用。")
                .font(t.ty_caption)
                .color(t.text_muted)
                .wrap(),
        );
    }

    body = body
        .child(hairline(t.hairline).w_full())
        .child(
            text("仅请求 Agent 原生压缩以释放上下文窗口，保留全部历史消息；如需空白会话请在「+」菜单选择「开启新话题」。")
                .font(t.ty_small)
                .color(t.text_muted)
                .wrap(),
        )
        .child(row().w_full().justify_end().child(pill_secondary_btn(
            "bot-composer-compact-btn",
            "压缩当前上下文",
            Some(&icons::REFRESH),
            false,
            t,
            |s| s.compact_active_bot_thread(),
        )));

    let surface = popover::raised(&t.kit, body, 12.0)
        .key("bot-composer-context-popover")
        .on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "bot-composer-context-btn",
        Placement::TopEnd,
        8.0,
    ));
}

fn build_bot_composer(
    bot: &BotSummary,
    active_tid: Option<&ThreadId>,
    running: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let placeholder = if running {
        match state.bots.busy_message_mode {
            RunningSendMode::Queue => {
                format!("回复进行中，继续输入以加入 {} 的待发队列…", bot.name)
            }
            RunningSendMode::Steer => format!("回复进行中，发送将中断并插话给 {}…", bot.name),
        }
    } else {
        format!("发消息给 {}", bot.name)
    };
    let has_text = !state.bots.chat_composer_edit.text.trim().is_empty();
    let has_images = !state.bots.composer_images.is_empty();
    let has_skills = !state.bots.composer_skills.is_empty();
    let has_input = has_text || has_images || has_skills;

    let add_open = state.bots.composer_add_menu_open || state.bots.composer_skill_picker_open;
    let mut add_btn = el()
        .key("bot-composer-add-btn")
        .role("button")
        .label("添加附件、技能或新建对话")
        .help("添加附件、技能或新建对话")
        .help_above()
        .cursor(t.interactive_cursor())
        .size(30.0, 30.0)
        .radius(15.0)
        .center()
        .fill(if add_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            let next = !s.bots.composer_add_menu_open;
            s.close_all_bot_popovers();
            s.bots.composer_add_menu_open = next;
        })
        .child(icon(&icons::PLUS, 15.0).color(t.text_secondary));
    if !add_open {
        add_btn = add_btn.hover(t.hover).press(t.selected);
    }

    if state.bots.composer_add_menu_open {
        mount_bot_composer_add_menu(t, layer);
    } else if state.bots.composer_skill_picker_open {
        mount_bot_composer_skill_picker(state, t, layer);
    }

    let editor = TextArea::new(&state.bots.chat_composer_edit)
        .plain()
        .label("Bot 对话输入框")
        .placeholder(placeholder)
        .auto_grow(1, 5)
        .width(None)
        .on_edit(|s: &mut DesktopState| &mut s.bots.chat_composer_edit)
        .on_key(move |s: &mut DesktopState, ev, _tx| {
            if ev.key == Key::Enter
                && !ev.mods.shift
                && !ev.mods.alt
                && s.bots.chat_composer_edit.preedit().is_none()
            {
                s.send_bot_chat_message();
                return true;
            }
            false
        })
        .build(&t.kit)
        .key("bot-chat-composer-input");

    // Context usage circular ring (OpenBot right-side ring before send button).
    let ctx_usage = state.active_bot_thread_context_usage();
    let ctx_pct = ctx_usage.as_ref().and_then(|u| {
        u.context_window
            .filter(|&w| w > 0)
            .map(|w| ((u.context_used_tokens as f64 / w as f64) * 100.0).clamp(0.0, 100.0) as f32)
    });
    let ctx_open = state.bots.composer_context_popover_open;
    let ring_color = match ctx_pct {
        Some(p) if p >= 85.0 => t.danger,
        Some(p) if p >= 70.0 => t.warning,
        _ => t.text_secondary,
    };
    let track_color = t.text_muted.alpha(if t.dark { 0.28 } else { 0.22 });
    let mut ctx_btn = el()
        .key("bot-composer-context-btn")
        .role("button")
        .label("查看上下文用量")
        .help("上下文用量")
        .help_above()
        .cursor(t.interactive_cursor())
        .size(28.0, 28.0)
        .radius(14.0)
        .center()
        .fill(if ctx_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            let next = !s.bots.composer_context_popover_open;
            s.close_all_bot_popovers();
            s.bots.composer_context_popover_open = next;
        })
        .child(bot_context_ring_icon(
            ctx_pct,
            ring_color,
            track_color,
            16.0,
        ));
    if !ctx_open {
        ctx_btn = ctx_btn.hover(t.hover).press(t.selected);
    }
    if ctx_open {
        mount_bot_composer_context_popover(ctx_usage.as_ref(), t, layer);
    }

    let mut right_controls = row()
        .gap(5.0)
        .center_y()
        .child(instant_interactive(ctx_btn));

    if running {
        right_controls = right_controls.child(instant_interactive(
            el().key("bot-chat-stop-btn")
                .role("button")
                .label("停止运行")
                .help("停止运行")
                .help_above()
                .cursor(t.interactive_cursor())
                .size(30.0, 30.0)
                .radius(15.0)
                .center()
                .fill(t.danger)
                .on_press(|s: &mut DesktopState| s.interrupt_bot_chat_run())
                .child(icon(&icons::STOP_CIRCLE, 15.0).color(Color::WHITE)),
        ));
    }
    if !running || has_input {
        right_controls = right_controls.child(instant_interactive(
            el().key("bot-chat-send-btn")
                .role("button")
                .label("发送消息")
                .help(if running {
                    match state.bots.busy_message_mode {
                        RunningSendMode::Queue => "加入待发队列",
                        RunningSendMode::Steer => "中断并插话发送",
                    }
                } else {
                    "发送消息"
                })
                .help_above()
                .cursor(t.interactive_cursor())
                .size(30.0, 30.0)
                .radius(15.0)
                .center()
                .fill(if has_input { t.primary_bg } else { t.field_bg })
                .on_press(|s: &mut DesktopState| s.send_bot_chat_message())
                .child(icon(&icons::ARROW_UP, 14.5).color(if has_input {
                    t.primary_fg
                } else {
                    t.text_muted
                })),
        ));
    }

    let has_stack_top = state.bots.reply_quote.is_some()
        || !state.bots.composer_skills.is_empty()
        || !state.bots.composer_images.is_empty();

    let mut card = col()
        .key("bot-chat-composer-card")
        .w_full()
        .radius(if has_stack_top { 18.0 } else { 22.0 })
        .fill(t.composer_bg)
        .border(0.5, t.control_border);

    // 1. Optional ReplyQuote banner inside composer shell.
    if let Some(quote) = &state.bots.reply_quote {
        card = card
            .child(
                row()
                    .key("bot-composer-reply-quote")
                    .w_full()
                    .px(12.0)
                    .py(7.0)
                    .gap(8.0)
                    .center_y()
                    .child(icon(&icons::REPLY, 12.5).color(t.text_muted))
                    .child(
                        text(format!("回复 {}：{}", quote.author_name, quote.preview))
                            .font(t.ty_caption)
                            .color(t.text_secondary)
                            .truncate()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0),
                    )
                    .child(instant_interactive(
                        el().key("bot-composer-reply-clear")
                            .role("button")
                            .label("取消引用")
                            .cursor(t.interactive_cursor())
                            .size(20.0, 20.0)
                            .radius(10.0)
                            .center()
                            .hover(t.hover)
                            .press(t.selected)
                            .on_press(|s: &mut DesktopState| s.clear_bot_reply_quote())
                            .child(icon(&icons::CLOSE, 11.0).color(t.text_muted)),
                    )),
            )
            .child(hairline(t.hairline).w_full());
    }

    // 2. Optional attached images & `$skill` chips strip inside composer shell.
    if !state.bots.composer_images.is_empty() || !state.bots.composer_skills.is_empty() {
        let mut strip = row()
            .key("bot-composer-attachments-strip")
            .w_full()
            .px(12.0)
            .pt(8.0)
            .pb(4.0)
            .gap(6.0)
            .flex_wrap()
            .center_y();

        for (idx, draft) in state.bots.composer_images.iter().enumerate() {
            let preview_img = state
                .composer_image_handles
                .get(&draft.local_id)
                .filter(|img| img.is_ready());
            let mut tile = el()
                .key(format!("bot-composer-img-{}", draft.local_id))
                .size(44.0, 44.0)
                .radius(8.0)
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .clip_rounded(8.0);
            if let Some(handle) = preview_img {
                tile = tile.child(
                    el().w_full()
                        .h_full()
                        .pixels_fit(handle.pixels(), SurfaceFit::Fill),
                );
            } else {
                tile = tile
                    .center()
                    .child(icon(&icons::FILE_IMAGE, 16.0).color(t.text_muted));
            }
            strip = strip.child(
                el().size(48.0, 48.0)
                    .center()
                    .child(tile)
                    .child(instant_interactive(
                        el().key(format!("bot-composer-img-rm-{idx}"))
                            .pin(Some(0.0), Some(0.0), None, None)
                            .role("button")
                            .label("移除图片")
                            .cursor(t.interactive_cursor())
                            .size(16.0, 16.0)
                            .radius(8.0)
                            .fill(t.text_primary)
                            .center()
                            .on_press(move |s: &mut DesktopState| s.remove_bot_composer_image(idx))
                            .child(icon(&icons::CLOSE, 9.5).color(t.content_bg)),
                    )),
            );
        }

        for (idx, sk) in state.bots.composer_skills.iter().enumerate() {
            strip = strip.child(
                row()
                    .key(format!("bot-composer-skill-chip-{}", sk.id))
                    .h(24.0)
                    .pl(8.0)
                    .pr(5.0)
                    .gap(4.0)
                    .center_y()
                    .radius(12.0)
                    .fill(t.selected)
                    .child(icon(&icons::SPARK, 11.0).color(t.text_secondary))
                    .child(
                        text(format!("${}", sk.name))
                            .font(t.ty_small)
                            .color(t.text_primary),
                    )
                    .child(instant_interactive(
                        el().key(format!("bot-composer-skill-rm-{idx}"))
                            .role("button")
                            .label("移除技能")
                            .cursor(t.interactive_cursor())
                            .size(16.0, 16.0)
                            .radius(8.0)
                            .center()
                            .hover(t.hover)
                            .on_press(move |s: &mut DesktopState| s.remove_bot_composer_skill(idx))
                            .child(icon(&icons::CLOSE, 9.5).color(t.text_muted)),
                    )),
            );
        }

        card = card.child(strip);
    }

    // 3. Main input row: `+` | editor | context ring | send/stop
    card = card.child(
        row()
            .w_full()
            .min_h(44.0)
            .pl(7.0)
            .pr(7.0)
            .py(6.5)
            .gap(8.0)
            .center_y()
            .child(instant_interactive(add_btn))
            .child(el().grow(1.0).shrink().min_w(0.0).child(editor))
            .child(right_controls),
    );

    // Wrap optional queued messages above the composer shell.
    let queued = active_tid
        .and_then(|tid| {
            state
                .bots
                .queued_messages
                .get(&(bot.host_id.clone(), tid.clone()))
        })
        .filter(|q| !q.is_empty());

    let mut wrapper = col().w_full().gap(6.0);
    if let (Some(tid), Some(items)) = (active_tid, queued) {
        for (idx, qm) in items.iter().enumerate() {
            let hid_cancel = bot.host_id.clone();
            let tid_cancel = tid.clone();
            let preview_label = if qm.images.is_empty() {
                format!("待发队列：{}", qm.text)
            } else if qm.text.is_empty() {
                format!("待发队列：[{} 张图片]", qm.images.len())
            } else {
                format!("待发队列（含 {} 张图）：{}", qm.images.len(), qm.text)
            };
            wrapper = wrapper.child(
                row()
                    .key(format!("bot-queued-msg-{idx}"))
                    .w_full()
                    .px(12.0)
                    .py(6.0)
                    .gap(8.0)
                    .center_y()
                    .radius(12.0)
                    .fill(t.field_bg)
                    .child(icon(&icons::CLOCK, 12.0).color(t.text_muted))
                    .child(
                        text(preview_label)
                            .font(t.ty_caption)
                            .color(t.text_secondary)
                            .truncate()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0),
                    )
                    .child(instant_interactive(
                        el().key(format!("bot-queued-cancel-{idx}"))
                            .role("button")
                            .label("取消排队消息")
                            .cursor(t.interactive_cursor())
                            .size(20.0, 20.0)
                            .radius(10.0)
                            .center()
                            .hover(t.hover)
                            .on_press(move |s: &mut DesktopState| {
                                s.cancel_bot_queued_message(&hid_cancel, &tid_cancel, idx);
                            })
                            .child(icon(&icons::CLOSE, 11.0).color(t.text_muted)),
                    )),
            );
        }
    }
    wrapper = wrapper.child(card);

    if !state.appearance.full_width_page {
        wrapper = wrapper.max_w(TRANSCRIPT_DOCK_W);
    }
    wrapper
}

/// Resolved label + tooltip for the Bot chat header model chip (`P2-5`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BotHeaderModelDisplay {
    pub label: String,
    pub help: String,
}

/// Computes the Bot chat header model chip strictly distinguishing:
/// 1. Adapter-reported actual executed model for the current/latest run (`执行模型 · ...`, with
///    fallback annotation when different from `RunStarted.model_id`),
/// 2. Planned starting model while a new run is starting or if the Adapter never reported one
///    (`启动模型 · ...`), and
/// 3. Bot/Agent configured default model when no session exists or starting on native default
///    (`默认模型 · ...`).
pub(crate) fn resolve_bot_header_model_display(
    state: &DesktopState,
    bot: &BotSummary,
) -> BotHeaderModelDisplay {
    use pigcode_protocol::{RunId, ThreadEventPayload, ThreadStatus};

    let active_thread_id = state.active_bot_thread_id().map(|(_, tid)| tid);
    let active_thread_summary = active_thread_id
        .as_ref()
        .and_then(|tid| state.store.thread(tid));
    let timeline = active_thread_id
        .as_ref()
        .and_then(|tid| state.store.timeline(tid));

    let mut latest_start_run_id: Option<RunId> = None;
    let mut latest_planned_model: Option<String> = None;
    let mut latest_start_agent: Option<String> = None;
    let mut latest_start_instance: Option<String> = None;
    let mut latest_run_terminated = false;

    if let Some(tl) = timeline {
        for ev in tl.events.iter().rev() {
            match &ev.payload {
                ThreadEventPayload::RunCompleted { .. }
                | ThreadEventPayload::RunFailed { .. }
                | ThreadEventPayload::RunInterrupted { .. } => {
                    if latest_start_run_id.is_none() {
                        latest_run_terminated = true;
                    }
                }
                ThreadEventPayload::RunStarted {
                    agent_id,
                    instance_id,
                    model_id,
                } => {
                    latest_start_run_id = ev.run_id.clone();
                    latest_planned_model = model_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                    latest_start_agent = agent_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                    latest_start_instance = instance_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                    break;
                }
                _ => {}
            }
        }
    }

    let summary_last_run_id = active_thread_summary.and_then(|th| th.last_run_id.clone());
    let latest_run_id = latest_start_run_id.clone().or(summary_last_run_id);
    let summary_is_active = active_thread_summary.is_some_and(|th| {
        matches!(
            th.status,
            ThreadStatus::Queued | ThreadStatus::Running | ThreadStatus::WaitingApproval
        )
    });
    let is_run_active =
        summary_is_active || (latest_start_run_id.is_some() && !latest_run_terminated);

    let effective_agent_id = latest_start_agent
        .as_deref()
        .or_else(|| {
            active_thread_summary
                .and_then(|th| th.last_agent_id.as_deref())
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            active_thread_summary
                .map(|th| th.default_agent_id.as_str())
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or(bot.default_agent_id.as_str());
    let effective_instance_id = latest_start_instance
        .as_deref()
        .or_else(|| active_thread_summary.and_then(|th| th.default_instance_id.as_deref()))
        .or(bot.default_instance_id.as_deref());

    let observed_for_latest: Option<&str> = active_thread_summary.and_then(|th| {
        let model = th
            .observed_model_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        match (&latest_run_id, &th.observed_model_run_id) {
            (Some(cur_rid), Some(obs_rid)) if cur_rid == obs_rid => Some(model),
            (None, _) if !is_run_active => Some(model),
            _ => None,
        }
    });

    if let Some(actual_id) = observed_for_latest {
        let actual_name = state.resolve_bot_model_display_name(
            &bot.host_id,
            effective_agent_id,
            effective_instance_id,
            Some(actual_id),
        );
        let fallback_from = latest_planned_model
            .as_deref()
            .filter(|planned| !planned.eq_ignore_ascii_case(actual_id))
            .map(|planned| {
                state.resolve_bot_model_display_name(
                    &bot.host_id,
                    effective_agent_id,
                    effective_instance_id,
                    Some(planned),
                )
            });
        let help = if let Some(planned_name) = fallback_from {
            format!(
                "实际执行模型：{actual_name}（启动计划：{planned_name}，运行时已回退；点击打开 Bot 设置）"
            )
        } else if is_run_active {
            format!("当前实际执行模型：{actual_name}（由 Agent 返回，点击打开 Bot 设置）")
        } else {
            format!("最近实际执行模型：{actual_name}（由 Agent 返回，点击打开 Bot 设置）")
        };
        return BotHeaderModelDisplay {
            label: format!("执行模型 · {actual_name}"),
            help,
        };
    }

    if let Some(planned_id) = latest_planned_model.as_deref() {
        let planned_name = state.resolve_bot_model_display_name(
            &bot.host_id,
            effective_agent_id,
            effective_instance_id,
            Some(planned_id),
        );
        let help = if is_run_active {
            format!(
                "启动计划模型：{planned_name}（等待 Agent 返回实际执行模型，点击打开 Bot 设置）"
            )
        } else {
            format!("最近启动模型：{planned_name}（Agent 未返回实际执行模型，点击打开 Bot 设置）")
        };
        return BotHeaderModelDisplay {
            label: format!("启动模型 · {planned_name}"),
            help,
        };
    }

    let default_model_id = bot
        .default_model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let default_name = state.resolve_bot_model_display_name(
        &bot.host_id,
        effective_agent_id,
        effective_instance_id,
        default_model_id,
    );
    let help = if is_run_active {
        format!(
            "默认配置模型：{default_name}（正在启动，等待 Agent 返回实际执行模型，点击打开 Bot 设置）"
        )
    } else if latest_run_id.is_some() {
        format!("默认配置模型：{default_name}（Agent 未返回实际执行模型，点击打开 Bot 设置）")
    } else {
        format!("默认配置模型：{default_name}（尚未执行，点击打开 Bot 设置）")
    };
    BotHeaderModelDisplay {
        label: format!("默认模型 · {default_name}"),
        help,
    }
}
