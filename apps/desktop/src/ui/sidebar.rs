//! Secondary navigation sidebar matching legacy Pigcode Electron (`workspace-sidebar.tsx`,
//! `sidebar-rows.tsx`, `sidebar-menu.tsx`, `sidebar-row-menus.ts`):
//! - Fixed top nav (`新会话` with `⌘N` hint, `定时任务`) above the scrollable project/thread list.
//! - Real 「自定义侧栏」 (`SidebarMenu`) supporting grouping (project / updated / status),
//!   sorting, time/archived visibility toggles, status filters, and mark-all-read.
//! - Interactive project rows: click to expand/collapse (`FOLDER_OPEN` / `FOLDER`), hover to
//!   reveal trailing `+` (new thread in that project), right-click context menu (new thread,
//!   browse files, move up/down, remove).
//! - Interactive thread rows: click to open & mark read, right-click context menu (pin/unpin,
//!   mark read/unread, archive/unarchive), zero secondary hover darkening on active rows.
//! - NO bottom host bar (host management & adding hosts live exclusively in Settings).

use pigcode_protocol::{AgentModelSelection, HostId};
use pigcode_protocol::{ProjectId, ThreadStatus, WorktreeStatus};
use rune::{Anim, Color, El, Icon, ScrollSpec, Tx, col, el, hairline, icon, row, text};
use rune_kit::{Menu, MenuEntry, MenuItem, Placement, TextInput, popover, scrim};

use crate::state::{
    DesktopState, HomeView, PrimaryNav, ProjectUiItem, SettingsSection, SidebarContextMenu,
    SidebarGrouping, SidebarStatusScope, SidebarThreadOrder, ThreadDisplay, WorkbenchTab,
    WorkbenchTabKind,
};
use crate::ui::icons;
use crate::ui::theme::{HostDotColor, PigcodeTheme, hex_rgba};

pub fn build_sidebar(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    match state.nav {
        PrimaryNav::Home => build_work_sidebar(state, t, layer),
        PrimaryNav::Bots => crate::ui::bots::list::build_bot_list(state, t, layer),
        PrimaryNav::Usage => el().w_full().h_full().fill(t.pane_bg),
        PrimaryNav::Settings => build_settings_sidebar(state, t),
    }
}

fn build_work_sidebar(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let new_thread_sc = if cfg!(target_os = "macos") {
        "⌘N"
    } else {
        "Ctrl N"
    };

    // Fixed top navigation matching legacy `WorkspaceSidebarHead` (`workspace-sidebar-layout.tsx`):
    // `新会话` is an action; `定时任务` stays inside Home (`HomeView::Schedules`) and highlights when active.
    let schedules_active = matches!(state.home_view, HomeView::Schedules);
    let fixed_head = col()
        .key("sidebar-fixed-head")
        .w_full()
        .px(10.0)
        .pt(10.0)
        .pb(4.0)
        .gap(2.0)
        .child(
            flat_nav_row(
                "sidebar-new-thread",
                &icons::PENCIL,
                "新会话",
                Some(new_thread_sc),
                false,
                t,
            )
            .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| s.open_new_thread(tx)),
        )
        .child(
            flat_nav_row(
                "sidebar-schedules",
                &icons::CLOCK,
                "定时任务",
                None,
                schedules_active,
                t,
            )
            .on_press(|s: &mut DesktopState| s.open_schedules()),
        );

    // Customize sidebar menu (`SidebarMenu`) attached to the sliders icon in the section header.
    let filter_active = state.sidebar_status_scope != SidebarStatusScope::All
        || state.sidebar_show_archived
        || state.sidebar_grouping != SidebarGrouping::Project;

    let mut filter_trigger = el()
        .key("sidebar-filter-btn")
        .role("button")
        .label("自定义侧栏")
        .help("自定义侧栏")
        .size(26.0, 26.0)
        .radius(6.0)
        .center()
        .cursor(t.interactive_cursor())
        .fill(if state.sidebar_menu_open || filter_active {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            s.sidebar_menu_open = !s.sidebar_menu_open;
        })
        .child(
            icon(&icons::SLIDERS, 16.0).color(if state.sidebar_menu_open || filter_active {
                t.text_primary
            } else {
                t.text_muted
            }),
        );
    if !(state.sidebar_menu_open || filter_active) {
        filter_trigger = filter_trigger.hover(t.hover).press(t.selected);
    }

    if state.sidebar_menu_open {
        mount_sidebar_customize_popover(state, filter_active, t, layer);
    }

    let filter_btn = filter_trigger;

    let section_title = match state.sidebar_grouping {
        SidebarGrouping::Project => "项目",
        SidebarGrouping::Updated | SidebarGrouping::Status => "会话",
    };

    let section_header = row()
        .key("sidebar-projects-header")
        .w_full()
        .h(26.0)
        .px(8.0)
        .mt(4.0)
        .gap(2.0)
        .center_y()
        .child(
            text(section_title)
                .font(t.ty_caption)
                .color(t.text_muted)
                .grow(1.0),
        )
        .child(filter_btn)
        .child(
            small_icon_btn(
                "sidebar-add-project-btn",
                "添加项目",
                &icons::FOLDER_PLUS,
                t,
            )
            .on_press(|s: &mut DesktopState| {
                s.pick_and_add_project();
            }),
        );

    let visible_threads = filtered_sorted_threads(state);
    let mut list_groups = col().key("sidebar-project-groups").w_full().gap(14.0);

    // Pinned threads float in their own top section (matching legacy `workspace-sidebar.tsx` and
    // ZCode's `pinned` list: capped at 20 with toggleable 「显示更多」 / 「显示更少」).
    let pinned_threads: Vec<&ThreadDisplay> = visible_threads
        .iter()
        .copied()
        .filter(|th| th.pinned)
        .collect();
    if !pinned_threads.is_empty() {
        let mut pinned_group = col().key("sidebar-pinned-group").w_full().gap(2.0).child(
            row()
                .px(8.0)
                .py(2.0)
                .gap(5.0)
                .center_y()
                .child(icon(&icons::PIN, 10.5).color(t.text_muted))
                .child(text("置顶").font(t.ty_small).color(t.text_muted)),
        );
        let pinned_active_beyond = matches!(
            &state.home_view,
            HomeView::Thread(active_id)
                if pinned_threads
                    .iter()
                    .position(|th| &th.id == active_id)
                    .is_some_and(|idx| idx >= DesktopState::SIDEBAR_PINNED_LIMIT)
        ) && !state.sidebar_group_user_folded.contains("pinned");
        let pinned_expanded = state.sidebar_pinned_expanded || pinned_active_beyond;
        let pinned_slice = if pinned_expanded {
            &pinned_threads[..]
        } else {
            &pinned_threads[..pinned_threads.len().min(DesktopState::SIDEBAR_PINNED_LIMIT)]
        };
        for th in pinned_slice {
            pinned_group = pinned_group.child(build_thread_row(th, true, state, t));
        }
        if pinned_threads.len() > DesktopState::SIDEBAR_PINNED_LIMIT {
            let (btn_key, label) = if pinned_expanded {
                ("sidebar-show-less-pinned", "显示更少")
            } else {
                ("sidebar-show-more-pinned", "显示更多")
            };
            pinned_group = pinned_group.child(
                row().w_full().pl(20.0).pt(1.0).child(
                    row()
                        .key(btn_key)
                        .role("button")
                        .label(label)
                        .h(22.0)
                        .px(6.0)
                        .radius(5.0)
                        .center_y()
                        .cursor(t.interactive_cursor())
                        .fill(Color::TRANSPARENT)
                        .hover(t.hover)
                        .press(t.selected)
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .press_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                            tx.instant();
                            if pinned_expanded {
                                s.sidebar_pinned_expanded = false;
                                s.sidebar_group_user_folded.insert("pinned".into());
                            } else {
                                s.sidebar_pinned_expanded = true;
                                s.sidebar_group_user_folded.remove("pinned");
                            }
                        })
                        .child(text(label).font(t.ty_caption).color(t.text_muted)),
                ),
            );
        }
        list_groups = list_groups.child(pinned_group);
    }

    let unpinned: Vec<&ThreadDisplay> = visible_threads
        .iter()
        .copied()
        .filter(|th| !th.pinned)
        .collect();

    match state.sidebar_grouping {
        SidebarGrouping::Project => {
            if state.projects.is_empty() {
                let empty_projects = col()
                    .key("sidebar-empty-projects")
                    .w_full()
                    .px(4.0)
                    .py(5.0)
                    .child(
                        row()
                            .key("sidebar-empty-add-project")
                            .role("button")
                            .label("添加项目文件夹")
                            .w_full()
                            .min_w(0.0)
                            .min_h(46.0)
                            .px(10.0)
                            .gap(9.0)
                            .center_y()
                            .radius(9.0)
                            .fill(t.field_bg)
                            .cursor(t.interactive_cursor())
                            .hover(t.hover)
                            .press(t.selected)
                            .on_press(|s: &mut DesktopState| s.pick_and_add_project())
                            .child(icon(&icons::FOLDER, 17.0).color(t.text_secondary))
                            .child(
                                text("添加项目文件夹")
                                    .font(t.ty_caption)
                                    .color(t.text_secondary)
                                    .grow(1.0)
                                    .shrink()
                                    .truncate(),
                            )
                            .child(icon(&icons::CHEVRON_RIGHT, 11.0).color(t.text_muted)),
                    );
                list_groups = list_groups.child(empty_projects);
            }
            for proj in &state.projects {
                let open = state.expanded_projects.contains(&proj.id);
                let proj_threads: Vec<&ThreadDisplay> = unpinned
                    .iter()
                    .copied()
                    .filter(|th| th.project_id == proj.id)
                    .collect();

                let mut group = col()
                    .key(format!("proj-group-{}", proj.id))
                    .w_full()
                    .gap(4.0)
                    .child(build_project_row(proj, open, proj_threads.len(), state, t));

                if open {
                    if proj.is_git {
                        group =
                            group.child(build_git_project_worktrees(proj, &proj_threads, state, t));
                    } else if proj_threads.is_empty() {
                        group = group.child(
                            el().pl(26.0)
                                .py(4.0)
                                .child(text("还没有会话").font(t.ty_small).color(t.text_muted)),
                        );
                    } else {
                        let bucket_key = format!("proj::{}", proj.id);
                        let step = DesktopState::SIDEBAR_GROUP_PAGE_SIZE;
                        let limit = compute_visible_limit(state, &bucket_key, step, &proj_threads);
                        let shown = proj_threads.len().min(limit);
                        let mut threads_col = col().w_full().pl(10.0).gap(2.0);
                        for th in &proj_threads[..shown] {
                            threads_col = threads_col.child(build_compact_thread_row(th, state, t));
                        }
                        if let Some(pager) = build_sidebar_pagination_row(
                            &bucket_key,
                            step,
                            shown,
                            proj_threads.len(),
                            37.0,
                            t,
                        ) {
                            threads_col = threads_col.child(pager);
                        }
                        group = group.child(threads_col);
                    }
                }
                list_groups = list_groups.child(group);
            }
        }
        SidebarGrouping::Updated => {
            if unpinned.is_empty() {
                list_groups = list_groups.child(
                    el().px(10.0).py(8.0).child(
                        text("没有匹配的会话")
                            .font(t.ty_caption)
                            .color(t.text_muted),
                    ),
                );
            } else {
                let bucket_key = "flat::updated";
                let step = DesktopState::SIDEBAR_FLAT_PAGE_SIZE;
                let limit = compute_visible_limit(state, bucket_key, step, &unpinned);
                let shown = unpinned.len().min(limit);
                let mut flat = col().w_full().gap(2.0);
                for th in &unpinned[..shown] {
                    flat = flat.child(build_thread_row(th, true, state, t));
                }
                if let Some(pager) =
                    build_sidebar_pagination_row(bucket_key, step, shown, unpinned.len(), 26.0, t)
                {
                    flat = flat.child(pager);
                }
                list_groups = list_groups.child(flat);
            }
        }
        SidebarGrouping::Status => {
            let buckets = [
                ("等待审批", ThreadStatus::WaitingApproval),
                ("运行中", ThreadStatus::Running),
                ("空闲", ThreadStatus::Idle),
                ("已完成", ThreadStatus::Completed),
                ("失败", ThreadStatus::Failed),
            ];
            let mut any = false;
            for (label, status) in buckets {
                let matching: Vec<&ThreadDisplay> = unpinned
                    .iter()
                    .copied()
                    .filter(|th| th.status == status)
                    .collect();
                if matching.is_empty() {
                    continue;
                }
                any = true;
                let bucket_key = format!("status::{label}");
                let step = DesktopState::SIDEBAR_FLAT_PAGE_SIZE;
                let limit = compute_visible_limit(state, &bucket_key, step, &matching);
                let shown = matching.len().min(limit);
                let mut sec = col().w_full().gap(2.0).child(
                    el().px(8.0)
                        .py(2.0)
                        .child(text(label).font(t.ty_small).color(t.text_muted)),
                );
                for th in &matching[..shown] {
                    sec = sec.child(build_thread_row(th, true, state, t));
                }
                if let Some(pager) =
                    build_sidebar_pagination_row(&bucket_key, step, shown, matching.len(), 26.0, t)
                {
                    sec = sec.child(pager);
                }
                list_groups = list_groups.child(sec);
            }
            if !any {
                list_groups = list_groups.child(
                    el().px(10.0).py(8.0).child(
                        text("没有匹配的会话")
                            .font(t.ty_caption)
                            .color(t.text_muted),
                    ),
                );
            }
        }
    }

    // Mount active right-click context menu (for either a project row or a thread row).
    mount_sidebar_context_menu(state, t, layer);

    let scroll_body = col()
        .key("sidebar-work-scroll")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(10.0)
        .pb(12.0)
        .gap(4.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(section_header)
        .child(list_groups);

    col()
        .key("work-sidebar")
        .w(state.sidebar_width)
        .min_w(0.0)
        .h_full()
        .clip_rounded(0.0)
        .fill(t.pane_bg)
        .child(fixed_head)
        .child(scroll_body)
}

