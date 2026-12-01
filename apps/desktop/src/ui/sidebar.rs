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

use pigcode_protocol::ThreadStatus;
use rune::{Color, El, Icon, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::{Menu, MenuItem, Placement, TextInput};

use crate::state::{
    DesktopState, HomeView, PrimaryNav, ProjectUiItem, SettingsSection, SidebarContextMenu,
    SidebarGrouping, SidebarStatusScope, SidebarThreadOrder, ThreadDisplay, WorkbenchTab,
    WorkbenchTabKind,
};
use crate::ui::icons;
use crate::ui::theme::{HostDotColor, PigcodeTheme};

pub fn build_sidebar(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    match state.nav {
        PrimaryNav::Home => build_work_sidebar(state, t, layer),
        PrimaryNav::Settings => build_settings_sidebar(state, t),
    }
}

fn build_work_sidebar(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let schedules_active = matches!(state.home_view, HomeView::Schedules);
    let new_thread_sc = if cfg!(target_os = "macos") {
        "⌘N"
    } else {
        "Ctrl N"
    };

    // Fixed top navigation matching legacy `WorkspaceSidebarHead` (`workspace-sidebar-layout.tsx`):
    // `新会话` is an action button and NEVER renders an active/selected pill; only `定时任务`
    // and concrete thread rows carry selected state.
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
        .size(22.0, 22.0)
        .radius(6.0)
        .center()
        .fill(if state.sidebar_menu_open || filter_active {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            s.sidebar_menu_open = !s.sidebar_menu_open;
        })
        .child(icon(&icons::SLIDERS, 13.0).color(if state.sidebar_menu_open || filter_active {
            t.text_primary
        } else {
            t.text_muted
        }));
    if !(state.sidebar_menu_open || filter_active) {
        filter_trigger = filter_trigger.hover(t.hover).press(t.selected);
    }

    let check_badge = |active: bool| if active { "✓" } else { "" };
    let mut customize_menu = Menu::new("sidebar-customize-menu")
        .trigger(filter_trigger)
        .placement(Placement::BottomEnd)
        .gutter(6.0)
        .min_width(196.0)
        .open(state.sidebar_menu_open)
        .group_label("分组方式")
        .item(
            MenuItem::new(SidebarGrouping::Project.label())
                .icon(&icons::FOLDER)
                .badge(check_badge(
                    state.sidebar_grouping == SidebarGrouping::Project,
                ))
                .on_select(|s: &mut DesktopState| {
                    s.sidebar_grouping = SidebarGrouping::Project;
                    s.sidebar_menu_open = false;
                }),
        )
        .item(
            MenuItem::new(SidebarGrouping::Updated.label())
                .icon(&icons::CLOCK)
                .badge(check_badge(
                    state.sidebar_grouping == SidebarGrouping::Updated,
                ))
                .on_select(|s: &mut DesktopState| {
                    s.sidebar_grouping = SidebarGrouping::Updated;
                    s.sidebar_menu_open = false;
                }),
        )
        .item(
            MenuItem::new(SidebarGrouping::Status.label())
                .icon(&icons::SLIDERS)
                .badge(check_badge(
                    state.sidebar_grouping == SidebarGrouping::Status,
                ))
                .on_select(|s: &mut DesktopState| {
                    s.sidebar_grouping = SidebarGrouping::Status;
                    s.sidebar_menu_open = false;
                }),
        )
        .separator()
        .group_label("排序与显示")
        .item(
            MenuItem::new("按更新时间排序")
                .badge(check_badge(
                    state.sidebar_thread_order == SidebarThreadOrder::Updated,
                ))
                .on_select(|s: &mut DesktopState| {
                    s.sidebar_thread_order = SidebarThreadOrder::Updated;
                    s.sidebar_menu_open = false;
                }),
        )
        .item(
            MenuItem::new("按状态排序")
                .badge(check_badge(
                    state.sidebar_thread_order == SidebarThreadOrder::Status,
                ))
                .on_select(|s: &mut DesktopState| {
                    s.sidebar_thread_order = SidebarThreadOrder::Status;
                    s.sidebar_menu_open = false;
                }),
        )
        .item(
            MenuItem::new("显示更新时间")
                .badge(check_badge(state.sidebar_show_time))
                .on_select(|s: &mut DesktopState| {
                    s.sidebar_show_time = !s.sidebar_show_time;
                    s.sidebar_menu_open = false;
                }),
        )
        .item(
            MenuItem::new("显示已归档会话")
                .badge(check_badge(state.sidebar_show_archived))
                .on_select(|s: &mut DesktopState| {
                    s.sidebar_show_archived = !s.sidebar_show_archived;
                    s.sidebar_menu_open = false;
                }),
        )
        .separator()
        .group_label("筛选状态")
        .item(
            MenuItem::new("全部会话")
                .badge(check_badge(
                    state.sidebar_status_scope == SidebarStatusScope::All,
                ))
                .on_select(|s: &mut DesktopState| {
                    s.sidebar_status_scope = SidebarStatusScope::All;
                    s.sidebar_menu_open = false;
                }),
        )
        .item(
            MenuItem::new("仅进行中 / 待审批")
                .badge(check_badge(
                    state.sidebar_status_scope == SidebarStatusScope::Attention,
                ))
                .on_select(|s: &mut DesktopState| {
                    s.sidebar_status_scope = SidebarStatusScope::Attention;
                    s.sidebar_menu_open = false;
                }),
        )
        .item(
            MenuItem::new("仅未读")
                .badge(check_badge(
                    state.sidebar_status_scope == SidebarStatusScope::Unread,
                ))
                .on_select(|s: &mut DesktopState| {
                    s.sidebar_status_scope = SidebarStatusScope::Unread;
                    s.sidebar_menu_open = false;
                }),
        );

    let has_unread = state.threads.iter().any(|th| th.unread);
    if has_unread {
        customize_menu = customize_menu.separator().item(
            MenuItem::new("全部标为已读").on_select(|s: &mut DesktopState| {
                s.mark_all_threads_read();
                s.sidebar_menu_open = false;
            }),
        );
    }

    let filter_btn = customize_menu
        .on_close(|s: &mut DesktopState| {
            s.sidebar_menu_open = false;
        })
        .build(&t.kit, layer);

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
            small_icon_btn("sidebar-add-project-btn", "添加项目", &icons::FOLDER_PLUS, t)
                .on_press(|s: &mut DesktopState| {
                    s.pick_and_add_project();
                }),
        );

    let visible_threads = filtered_sorted_threads(state);
    let mut list_groups = col().key("sidebar-project-groups").w_full().gap(6.0);

    // Pinned threads float in their own top section (matching legacy `workspace-sidebar.tsx`).
    let pinned_threads: Vec<&ThreadDisplay> = visible_threads
        .iter()
        .copied()
        .filter(|th| th.pinned)
        .collect();
    if !pinned_threads.is_empty() {
        let mut pinned_group = col()
            .key("sidebar-pinned-group")
            .w_full()
            .gap(2.0)
            .child(
                el().px(8.0)
                    .py(2.0)
                    .child(text("置顶").font(t.ty_small).color(t.text_muted)),
            );
        for th in pinned_threads {
            pinned_group = pinned_group.child(build_thread_row(th, true, state, t));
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
                    .px(10.0)
                    .py(12.0)
                    .gap(8.0)
                    .child(
                        text("还没有项目")
                            .font(t.ty_caption)
                            .color(t.text_muted),
                    )
                    .child(
                        row()
                            .key("sidebar-empty-add-project")
                            .role("button")
                            .h(28.0)
                            .px(10.0)
                            .gap(6.0)
                            .center_y()
                            .radius(7.0)
                            .border(0.5, t.control_border)
                            .hover(t.hover)
                            .press(t.selected)
                            .on_press(|s: &mut DesktopState| s.pick_and_add_project())
                            .child(icon(&icons::FOLDER_PLUS, 13.0).color(t.text_secondary))
                            .child(
                                text("添加项目文件夹")
                                    .font(t.ty_caption)
                                    .color(t.text_body),
                            ),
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
                    .gap(2.0)
                    .child(build_project_row(proj, open, t));

                if open {
                    if proj_threads.is_empty() {
                        group = group.child(
                            el().px(26.0)
                                .py(4.0)
                                .child(text("还没有会话").font(t.ty_caption).color(t.text_muted)),
                        );
                    } else {
                        for th in proj_threads {
                            group = group.child(build_thread_row(th, false, state, t));
                        }
                    }
                }
                list_groups = list_groups.child(group);
            }
        }
        SidebarGrouping::Updated => {
            if unpinned.is_empty() {
                list_groups = list_groups.child(
                    el().px(10.0)
                        .py(8.0)
                        .child(text("没有匹配的会话").font(t.ty_caption).color(t.text_muted)),
                );
            } else {
                let mut flat = col().w_full().gap(2.0);
                for th in unpinned {
                    flat = flat.child(build_thread_row(th, true, state, t));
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
                let mut sec = col().w_full().gap(2.0).child(
                    el().px(8.0)
                        .py(2.0)
                        .child(text(label).font(t.ty_small).color(t.text_muted)),
                );
                for th in matching {
                    sec = sec.child(build_thread_row(th, true, state, t));
                }
                list_groups = list_groups.child(sec);
            }
            if !any {
                list_groups = list_groups.child(
                    el().px(10.0)
                        .py(8.0)
                        .child(text("没有匹配的会话").font(t.ty_caption).color(t.text_muted)),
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
        .scroll(ScrollSpec { stick_bottom: false })
        .child(section_header)
        .child(list_groups);

    col()
        .key("work-sidebar")
        .w(state.sidebar_width)
        .min_w(0.0)
        .h_full()
        .clip_rounded(0.0)
        .fill(t.content_bg)
        .child(fixed_head)
        .child(scroll_body)
}

fn filtered_sorted_threads(state: &DesktopState) -> Vec<&ThreadDisplay> {
    let mut items: Vec<&ThreadDisplay> = state
        .threads
        .iter()
        .filter(|th| {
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

/// Interactive project row matching legacy `ProjectRow`:
/// click toggles expand/collapse, hover reveals trailing `+` to start a thread in this project,
/// secondary-click opens the project context menu.
fn build_project_row(proj: &ProjectUiItem, open: bool, t: &PigcodeTheme) -> El {
    let toggle_id = proj.id.clone();
    let add_id = proj.id.clone();
    let ctx_id = proj.id.clone();
    let folder_icon = if open {
        &icons::FOLDER_OPEN
    } else {
        &icons::FOLDER
    };

    let add_thread_btn = el()
        .key(format!("proj-add-{}", proj.id))
        .role("button")
        .label(format!("在 {} 中新建会话", proj.name))
        .size(20.0, 20.0)
        .radius(5.0)
        .center()
        .hover(t.hover)
        .press(t.selected)
        .group_opacity(0.0, 1.0)
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            s.open_new_thread_for_project(&add_id, tx);
        })
        .child(icon(&icons::PLUS, 12.0).color(t.text_secondary));

    row()
        .key(format!("proj-row-{}", proj.id))
        .role("button")
        .w_full()
        .h(28.0)
        .pl(8.0)
        .pr(4.0)
        .gap(7.0)
        .center_y()
        .radius(8.0)
        .hover_group_pointer()
        .hover(t.hover)
        .press(t.selected)
        .on_press(move |s: &mut DesktopState| {
            s.toggle_project_expanded(&toggle_id);
        })
        .on_secondary_press(move |s: &mut DesktopState, point, _tx: &mut Tx| {
            s.sidebar_context_menu = Some(SidebarContextMenu::Project {
                project_id: ctx_id.clone(),
                point,
            });
        })
        .child(icon(folder_icon, 14.0).color(t.text_secondary))
        .child(
            text(proj.name.clone())
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(add_thread_btn)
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

    let dot_color = match th.status {
        ThreadStatus::WaitingApproval => t.warning,
        ThreadStatus::Running => t.success,
        ThreadStatus::Failed => t.danger,
        _ if th.unread => HostDotColor::Blue.color(t.dark),
        _ => t.text_muted.alpha(0.55),
    };

    let mut line1 = row()
        .w_full()
        .gap(7.0)
        .center_y()
        .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color))
        .child(
            text(th.title.clone())
                .font(if th.unread { t.ty_ui_medium } else { t.ty_ui })
                .color(if active || th.unread {
                    t.text_primary
                } else {
                    t.text_body
                })
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        );

    if state.sidebar_show_time {
        line1 = line1.child(
            text(th.time_label.clone())
                .font(t.ty_small)
                .color(t.text_muted),
        );
    }

    let mut line2 = row().w_full().pl(13.0).gap(5.0).center_y();
    if is_remote && let Some(h) = host {
        line2 = line2
            .child(
                el().size(6.0, 6.0)
                    .radius(3.0)
                    .fill(h.dot.color(t.dark)),
            )
            .child(text(h.name.clone()).font(t.ty_small).color(t.text_muted))
            .child(text("·").font(t.ty_small).color(t.text_muted));
    }
    line2 = line2
        .child(icon(&icons::BOT, 11.0).color(t.text_muted))
        .child(
            text(th.agent_name.clone())
                .font(t.ty_small)
                .color(t.text_muted),
        );
    if show_project && let Some(proj) = state.project_by_id(&th.project_id) {
        line2 = line2
            .child(text("·").font(t.ty_small).color(t.text_muted))
            .child(
                text(proj.name.clone())
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .truncate(),
            );
    }

    let tid = th.id.clone();
    let ctx_tid = th.id.clone();
    let mut thread_row = col()
        .key(format!("thread-row-{}", th.id))
        .role("button")
        .w_full()
        .px(8.0)
        .py(6.0)
        .gap(2.0)
        .radius(8.0)
        .fill(if active {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut DesktopState| s.open_thread(&tid))
        .on_secondary_press(move |s: &mut DesktopState, point, _tx: &mut Tx| {
            s.sidebar_context_menu = Some(SidebarContextMenu::Thread {
                thread_id: ctx_tid.clone(),
                point,
            });
        })
        .child(line1)
        .child(line2);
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
            let p_up = pid.clone();
            let p_down = pid.clone();
            let p_remove = pid.clone();

            let mut menu = Menu::new("sidebar-project-context-menu")
                .at(point.x, point.y)
                .open(true)
                .min_width(172.0)
                .item(
                    MenuItem::new("新建会话")
                        .icon(&icons::PENCIL)
                        .on_select_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                            s.sidebar_context_menu = None;
                            s.open_new_thread_for_project(&p_new, tx);
                        }),
                )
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

            if can_up || can_down {
                menu = menu.separator();
            }
            if can_up {
                menu = menu.item(MenuItem::new("上移").on_select(move |s: &mut DesktopState| {
                    s.sidebar_context_menu = None;
                    s.move_project_by(&p_up, -1);
                }));
            }
            if can_down {
                menu = menu.item(MenuItem::new("下移").on_select(move |s: &mut DesktopState| {
                    s.sidebar_context_menu = None;
                    s.move_project_by(&p_down, 1);
                }));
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
            let pin_label = if th.pinned { "取消置顶" } else { "置顶会话" };
            let read_label = if th.unread { "标为已读" } else { "标为未读" };
            let arch_label = if th.archived { "取消归档" } else { "归档会话" };

            let _ = Menu::new("sidebar-thread-context-menu")
                .at(point.x, point.y)
                .open(true)
                .min_width(164.0)
                .item(
                    MenuItem::new(pin_label)
                        .icon(&icons::PIN)
                        .on_select(move |s: &mut DesktopState| {
                            s.sidebar_context_menu = None;
                            s.toggle_thread_pinned(&t_pin);
                        }),
                )
                .item(
                    MenuItem::new(read_label).on_select(move |s: &mut DesktopState| {
                        s.sidebar_context_menu = None;
                        s.toggle_thread_unread(&t_read);
                    }),
                )
                .separator()
                .item(
                    MenuItem::new(arch_label)
                        .icon(&icons::ARCHIVE)
                        .on_select(move |s: &mut DesktopState| {
                            s.sidebar_context_menu = None;
                            s.toggle_thread_archived(&t_arch);
                        }),
                )
                .on_close(|s: &mut DesktopState| {
                    s.sidebar_context_menu = None;
                })
                .build(&t.kit, layer);
        }
    }
}

fn build_settings_sidebar(state: &DesktopState, t: &PigcodeTheme) -> El {
    let search = el()
        .w_full()
        .radius(8.0)
        .fill(t.field_bg)
        .border(0.5, t.hairline)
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
        .fill(t.content_bg)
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
                s.settings.active_host_id = next_id;
                s.settings.host_name_edit.replace_text(&next_name);
                s.settings.active_pairing = None;
                s.sync_from_store();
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

    let sec_row = |sec: SettingsSection, glyph: &'static Icon| {
        let active = state.settings.section == sec;
        flat_nav_row(
            format!("settings-nav-{sec:?}"),
            glyph,
            sec.label(),
            None,
            active,
            t,
        )
        .on_press(move |s: &mut DesktopState| {
            s.settings.section = sec;
        })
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
        .fill(t.content_bg)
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
        .child(sec_row(SettingsSection::Daemon, &icons::PLUG))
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
        .fill(if active {
            t.selected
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
                .font(if active { t.ty_ui_medium } else { t.ty_ui })
                .color(if active {
                    t.text_primary
                } else {
                    t.text_body
                })
                .grow(1.0),
        );
    if let Some(sc) = shortcut {
        row_el = row_el.child(text(sc).font(t.ty_small).color(t.text_muted));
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
        .size(22.0, 22.0)
        .radius(6.0)
        .center()
        .fill(Color::TRANSPARENT)
        .hover(t.hover)
        .press(t.selected)
        .child(icon(glyph, 13.0).color(t.text_muted))
}