fn filtered_sorted_threads(state: &DesktopState) -> Vec<&ThreadDisplay> {
    let mut items: Vec<&ThreadDisplay> = state
        .threads
        .iter()
        .filter(|th| {
            // Tuck delegated cross-agent child threads out of top-level sidebar clutter unless
            // currently opened directly in the main view.
            let is_open_in_main = matches!(&state.home_view, HomeView::Thread(id) if id == &th.id);
            if !is_open_in_main && state.is_delegated_child_thread(&th.id) {
                return false;
            }
            if !state.sidebar_show_archived && th.archived {
                return false;
            }
            match state.sidebar_status_scope {
                SidebarStatusScope::All => true,
                SidebarStatusScope::Attention => matches!(
                    th.status,
                    ThreadStatus::WaitingApproval | ThreadStatus::Running | ThreadStatus::Failed
                ),
                SidebarStatusScope::Unread => th.unread,
            }
        })
        .collect();

    match state.sidebar_thread_order {
        SidebarThreadOrder::Updated => {
            items.sort_by_key(|b| std::cmp::Reverse(b.updated_rank));
        }
        SidebarThreadOrder::Status => {
            items.sort_by(|a, b| {
                status_priority(a.status)
                    .cmp(&status_priority(b.status))
                    .then_with(|| b.updated_rank.cmp(&a.updated_rank))
            });
        }
    }
    items
}

fn status_priority(status: ThreadStatus) -> u8 {
    match status {
        ThreadStatus::WaitingApproval => 0,
        ThreadStatus::Running => 1,
        ThreadStatus::Failed => 2,
        ThreadStatus::Idle => 3,
        ThreadStatus::Completed => 4,
        _ => 5,
    }
}

/// Computes the visible thread count for a sidebar group (matching ZCode `TaskList` pagination):
/// defaults to `step` (5 per project/worktree bucket, 20 per flat/status list) and automatically
/// rounds up to reveal the active thread unless the user explicitly clicked 「显示更少」.
fn compute_visible_limit(
    state: &DesktopState,
    bucket_key: &str,
    step: usize,
    threads: &[&ThreadDisplay],
) -> usize {
    let stored = state.sidebar_group_visible_limit(bucket_key, step);
    let active_idx = match &state.home_view {
        HomeView::Thread(active_id) => threads.iter().position(|th| &th.id == active_id),
        _ => None,
    };
    if let Some(idx) = active_idx
        && idx >= stored
        && !state.sidebar_group_user_folded.contains(bucket_key)
    {
        ((idx / step) + 1) * step
    } else {
        stored
    }
}

/// Quiet borderless 「显示更多」 / 「显示更少」 trigger aligned directly beneath thread titles.
fn build_sidebar_pagination_row(
    bucket_key: &str,
    step: usize,
    shown_count: usize,
    total_count: usize,
    align_left_px: f32,
    t: &PigcodeTheme,
) -> Option<El> {
    if total_count <= step {
        return None;
    }
    let remaining = total_count.saturating_sub(shown_count);
    let key_owned = bucket_key.to_owned();
    let (btn_key, label, tooltip, on_expand) = if remaining > 0 {
        let next_batch = remaining.min(step);
        (
            format!("sidebar-show-more-{bucket_key}"),
            "显示更多",
            format!("再显示 {next_batch} 个会话（还有 {remaining} 个）"),
            true,
        )
    } else {
        (
            format!("sidebar-show-less-{bucket_key}"),
            "显示更少",
            format!("收起至最近 {step} 个会话"),
            false,
        )
    };

    let btn = row()
        .key(btn_key)
        .role("button")
        .label(label)
        .help(tooltip)
        .h(22.0)
        .px(6.0)
        .radius(5.0)
        .center_y()
        .cursor(t.interactive_cursor())
        .fill(Color::TRANSPARENT)
        .hover(t.hover)
        .press(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            tx.instant();
            if on_expand {
                s.expand_sidebar_group_more(&key_owned, step, shown_count);
            } else {
                s.collapse_sidebar_group(&key_owned);
            }
        })
        .child(text(label).font(t.ty_caption).color(t.text_muted));

    Some(
        row()
            .w_full()
            .pl((align_left_px - 6.0).max(0.0))
            .pt(1.0)
            .child(btn),
    )
}

/// Orca-inspired Project / Repo header row (`stablyai/orca` `SectionHeader.tsx`):
/// - Leading crisp folder/repo mark + `13px semibold` primary repository name.
/// - Subtle remote-host context (`6px` colored host dot + muted host name) beside the repo name
///   when the project lives on a remote host (keeping nested thread rows uncluttered).
/// - Trailing hover actions (`+` new thread in project + collapse chevron; thread count when collapsed).
fn build_project_row(
    proj: &ProjectUiItem,
    open: bool,
    thread_count: usize,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let toggle_id = proj.id.clone();
    let add_id = proj.id.clone();
    let ctx_id = proj.id.clone();
    let folder_icon = if open {
        &icons::FOLDER_OPEN
    } else {
        &icons::FOLDER
    };
    let chev_icon = if open {
        &icons::CHEVRON_DOWN
    } else {
        &icons::CHEVRON_RIGHT
    };

    let remote_host = state.host_meta(&proj.host_id).filter(|h| !h.is_local);

    let add_thread_btn = el()
        .key(format!("proj-add-{}", proj.id))
        .role("button")
        .label(format!("在 {} 中新建会话", proj.name))
        .help(format!("在 {} 中新建会话", proj.name))
        .help_above()
        .size(20.0, 20.0)
        .radius(5.0)
        .center()
        .cursor(t.interactive_cursor())
        .hover(t.selected)
        .press(t.selected)
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            s.open_new_thread_for_project(&add_id, tx);
        })
        .child(icon(&icons::PLUS, 12.0).color(t.text_secondary));

    let hover_actions = row()
        .pin(None, Some(0.0), Some(0.0), Some(0.0))
        .gap(2.0)
        .center_y()
        .group_opacity(0.0, 1.0)
        .child(
            el().size(18.0, 20.0)
                .center()
                .child(icon(chev_icon, 10.5).color(t.text_muted)),
        )
        .child(add_thread_btn);

    let mut trailing = el().w(40.0).h(20.0);
    if !open && thread_count > 0 {
        trailing = trailing.child(
            row()
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .justify_end()
                .center_y()
                .pr(2.0)
                .group_opacity(1.0, 0.0)
                .child(
                    el().h(16.0)
                        .min_w(16.0)
                        .px(5.0)
                        .radius(8.0)
                        .center()
                        .fill(t.field_bg)
                        .child(
                            text(thread_count.to_string())
                                .font(t.ty_small)
                                .color(t.text_muted),
                        ),
                ),
        );
    }
    trailing = trailing.child(hover_actions);

    let mut title_cluster = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(
            text(proj.name.clone())
                .font(t.ty_ui_semibold)
                .color(t.text_primary)
                .truncate()
                .shrink()
                .min_w(0.0),
        );

    if let Some(h) = remote_host {
        let host_dot = if h.online {
            el().size(5.5, 5.5).radius(2.75).fill(h.dot.color(t.dark))
        } else {
            el().size(5.5, 5.5)
                .radius(2.75)
                .fill(Color::TRANSPARENT)
                .border(1.0, t.text_muted)
        };
        title_cluster = title_cluster.child(
            row()
                .gap(4.0)
                .center_y()
                .shrink()
                .min_w(0.0)
                .child(host_dot)
                .child(
                    text(h.name.clone())
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                ),
        );
    }

    row()
        .key(format!("proj-row-{}", proj.id))
        .role("button")
        .w_full()
        .h(28.0)
        .pl(6.0)
        .pr(4.0)
        .gap(6.0)
        .center_y()
        .radius(7.0)
        .cursor(t.interactive_cursor())
        .hover_group_pointer()
        .hover(t.hover)
        .press(t.selected)
        .on_press(move |s: &mut DesktopState| {
            s.toggle_project_expanded(&toggle_id);
        })
        .on_secondary_press(move |s: &mut DesktopState, point, _tx: &mut Tx| {
            s.sidebar_project_defaults_submenu_open = false;
            s.sidebar_context_menu = Some(SidebarContextMenu::Project {
                project_id: ctx_id.clone(),
                point,
            });
        })
        .child(icon(folder_icon, 14.0).color(t.text_secondary))
        .child(title_cluster)
        .child(trailing)
}

struct WorktreeBucket<'a> {
    worktree_id: Option<String>,
    label: String,
    badge: Option<&'static str>,
    threads: Vec<&'a ThreadDisplay>,
}

/// Rolled-up worktree activity indicator (matching Orca `WorktreeCardStatusSlot`):
/// surfaces the highest-priority status among threads inside this worktree, or a quiet branch icon.
fn build_worktree_status_slot(threads: &[&ThreadDisplay], t: &PigcodeTheme) -> El {
    let rolled_dot = if threads
        .iter()
        .any(|th| th.status == ThreadStatus::WaitingApproval)
    {
        Some(t.warning)
    } else if threads.iter().any(|th| th.status == ThreadStatus::Running) {
        Some(t.success)
    } else if threads.iter().any(|th| th.status == ThreadStatus::Failed) {
        Some(t.danger)
    } else if threads.iter().any(|th| th.unread) {
        Some(t.text_primary)
    } else {
        None
    };

    let inner = match rolled_dot {
        Some(col) => el().size(6.5, 6.5).radius(3.25).fill(col),
        None => icon(&icons::GIT_BRANCH, 12.0).color(t.text_muted),
    };
    el().size(14.0, 18.0).center().child(inner)
}

/// Orca-inspired Level 2 (Worktree Card) & Level 3 (Compact Single-Line Thread Rows) inside an
/// expanded Git project (`Project -> Worktree Card -> Compact Threads`), preserving RFC 04
/// monochrome surfaces (zero shadow, zero blue selection, zero left accent bars).
fn build_git_project_worktrees(
    proj: &ProjectUiItem,
    proj_threads: &[&ThreadDisplay],
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let mut buckets: Vec<WorktreeBucket<'_>> = Vec::new();

    // Main project working directory is always listed first.
    let (main_label, main_badge) = match proj.default_branch.as_deref().filter(|b| !b.is_empty()) {
        Some(branch) => (branch.to_owned(), Some("主目录")),
        None => ("主工作目录".into(), None),
    };
    let main_threads: Vec<&ThreadDisplay> = proj_threads
        .iter()
        .copied()
        .filter(|th| th.worktree_id.is_none())
        .collect();
    buckets.push(WorktreeBucket {
        worktree_id: None,
        label: main_label,
        badge: main_badge,
        threads: main_threads,
    });

    // Active managed & discovered Git worktrees.
    let mut seen_wt_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for wt in state
        .store
        .worktrees_for_project(&ProjectId(proj.id.clone()))
        .iter()
        .filter(|w| w.status == WorktreeStatus::Active)
    {
        seen_wt_ids.insert(wt.id.0.clone());
        let label = wt
            .branch
            .as_deref()
            .filter(|b| !b.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                wt.path
                    .rsplit('/')
                    .next()
                    .unwrap_or(wt.path.as_str())
                    .to_owned()
            });
        let wt_threads: Vec<&ThreadDisplay> = proj_threads
            .iter()
            .copied()
            .filter(|th| th.worktree_id.as_deref() == Some(wt.id.0.as_str()))
            .collect();
        if wt_threads.is_empty()
            && wt
                .branch
                .as_deref()
                .is_some_and(|b| b.starts_with("subagent/"))
        {
            continue;
        }
        buckets.push(WorktreeBucket {
            worktree_id: Some(wt.id.0.clone()),
            label,
            badge: None,
            threads: wt_threads,
        });
    }

    // Preserve any thread bound to a worktree ID not yet returned by `worktree.list`.
    for th in proj_threads {
        if let Some(wid) = &th.worktree_id
            && seen_wt_ids.insert(wid.clone())
        {
            let label = th.worktree_branch.clone().unwrap_or_else(|| wid.clone());
            let wt_threads: Vec<&ThreadDisplay> = proj_threads
                .iter()
                .copied()
                .filter(|item| item.worktree_id.as_deref() == Some(wid.as_str()))
                .collect();
            buckets.push(WorktreeBucket {
                worktree_id: Some(wid.clone()),
                label,
                badge: None,
                threads: wt_threads,
            });
        }
    }

    let mut container = col()
        .key(format!("proj-worktrees-{}", proj.id))
        .w_full()
        .pl(2.0)
        .gap(4.0);

    for bucket in buckets {
        let wt_open = state.is_worktree_expanded(&proj.id, bucket.worktree_id.as_deref());
        let wt_suffix = bucket.worktree_id.as_deref().unwrap_or("main");
        let contains_active = bucket
            .threads
            .iter()
            .any(|th| matches!(&state.home_view, HomeView::Thread(id) if id == &th.id));
        let has_attention = bucket.threads.iter().any(|th| {
            th.unread
                || matches!(
                    th.status,
                    ThreadStatus::WaitingApproval | ThreadStatus::Running | ThreadStatus::Failed
                )
        });

        let card_fill = if contains_active {
            if t.dark {
                hex_rgba(0xFF, 0xFF, 0xFF, 0.04)
            } else {
                hex_rgba(0x21, 0x21, 0x26, 0.028)
            }
        } else {
            Color::TRANSPARENT
        };
        let card_border = if contains_active {
            t.hairline
        } else {
            Color::TRANSPARENT
        };

        let mut wt_card = col()
            .key(format!("wt-group-{}-{wt_suffix}", proj.id))
            .w_full()
            .px(6.0)
            .py(5.0)
            .gap(3.0)
            .radius(10.0)
            .fill(card_fill)
            .border(0.5, card_border)
            .child(build_worktree_row(
                proj,
                bucket.worktree_id.as_deref(),
                &bucket.label,
                bucket.badge,
                wt_open,
                contains_active || has_attention,
                &bucket.threads,
                t,
            ));

        if wt_open {
            if bucket.threads.is_empty() {
                wt_card = wt_card.child(
                    el().pl(20.0)
                        .py(2.0)
                        .child(text("暂无会话").font(t.ty_small).color(t.text_muted)),
                );
            } else {
                let bucket_key = format!("wt::{}::{wt_suffix}", proj.id);
                let step = DesktopState::SIDEBAR_GROUP_PAGE_SIZE;
                let limit = compute_visible_limit(state, &bucket_key, step, &bucket.threads);
                let shown = bucket.threads.len().min(limit);
                let mut threads_col = col().w_full().min_w(0.0).pl(12.0).gap(1.0);
                for th in &bucket.threads[..shown] {
                    threads_col = threads_col.child(build_compact_thread_row(th, state, t));
                }
                if let Some(pager) = build_sidebar_pagination_row(
                    &bucket_key,
                    step,
                    shown,
                    bucket.threads.len(),
                    37.0,
                    t,
                ) {
                    threads_col = threads_col.child(pager);
                }
                wt_card = wt_card.child(threads_col);
            }
        }
        container = container.child(wt_card);
    }

    container
}

#[allow(clippy::too_many_arguments)]
fn build_worktree_row(
    proj: &ProjectUiItem,
    worktree_id: Option<&str>,
    label: &str,
    badge: Option<&'static str>,
    open: bool,
    emphasized: bool,
    threads: &[&ThreadDisplay],
    t: &PigcodeTheme,
) -> El {
    let wt_suffix = worktree_id.unwrap_or("main");
    let pid_toggle = proj.id.clone();
    let wid_toggle = worktree_id.map(ToOwned::to_owned);
    let pid_add = proj.id.clone();
    let wid_add = worktree_id.map(ToOwned::to_owned);
    let pid_ctx = proj.id.clone();
    let wid_ctx = worktree_id.map(ToOwned::to_owned);
    let label_ctx = label.to_owned();
    let thread_count = threads.len();

    let add_btn = el()
        .key(format!("wt-add-{}-{wt_suffix}", proj.id))
        .role("button")
        .label(format!("在工作目录 {label} 中新建会话"))
        .help(format!("在工作目录 {label} 中新建会话"))
        .help_above()
        .size(20.0, 20.0)
        .radius(5.0)
        .center()
        .cursor(t.interactive_cursor())
        .hover(t.selected)
        .press(t.selected)
        .pin(None, Some(0.0), Some(0.0), Some(0.0))
        .group_opacity(0.0, 1.0)
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            s.open_new_thread_for_worktree(&pid_add, wid_add.as_deref(), tx);
        })
        .child(icon(&icons::PLUS, 11.5).color(t.text_secondary));

    let mut trailing = el().size(22.0, 20.0);
    if !open && thread_count > 0 {
        trailing = trailing.child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .center()
                .group_opacity(1.0, 0.0)
                .child(
                    text(thread_count.to_string())
                        .font(t.ty_small)
                        .color(t.text_muted),
                ),
        );
    }
    trailing = trailing.child(add_btn);

    let mut label_cluster = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(
            text(label.to_owned())
                .font(t.ty_ui)
                .color(if emphasized {
                    t.text_primary
                } else {
                    t.text_body
                })
                .truncate()
                .shrink()
                .min_w(0.0),
        );

    if let Some(tag) = badge {
        // Understated Orca `primary` pill badge (`主目录`).
        label_cluster = label_cluster.child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .child(text(tag).font(t.ty_small).color(t.text_muted)),
        );
    }

    row()
        .key(format!("wt-row-{}-{wt_suffix}", proj.id))
        .role("button")
        .w_full()
        .h(24.0)
        .pl(2.0)
        .pr(2.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .cursor(t.interactive_cursor())
        .hover_group_pointer()
        .hover(t.hover)
        .press(t.selected)
        .on_press(move |s: &mut DesktopState| {
            s.toggle_worktree_expanded(&pid_toggle, wid_toggle.as_deref());
        })
        .on_secondary_press(move |s: &mut DesktopState, point, _tx: &mut Tx| {
            s.sidebar_context_menu = Some(SidebarContextMenu::Worktree {
                project_id: pid_ctx.clone(),
                worktree_id: wid_ctx.clone(),
                label: label_ctx.clone(),
                point,
            });
        })
        .child(build_worktree_status_slot(threads, t))
        .child(label_cluster)
        .child(trailing)
}

/// Orca-inspired single-line compact thread row (`worktree-card-compact-agent-row.tsx`) used
/// inside Project / Worktree groups: `[status dot] [Agent SVG] [title] [time / hover Pin+Archive]`.
/// Strictly zero secondary hover darkening on active rows (`if !active`).
fn build_compact_thread_row(th: &ThreadDisplay, state: &DesktopState, t: &PigcodeTheme) -> El {
    let active = matches!(&state.home_view, HomeView::Thread(id) if id == &th.id);
    let is_offline = state.host_meta(&th.host_id).is_some_and(|h| !h.online);

    let dot_color = match th.status {
        ThreadStatus::WaitingApproval => t.warning,
        ThreadStatus::Running => t.success,
        ThreadStatus::Failed => t.danger,
        _ if th.unread => t.text_primary,
        _ => t.text_muted.alpha(0.36),
    };

    let title_color = if active || th.unread {
        t.text_primary
    } else if th.archived || is_offline {
        t.text_muted
    } else {
        t.text_secondary
    };
    // Uniform font size & weight across active, inactive, and unread states (zero click jump).
    let title_font = t.ty_ui;

    let pin_tid = th.id.clone();
    let arch_tid = th.id.clone();
    let pin_btn = el()
        .key(format!("thread-pin-{}", th.id))
        .role("button")
        .label(if th.pinned {
            "取消置顶"
        } else {
            "置顶会话"
        })
        .help(if th.pinned {
            "取消置顶"
        } else {
            "置顶会话"
        })
        .help_above()
        .size(18.0, 18.0)
        .radius(4.0)
        .center()
        .cursor(t.interactive_cursor())
        .hover(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(move |s: &mut DesktopState| {
            s.toggle_thread_pinned(&pin_tid);
        })
        .child(icon(&icons::PIN, 10.5).color(if th.pinned {
            t.text_primary
        } else {
            t.text_muted
        }));

    let archive_btn = el()
        .key(format!("thread-archive-{}", th.id))
        .role("button")
        .label(if th.archived {
            "取消归档"
        } else {
            "归档会话"
        })
        .help(if th.archived {
            "取消归档"
        } else {
            "归档会话"
        })
        .help_above()
        .size(18.0, 18.0)
        .radius(4.0)
        .center()
        .cursor(t.interactive_cursor())
        .hover(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(move |s: &mut DesktopState| {
            s.toggle_thread_archived(&arch_tid);
        })
        .child(icon(&icons::ARCHIVE, 10.5).color(t.text_muted));

    let hover_actions = row()
        .key(format!("thread-hover-actions-{}", th.id))
        .pin(None, Some(0.0), Some(0.0), Some(0.0))
        .gap(2.0)
        .center_y()
        .group_opacity(0.0, 1.0)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .child(pin_btn)
        .child(archive_btn);

    let mut trailing_slot = el()
        .min_w(if state.sidebar_show_time { 50.0 } else { 38.0 })
        .h(18.0);
    if state.sidebar_show_time {
        trailing_slot = trailing_slot.child(
            row()
                .key(format!("thread-time-{}", th.id))
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .justify_end()
                .center_y()
                .group_opacity(1.0, 0.0)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .child(
                    text(th.time_label.clone())
                        .font(t.ty_small)
                        .color(t.text_muted),
                ),
        );
    }
    trailing_slot = trailing_slot.child(hover_actions);

    let tid = th.id.clone();
    let ctx_tid = th.id.clone();
    let mut thread_row = row()
        .key(format!("thread-row-{}", th.id))
        .role("button")
        .w_full()
        .min_w(0.0)
        .h(26.0)
        .px(6.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .cursor(t.interactive_cursor())
        .hover_group_pointer()
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .fill(if active {
            t.surface_active
        } else {
            Color::TRANSPARENT
        })
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            tx.instant();
            s.open_thread_tx(&tid, tx);
        })
        .on_secondary_press(move |s: &mut DesktopState, point, _tx: &mut Tx| {
            s.sidebar_context_menu = Some(SidebarContextMenu::Thread {
                thread_id: ctx_tid.clone(),
                point,
            });
        })
        .child(el().size(5.5, 5.5).radius(2.75).fill(dot_color))
        .child(sidebar_thread_instance_icon(
            state,
            th,
            13.5,
            if active {
                t.surface_active
            } else {
                t.content_bg
            },
            t,
        ))
        .child(
            text(th.title.clone())
                .key(format!("thread-title-{}", th.id))
                .font(title_font)
                .color(title_color)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        );

    let active_subagents = state.active_delegated_subagent_count(&th.id);
    if active_subagents > 0 {
        thread_row = thread_row.child(
            row()
                .key(format!("thread-subagent-badge-{}", th.id))
                .px(4.5)
                .py(1.0)
                .gap(2.5)
                .center_y()
                .radius(999.0)
                .fill(t.hover)
                .child(icon(&icons::BOT, 9.5).color(t.text_secondary))
                .child(
                    text(active_subagents.to_string())
                        .font(t.ty_small)
                        .color(t.text_secondary),
                ),
        );
    }
    thread_row = thread_row.child(trailing_slot);

    if !active {
        thread_row = thread_row.hover(t.hover).press(t.selected);
    }
    thread_row
}

fn build_thread_row(
    th: &ThreadDisplay,
    show_project: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let active = matches!(&state.home_view, HomeView::Thread(id) if id == &th.id);
    let host = state.host_meta(&th.host_id);
    let is_remote = host.is_some_and(|h| !h.is_local);
    let is_offline = host.is_some_and(|h| !h.online);

    // RFC 04 §6.1: blue dot is reserved strictly for host identity; thread status dots use
    // semantic warning/success/danger, crisp graphite ink for unread, and quiet muted for idle.
    let dot_color = match th.status {
        ThreadStatus::WaitingApproval => t.warning,
        ThreadStatus::Running => t.success,
        ThreadStatus::Failed => t.danger,
        _ if th.unread => t.text_primary,
        _ => t.text_muted.alpha(0.42),
    };

    let status_lane = el()
        .size(14.0, 18.0)
        .center()
        .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color));

    let title_color = if active || th.unread {
        t.text_primary
    } else if th.archived || is_offline {
        t.text_muted
    } else {
        t.text_body
    };
    // Uniform font size & weight across active, inactive, and unread states (zero click jump).
    let title_font = t.ty_ui;

    let pin_tid = th.id.clone();
    let arch_tid = th.id.clone();
    let pin_btn = el()
        .key(format!("thread-pin-{}", th.id))
        .role("button")
        .label(if th.pinned {
            "取消置顶"
        } else {
            "置顶会话"
        })
        .help(if th.pinned {
            "取消置顶"
        } else {
            "置顶会话"
        })
        .help_above()
        .size(20.0, 20.0)
        .radius(5.0)
        .center()
        .cursor(t.interactive_cursor())
        .hover(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(move |s: &mut DesktopState| {
            s.toggle_thread_pinned(&pin_tid);
        })
        .child(icon(&icons::PIN, 11.0).color(if th.pinned {
            t.text_primary
        } else {
            t.text_muted
        }));

    let archive_btn = el()
        .key(format!("thread-archive-{}", th.id))
        .role("button")
        .label(if th.archived {
            "取消归档"
        } else {
            "归档会话"
        })
        .help(if th.archived {
            "取消归档"
        } else {
            "归档会话"
        })
        .help_above()
        .size(20.0, 20.0)
        .radius(5.0)
        .center()
        .cursor(t.interactive_cursor())
        .hover(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(move |s: &mut DesktopState| {
            s.toggle_thread_archived(&arch_tid);
        })
        .child(icon(&icons::ARCHIVE, 11.0).color(t.text_muted));

    let hover_actions = row()
        .key(format!("thread-hover-actions-{}", th.id))
        .pin(None, Some(0.0), Some(0.0), Some(0.0))
        .gap(2.0)
        .center_y()
        .group_opacity(0.0, 1.0)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .child(pin_btn)
        .child(archive_btn);

    let mut trailing_slot = el()
        .min_w(if state.sidebar_show_time { 50.0 } else { 42.0 })
        .h(20.0);
    if state.sidebar_show_time {
        trailing_slot = trailing_slot.child(
            row()
                .key(format!("thread-time-{}", th.id))
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .justify_end()
                .center_y()
                .group_opacity(1.0, 0.0)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .child(
                    text(th.time_label.clone())
                        .font(t.ty_small)
                        .color(t.text_muted),
                ),
        );
    }
    trailing_slot = trailing_slot.child(hover_actions);

    let mut line1 = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(status_lane)
        .child(
            text(th.title.clone())
                .key(format!("thread-title-{}", th.id))
                .font(title_font)
                .color(title_color)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        );
    let active_subagents = state.active_delegated_subagent_count(&th.id);
    if active_subagents > 0 {
        line1 = line1.child(
            row()
                .key(format!("thread-subagent-badge-{}", th.id))
                .px(4.5)
                .py(1.0)
                .gap(2.5)
                .center_y()
                .radius(999.0)
                .fill(t.hover)
                .child(icon(&icons::BOT, 9.5).color(t.text_secondary))
                .child(
                    text(active_subagents.to_string())
                        .font(t.ty_small)
                        .color(t.text_secondary),
                ),
        );
    }
    let line1 = line1.child(trailing_slot);

    let mut line2 = row().w_full().min_w(0.0).pl(20.0).gap(5.0).center_y();
    if is_remote && let Some(h) = host {
        let host_dot = if h.online {
            el().size(6.0, 6.0).radius(3.0).fill(h.dot.color(t.dark))
        } else {
            el().size(6.0, 6.0)
                .radius(3.0)
                .fill(Color::TRANSPARENT)
                .border(1.0, t.text_muted)
        };
        line2 = line2
            .child(host_dot)
            .child(text(h.name.clone()).font(t.ty_small).color(t.text_muted));
        if !h.online {
            line2 = line2.child(text("离线").font(t.ty_small).color(t.text_muted));
        }
        line2 = line2.child(text("·").font(t.ty_small).color(t.text_muted));
    }
    line2 = line2
        .child(sidebar_thread_instance_icon(
            state,
            th,
            12.5,
            if active {
                t.surface_active
            } else {
                t.content_bg
            },
            t,
        ))
        .child(
            text(th.agent_name.clone())
                .font(t.ty_small)
                .color(t.text_muted),
        );
    if show_project && let Some(branch) = &th.worktree_branch {
        line2 = line2
            .child(text("·").font(t.ty_small).color(t.text_muted))
            .child(icon(&icons::GIT_BRANCH, 10.0).color(t.text_muted))
            .child(
                text(branch.clone())
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            );
    }
    if show_project && let Some(proj) = state.project_by_id(&th.project_id) {
        line2 = line2
            .child(text("·").font(t.ty_small).color(t.text_muted))
            .child(
                text(proj.name.clone())
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            );
    }

    let tid = th.id.clone();
    let ctx_tid = th.id.clone();
    let mut thread_row = col()
        .key(format!("thread-row-{}", th.id))
        .role("button")
        .w_full()
        .min_w(0.0)
        .pl(6.0)
        .pr(6.0)
        .py(6.0)
        .gap(2.0)
        .radius(8.0)
        .cursor(t.interactive_cursor())
        .hover_group_pointer()
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .fill(if active {
            t.surface_active
        } else {
            Color::TRANSPARENT
        })
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            tx.instant();
            s.open_thread_tx(&tid, tx);
        })
        .on_secondary_press(move |s: &mut DesktopState, point, _tx: &mut Tx| {
            s.sidebar_context_menu = Some(SidebarContextMenu::Thread {
                thread_id: ctx_tid.clone(),
                point,
            });
        })
        .child(line1)
        .child(line2);
    // Strict RFC 04 & settings style rule: zero secondary hover darkening on selected rows.
    if !active {
        thread_row = thread_row.hover(t.hover).press(t.selected);
    }
    thread_row
}

fn mount_sidebar_context_menu(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let Some(ctx) = &state.sidebar_context_menu else {
        return;
    };
    match ctx {
        SidebarContextMenu::Project { project_id, point } => {
            let pid = project_id.clone();
            let idx = state.projects.iter().position(|p| p.id == pid);
            let can_up = idx.is_some_and(|i| i > 0);
            let can_down = idx.is_some_and(|i| i + 1 < state.projects.len());

            let p_new = pid.clone();
            let p_browse = pid.clone();
            let p_manage_wt = pid.clone();
            let p_up = pid.clone();
            let p_down = pid.clone();
            let p_remove = pid.clone();
            let proj_meta = state.project_by_id(&pid);
            let is_git = proj_meta.is_some_and(|p| p.is_git);
            let proj_host_id = proj_meta
                .map(|p| p.host_id.clone())
                .unwrap_or_else(|| state.selected_host_id.clone());
            let defaults_cfg = state.active_agent_defaults(&proj_host_id);
            let current_override = defaults_cfg.project_overrides.get(&pid).cloned();
            let host_agents: Vec<_> = state
                .store
                .host_slot(&HostId(proj_host_id.clone()))
                .map(|slot| {
                    slot.agents
                        .iter()
                        .filter(|a| a.enabled && a.available)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();

            let mut default_sub: Vec<MenuEntry> = Vec::new();
            let p_clear = pid.clone();
            let h_clear = proj_host_id.clone();
            let follow_label = if current_override.is_none() {
                "✓ 跟随全局默认"
            } else {
                "跟随全局默认"
            };
            default_sub.push(MenuEntry::item(MenuItem::new(follow_label).on_select(
                move |s: &mut DesktopState| {
                    s.set_project_default_override(&h_clear, &p_clear, None);
                },
            )));
            if !host_agents.is_empty() {
                default_sub.push(MenuEntry::Separator);
            }
            for inst in host_agents {
                let is_cur = current_override
                    .as_ref()
                    .is_some_and(|sel| sel.instance_id == inst.id);
                let label = if is_cur {
                    format!("✓ {}", inst.display_name)
                } else {
                    inst.display_name.clone()
                };
                let h_set = proj_host_id.clone();
                let p_set = pid.clone();
                let iid = inst.id.clone();
                let def_model = inst.default_model_id.clone();
                default_sub.push(MenuEntry::item(MenuItem::new(label).on_select(
                    move |s: &mut DesktopState| {
                        s.set_project_default_override(
                            &h_set,
                            &p_set,
                            Some(AgentModelSelection {
                                instance_id: iid.clone(),
                                model_id: def_model.clone(),
                            }),
                        );
                    },
                )));
            }

            let mut menu = Menu::new("sidebar-project-context-menu")
                .at(point.x, point.y)
                .open(true)
                .min_width(172.0)
                .item(MenuItem::new("新建会话").icon(&icons::PENCIL).on_select_tx(
                    move |s: &mut DesktopState, tx: &mut Tx| {
                        s.sidebar_context_menu = None;
                        s.open_new_thread_for_project(&p_new, tx);
                    },
                ))
                .item(
                    MenuItem::new("查看项目文件")
                        .icon(&icons::FOLDER)
                        .on_select(move |s: &mut DesktopState| {
                            s.sidebar_context_menu = None;
                            s.select_project(&p_browse);
                            s.workbench.open = true;
                            s.workbench.open_or_focus(WorkbenchTab {
                                id: "tab:files".into(),
                                kind: WorkbenchTabKind::Files,
                                title: "文件".into(),
                                badge: None,
                                closable: true,
                                preview: false,
                            });
                        }),
                );

            if is_git {
                menu = menu.item(
                    MenuItem::new("管理 Worktree…")
                        .icon(&icons::GIT_BRANCH)
                        .on_select_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                            s.sidebar_context_menu = None;
                            s.open_new_thread_for_project(&p_manage_wt, tx);
                            s.workdir_picker_open = true;
                        }),
                );
            }

            menu = menu.item(
                MenuItem::new("设置默认 Agent")
                    .icon(&icons::BOT)
                    .submenu(default_sub, state.sidebar_project_defaults_submenu_open)
                    .submenu_min_width(190.0)
                    .on_submenu(|s: &mut DesktopState, open| {
                        s.sidebar_project_defaults_submenu_open = open;
                    }),
            );

            if can_up || can_down {
                menu = menu.separator();
            }
            if can_up {
                menu = menu.item(
                    MenuItem::new("上移").on_select(move |s: &mut DesktopState| {
                        s.sidebar_context_menu = None;
                        s.move_project_by(&p_up, -1);
                    }),
                );
            }
            if can_down {
                menu = menu.item(
                    MenuItem::new("下移").on_select(move |s: &mut DesktopState| {
                        s.sidebar_context_menu = None;
                        s.move_project_by(&p_down, 1);
                    }),
                );
            }

            let _ = menu
                .separator()
                .item(
                    MenuItem::new("从侧栏移除").on_select(move |s: &mut DesktopState| {
                        s.sidebar_context_menu = None;
                        s.remove_project(&p_remove);
                    }),
                )
                .on_close(|s: &mut DesktopState| {
                    s.sidebar_context_menu = None;
                    s.sidebar_project_defaults_submenu_open = false;
                })
                .build(&t.kit, layer);
        }
        SidebarContextMenu::Worktree {
            project_id,
            worktree_id,
            label,
            point,
        } => {
            let p_new = project_id.clone();
            let w_new = worktree_id.clone();
            let p_browse = project_id.clone();
            let w_browse = worktree_id.clone();
            let p_manage = project_id.clone();

            let _ = Menu::new("sidebar-worktree-context-menu")
                .at(point.x, point.y)
                .open(true)
                .min_width(184.0)
                .group_label(label.clone())
                .item(
                    MenuItem::new("在此目录新建会话")
                        .icon(&icons::PENCIL)
                        .on_select_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                            s.sidebar_context_menu = None;
                            s.open_new_thread_for_worktree(&p_new, w_new.as_deref(), tx);
                        }),
                )
                .item(
                    MenuItem::new("查看目录文件")
                        .icon(&icons::FOLDER)
                        .on_select(move |s: &mut DesktopState| {
                            s.sidebar_context_menu = None;
                            s.select_project(&p_browse);
                            s.select_draft_worktree(w_browse.clone());
                            s.workbench.open = true;
                            s.workbench.open_or_focus(WorkbenchTab {
                                id: "tab:files".into(),
                                kind: WorkbenchTabKind::Files,
                                title: "文件".into(),
                                badge: None,
                                closable: true,
                                preview: false,
                            });
                        }),
                )
                .separator()
                .item(
                    MenuItem::new("管理 / 新建 Worktree…")
                        .icon(&icons::GIT_BRANCH)
                        .on_select_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                            s.sidebar_context_menu = None;
                            s.open_new_thread_for_project(&p_manage, tx);
                            s.workdir_picker_open = true;
                        }),
                )
                .on_close(|s: &mut DesktopState| {
                    s.sidebar_context_menu = None;
                    s.sidebar_project_defaults_submenu_open = false;
                })
                .build(&t.kit, layer);
        }
        SidebarContextMenu::Thread { thread_id, point } => {
            let Some(th) = state.threads.iter().find(|x| &x.id == thread_id) else {
                return;
            };
            let t_pin = thread_id.clone();
            let t_read = thread_id.clone();
            let t_arch = thread_id.clone();
            let pin_label = if th.pinned {
                "取消置顶"
            } else {
                "置顶会话"
            };
            let read_label = if th.unread {
                "标为已读"
            } else {
                "标为未读"
            };
            let arch_label = if th.archived {
                "取消归档"
            } else {
                "归档会话"
            };

            let _ = Menu::new("sidebar-thread-context-menu")
                .at(point.x, point.y)
                .open(true)
                .min_width(164.0)
                .item(MenuItem::new(pin_label).icon(&icons::PIN).on_select(
                    move |s: &mut DesktopState| {
                        s.sidebar_context_menu = None;
                        s.toggle_thread_pinned(&t_pin);
                    },
                ))
                .item(
                    MenuItem::new(read_label).on_select(move |s: &mut DesktopState| {
                        s.sidebar_context_menu = None;
                        s.toggle_thread_unread(&t_read);
                    }),
                )
                .separator()
                .item(MenuItem::new(arch_label).icon(&icons::ARCHIVE).on_select(
                    move |s: &mut DesktopState| {
                        s.sidebar_context_menu = None;
                        s.toggle_thread_archived(&t_arch);
                    },
                ))
                .on_close(|s: &mut DesktopState| {
                    s.sidebar_context_menu = None;
                    s.sidebar_project_defaults_submenu_open = false;
                })
                .build(&t.kit, layer);
        }
    }
}

fn build_settings_sidebar(state: &DesktopState, t: &PigcodeTheme) -> El {
    let search = el()
        .w_full()
        .radius(8.0)
        .fill(t.settings_input_bg)
        .border(0.5, t.control_border)
        .child(
            TextInput::new(&state.settings.search_edit)
                .plain()
                .label("搜索设置")
                .placeholder("搜索设置")
                .leading_icon(&icons::SEARCH)
                .width(None)
                .on_edit(|s: &mut DesktopState| &mut s.settings.search_edit)
                .build(&t.kit),
        );

    let active_host = state
        .host_meta(&state.settings.active_host_id)
        .or_else(|| state.hosts.first());

    let host_dot = active_host.map_or(HostDotColor::Blue, |h| h.dot);
    let host_name = active_host.map_or("MacBook Pro", |h| h.name.as_str());

    let host_picker = row()
        .key("settings-host-picker")
        .role("button")
        .w_full()
        .h(32.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .cursor(t.interactive_cursor())
        .fill(t.settings_control_bg)
        .border(0.5, t.control_border)
        .hover(t.hover)
        .on_press(|s: &mut DesktopState| {
            if !s.hosts.is_empty() {
                let idx = s
                    .hosts
                    .iter()
                    .position(|h| h.id == s.settings.active_host_id)
                    .unwrap_or(0);
                let next = (idx + 1) % s.hosts.len();
                let next_id = s.hosts[next].id.clone();
                let next_name = s.hosts[next].name.clone();
                s.select_settings_host(next_id, next_name);
            }
        })
        .child(el().size(6.0, 6.0).radius(3.0).fill(host_dot.color(t.dark)))
        .child(
            text(host_name)
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.0),
        )
        .child(icon(&icons::CHEVRON_DOWN, 13.0).color(t.text_muted));

    let has_app_update = state.settings.app_update.has_available_update();
    let sec_row = |sec: SettingsSection, glyph: &'static Icon| {
        let active = state.settings.section == sec;
        let show_dot = sec == SettingsSection::General && has_app_update;
        let mut r = flat_nav_row(
            format!("settings-nav-{sec:?}"),
            glyph,
            sec.label(),
            None,
            active,
            t,
        )
        .on_press(move |s: &mut DesktopState| {
            s.open_settings(sec);
        });
        if show_dot {
            r = r.child(
                el().key("settings-nav-general-update-dot")
                    .size(6.0, 6.0)
                    .radius(3.0)
                    .fill(t.primary_bg)
                    .a11y_hidden(),
            );
        }
        r
    };

    col()
        .key("settings-sidebar")
        .w(state.sidebar_width)
        .min_w(0.0)
        .h_full()
        .clip_rounded(0.0)
        .px(12.0)
        .py(12.0)
        .gap(4.0)
        .fill(t.pane_bg)
        .child(search)
        .child(
            el().px(8.0)
                .pt(12.0)
                .pb(4.0)
                .child(text("应用与连接").font(t.ty_caption).color(t.text_muted)),
        )
        .child(sec_row(SettingsSection::General, &icons::SLIDERS))
        .child(sec_row(SettingsSection::Appearance, &icons::PALETTE))
        .child(sec_row(SettingsSection::Mobile, &icons::SMARTPHONE))
        .child(sec_row(SettingsSection::RemoteHosts, &icons::HOST_NODE))
        .child(
            el().px(8.0)
                .pt(14.0)
                .pb(4.0)
                .child(text("当前配置主机").font(t.ty_caption).color(t.text_muted)),
        )
        .child(host_picker)
        .child(el().h(4.0))
        .child(sec_row(SettingsSection::Agents, &icons::BOT))
        .child(sec_row(SettingsSection::Subagents, &icons::FORK))
        .child(sec_row(SettingsSection::Mcp, &icons::PLUG))
        .child(sec_row(SettingsSection::Skills, &icons::SPARK))
        .child(sec_row(SettingsSection::BrowserUse, &icons::GLOBE))
        .child(sec_row(SettingsSection::ComputerUse, &icons::LAPTOP))
        .child(sec_row(SettingsSection::Daemon, &icons::SHIELD))
}

fn flat_nav_row(
    key: impl Into<String>,
    glyph: &'static Icon,
    label: &'static str,
    shortcut: Option<&'static str>,
    active: bool,
    t: &PigcodeTheme,
) -> El {
    let mut row_el = row()
        .key(key)
        .role("button")
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .cursor(t.interactive_cursor())
        .hover_group_pointer()
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .fill(if active {
            t.surface_active
        } else {
            Color::TRANSPARENT
        })
        .child(icon(glyph, 15.0).color(if active {
            t.text_primary
        } else {
            t.text_secondary
        }))
        .child(
            text(label)
                .font(t.ty_ui)
                .color(if active { t.text_primary } else { t.text_body })
                .grow(1.0),
        );
    if let Some(sc) = shortcut {
        row_el = row_el.child(
            text(sc)
                .font(t.ty_small)
                .color(t.text_muted)
                .group_opacity(0.0, 1.0)
                .hover_motion(Anim::INSTANT, Anim::INSTANT),
        );
    }
    if !active {
        row_el = row_el.hover(t.hover).press(t.selected);
    }
    row_el
}

fn small_icon_btn(
    key: &'static str,
    a11y: &'static str,
    glyph: &'static Icon,
    t: &PigcodeTheme,
) -> El {
    el().key(key)
        .role("button")
        .label(a11y)
        .help(a11y)
        .size(26.0, 26.0)
        .radius(6.0)
        .center()
        .cursor(t.interactive_cursor())
        .fill(Color::TRANSPARENT)
        .hover(t.hover)
        .press(t.selected)
        .child(icon(glyph, 16.0).color(t.text_muted))
}

/// Custom floating「自定义侧栏」popover matching `pigcode/pigcode-electron`'s `sidebar-menu.tsx`:
/// clean inline trailing checkmarks (zero gray `<kbd>` keycap squares), section labels, reset
/// shortcut when filters deviate from defaults, and mark-all-read action.
fn mount_sidebar_customize_popover(
    state: &DesktopState,
    filter_active: bool,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let cursor = t.interactive_cursor();
    let has_unread = state.threads.iter().any(|th| th.unread);

    let section_label = |label: &'static str| {
        el().w_full()
            .px(8.0)
            .pt(4.0)
            .pb(2.0)
            .child(text(label).font(t.ty_small).color(t.text_muted))
    };

    let choice_row = |key: &'static str,
                      glyph: Option<&'static Icon>,
                      label: &'static str,
                      checked: bool,
                      on_click: fn(&mut DesktopState)| {
        let mut r = row()
            .key(key)
            .role("menuitemcheckbox")
            .w_full()
            .h(28.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .cursor(cursor)
            .hover(t.hover)
            .press(t.selected)
            .on_press(on_click);
        if let Some(ic) = glyph {
            r = r.child(icon(ic, 13.0).color(if checked {
                t.text_primary
            } else {
                t.text_muted
            }));
        }
        r.child(text(label).font(t.ty_ui).color(t.text_primary).grow(1.0))
            .children(checked.then(|| icon(&icons::CHECK, 12.5).color(t.text_primary)))
    };

    let mut filter_head = row().w_full().px(8.0).pt(4.0).pb(2.0).center_y().child(
        text("筛选状态")
            .font(t.ty_small)
            .color(t.text_muted)
            .grow(1.0),
    );
    if filter_active {
        filter_head = filter_head.child(
            el().key("sidebar-customize-reset")
                .role("button")
                .px(5.0)
                .py(1.0)
                .radius(4.0)
                .cursor(cursor)
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.sidebar_grouping = SidebarGrouping::Project;
                    s.sidebar_status_scope = SidebarStatusScope::All;
                    s.sidebar_show_archived = false;
                })
                .child(text("重置").font(t.ty_small).color(t.text_secondary)),
        );
    }

    let mut mark_read_row = row()
        .key("sidebar-customize-mark-read")
        .role("menuitem")
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .child(
            text("全部标为已读")
                .font(t.ty_ui)
                .color(if has_unread {
                    t.text_primary
                } else {
                    t.text_muted
                })
                .grow(1.0),
        );
    if has_unread {
        mark_read_row = mark_read_row
            .cursor(cursor)
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| {
                s.mark_all_threads_read();
                s.sidebar_menu_open = false;
            });
    } else {
        mark_read_row = mark_read_row.opacity(0.55);
    }

    let body = col()
        .key("sidebar-customize-popover")
        .w(212.0)
        .padding(6.0)
        .gap(1.0)
        .child(section_label("分组方式"))
        .child(choice_row(
            "sidebar-group-project",
            Some(&icons::FOLDER),
            SidebarGrouping::Project.label(),
            state.sidebar_grouping == SidebarGrouping::Project,
            |s| s.sidebar_grouping = SidebarGrouping::Project,
        ))
        .child(choice_row(
            "sidebar-group-updated",
            Some(&icons::CLOCK),
            SidebarGrouping::Updated.label(),
            state.sidebar_grouping == SidebarGrouping::Updated,
            |s| s.sidebar_grouping = SidebarGrouping::Updated,
        ))
        .child(choice_row(
            "sidebar-group-status",
            Some(&icons::SLIDERS),
            SidebarGrouping::Status.label(),
            state.sidebar_grouping == SidebarGrouping::Status,
            |s| s.sidebar_grouping = SidebarGrouping::Status,
        ))
        .child(hairline(t.hairline).w_full().my(4.0))
        .child(section_label("排序与显示"))
        .child(choice_row(
            "sidebar-order-updated",
            Some(&icons::CLOCK),
            "按更新时间排序",
            state.sidebar_thread_order == SidebarThreadOrder::Updated,
            |s| s.sidebar_thread_order = SidebarThreadOrder::Updated,
        ))
        .child(choice_row(
            "sidebar-order-status",
            Some(&icons::SLIDERS),
            "按状态排序",
            state.sidebar_thread_order == SidebarThreadOrder::Status,
            |s| s.sidebar_thread_order = SidebarThreadOrder::Status,
        ))
        .child(choice_row(
            "sidebar-show-time",
            Some(&icons::EYE),
            "显示更新时间",
            state.sidebar_show_time,
            |s| s.sidebar_show_time = !s.sidebar_show_time,
        ))
        .child(choice_row(
            "sidebar-show-archived",
            Some(&icons::ARCHIVE),
            "显示已归档会话",
            state.sidebar_show_archived,
            |s| s.sidebar_show_archived = !s.sidebar_show_archived,
        ))
        .child(hairline(t.hairline).w_full().my(4.0))
        .child(filter_head)
        .child(choice_row(
            "sidebar-filter-all",
            None,
            "全部会话",
            state.sidebar_status_scope == SidebarStatusScope::All,
            |s| s.sidebar_status_scope = SidebarStatusScope::All,
        ))
        .child(choice_row(
            "sidebar-filter-attention",
            None,
            "仅进行中 / 待审批",
            state.sidebar_status_scope == SidebarStatusScope::Attention,
            |s| s.sidebar_status_scope = SidebarStatusScope::Attention,
        ))
        .child(choice_row(
            "sidebar-filter-unread",
            None,
            "仅未读",
            state.sidebar_status_scope == SidebarStatusScope::Unread,
            |s| s.sidebar_status_scope = SidebarStatusScope::Unread,
        ))
        .child(hairline(t.hairline).w_full().my(4.0))
        .child(mark_read_row);

    layer.push(
        scrim::<DesktopState>("sidebar-customize-scrim", |s| {
            s.sidebar_menu_open = false;
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "sidebar-filter-btn",
        Placement::BottomEnd,
        6.0,
    ));
}

fn sidebar_thread_instance_icon(
    state: &DesktopState,
    th: &ThreadDisplay,
    size: f32,
    cutout_bg: Color,
    t: &PigcodeTheme,
) -> El {
    let host_agents = state
        .store
        .host_slot(&pigcode_protocol::HostId(th.host_id.clone()))
        .map_or(&[][..], |slot| slot.agents.as_slice());
    let matched = th
        .instance_id
        .as_deref()
        .and_then(|iid| host_agents.iter().find(|a| a.id == iid))
        .or_else(|| host_agents.iter().find(|a| a.id == th.agent_id));
    let display_name = matched.map_or(th.agent_name.as_str(), |a| a.display_name.as_str());
    let accent = matched.and_then(|a| a.accent_color.as_deref());
    let same_brand_count = icons::count_same_brand(
        &th.agent_id,
        th.instance_id.as_deref(),
        display_name,
        host_agents.iter().filter(|a| a.enabled).map(|a| {
            (
                a.agent_id.as_str(),
                Some(a.id.as_str()),
                a.display_name.as_str(),
            )
        }),
    );
    let show_badge = icons::should_show_instance_badge(same_brand_count, accent);
    icons::agent_instance_icon(
        &th.agent_id,
        th.instance_id.as_deref(),
        display_name,
        accent,
        show_badge,
        size,
        cutout_bg,
        t,
    )
}
