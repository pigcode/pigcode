//! Home main column:
//! - New-thread empty state: cube logo, greeting, 2px hairline nested four-rounded-corner
//!   composer card (`r=18` outer gray tray + `r=16` inner white/content card with 2px side/bottom
//!   gap), and 4 quick-action outline capsules.
//! - Active-thread view: flat 36px header, transcript with user bubble, gray process lines,
//!   collapsible tool trace with vertical guide, compact single-line changes card, anchored
//!   approval card above the single-line capsule composer, and bottom collapsible PTY terminal drawer.

use chrono::Timelike;
use pigcode_client::{TimelineItem, ToolTraceItem};
use pigcode_protocol::{
    ApprovalDecision as ProtoApprovalDecision, CheckpointPhase as ProtoCheckpointPhase,
    NoticeLevel, PendingRequestKind, PendingRequestView, PermissionMode, PlanStepStatus, ProjectId,
    QuestionItem,
};
use rune::{
    Align, Color, Cursor, Drag, El, Icon, Phase, ScrollSpec, Side, Spring, Transition, Tx, col, el,
    hairline, icon, row, text,
};
use rune_kit::{
    Markdown, Menu, MenuItem, Placement, PopupItem, PopupList, TextArea, TextInput, popover, scrim,
};

use crate::state::{
    ApprovalDecision, DesktopState, HomeView, SplitterId, TERMINAL_DRAWER_DEFAULT_FRAC,
    WorkbenchTab, WorkbenchTabKind,
};
use crate::state_sync::permission_mode_label;
use crate::terminal_view::{TerminalSurfaceKeys, build_terminal_surface_with_keys};
use crate::ui::icons;
use crate::ui::theme::{HostDotColor, PigcodeTheme};

/// Critically damped panel motion shared by the center column, composer dock, and terminal drawer
/// so collapse/expand frames remain strictly 1:1 synchronized.
pub const PANEL_SPRING: Spring = Spring::new(0.22, 0.0);

pub fn build_home_main(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let body = match &state.home_view {
        HomeView::NewThread => build_new_thread_view(state, t, layer),
        HomeView::Schedules => build_schedules_view(state, t),
        HomeView::Thread(_) => build_active_thread_view(state, t, layer),
    };

    let open = state.terminal_drawer_open;
    let panes_col = col()
        .key("home-main-panes")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .child(body)
        .child(build_terminal_divider(state, t))
        .child(build_bottom_terminal_drawer(state, t));

    let mut drawer_spacer = el()
        .key("terminal-splitter-spacer-bottom")
        .w_full()
        .min_h(0.0)
        .a11y_hidden();
    drawer_spacer = if open {
        drawer_spacer.h_frac(state.terminal_drawer_frac).min_h(96.0)
    } else {
        drawer_spacer.h(0.0)
    };

    // Unoccluded 9px tall horizontal resize handle track painted AFTER body and terminal drawer.
    let splitter_track = col()
        .key("terminal-splitter-track")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .child(
            el().key("terminal-splitter-spacer-top")
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .a11y_hidden(),
        )
        .child(build_terminal_splitter_anchor(open))
        .child(drawer_spacer);

    let mut container = el()
        .key("home-main-column")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .fill(t.content_bg)
        .clip_rounded(0.0)
        .on_layout(|s: &mut DesktopState, rect| {
            if rect[3] > 120.0 {
                s.main_col_height = rect[3];
            }
        })
        .child(panes_col)
        .child(splitter_track);
    if !t.reduce_motion {
        container = container.motion(PANEL_SPRING);
    }

    if state.active_splitter == Some(SplitterId::Terminal) {
        container = container.child(
            el().key("terminal-splitter-drag-shield")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .hit()
                .cursor(Cursor::ResizeNs)
                .fill(Color::TRANSPARENT)
                .a11y_hidden()
                .transition(Transition::none()),
        );
    }

    container
}

fn build_new_thread_view(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let logo = el()
        .key("new-thread-logo")
        .size(32.0, 32.0)
        .center()
        .child(icon(&icons::CUBE_LOGO, 28.0).color(t.text_muted));

    let greeting_text = if state.live_mode {
        match chrono::Local::now().hour() {
            5..12 => "早上好，接下来做什么？",
            12..14 => "中午好，接下来做什么？",
            14..18 => "下午好，接下来做什么？",
            _ => "晚上好，接下来做什么？",
        }
    } else {
        "晚上好，接下来做什么？"
    };
    let greeting = text(greeting_text)
        .font(t.ty_greeting)
        .color(t.text_primary);

    let has_project = state.selected_project_id.is_some();

    // Top quiet 28px trigger strip inside the outer gray frame (matching legacy `NewThreadView` +
    // `DraftWorkspaceControls` + `ProjectWorktreeMenu` + `HostPickerMenu`).
    let project_trigger_el = quiet_trigger(
        "trig-project",
        Some(icon(&icons::FOLDER, 13.0).color(t.text_muted)),
        if has_project {
            &state.selected_project_name
        } else {
            "选择项目"
        },
        t,
    )
    .on_press(|s: &mut DesktopState| {
        s.project_picker_open = !s.project_picker_open;
        s.host_picker_open = false;
        s.workdir_picker_open = false;
        s.branch_picker_open = false;
        s.agent_picker_open = false;
    });

    let mut project_menu = Menu::new("new-thread-project-menu")
        .trigger(project_trigger_el)
        .placement(Placement::BottomStart)
        .gutter(6.0)
        .min_width(220.0)
        .open(state.project_picker_open)
        .group_label("选择项目");
    for proj in &state.projects {
        let pid = proj.id.clone();
        let selected = state.selected_project_id.as_deref() == Some(proj.id.as_str());
        let host_suffix = state
            .host_meta(&proj.host_id)
            .filter(|h| !h.is_local)
            .map(|h| h.name.as_str())
            .unwrap_or("");
        let badge = if selected { "✓" } else { host_suffix };
        project_menu = project_menu.item(
            MenuItem::new(proj.name.clone())
                .icon(&icons::FOLDER)
                .badge(badge)
                .on_select(move |s: &mut DesktopState| {
                    s.project_picker_open = false;
                    s.select_project(&pid);
                }),
        );
    }
    let project_picker = project_menu
        .separator()
        .item(
            MenuItem::new("添加项目文件夹…")
                .icon(&icons::FOLDER_PLUS)
                .on_select(|s: &mut DesktopState| {
                    s.project_picker_open = false;
                    s.pick_and_add_project();
                }),
        )
        .on_close(|s: &mut DesktopState| {
            s.project_picker_open = false;
        })
        .build(&t.kit, layer);

    let active_host_dot = state
        .host_meta(&state.selected_host_id)
        .map_or(HostDotColor::Blue, |h| h.dot);

    // Interactive Host picker (`HostPickerMenu`) matching legacy `new-thread-page.tsx`.
    let host_trigger_el = quiet_trigger(
        "trig-host",
        Some(
            row()
                .gap(5.0)
                .center_y()
                .child(
                    el().size(6.0, 6.0)
                        .radius(3.0)
                        .fill(active_host_dot.color(t.dark)),
                )
                .child(icon(&icons::LAPTOP, 13.0).color(t.text_muted)),
        ),
        &state.selected_host_name,
        t,
    )
    .on_press(|s: &mut DesktopState| {
        s.host_picker_open = !s.host_picker_open;
        s.project_picker_open = false;
        s.workdir_picker_open = false;
        s.branch_picker_open = false;
        s.agent_picker_open = false;
    });

    let mut host_menu = Menu::new("new-thread-host-menu")
        .trigger(host_trigger_el)
        .placement(Placement::BottomStart)
        .gutter(6.0)
        .min_width(220.0)
        .open(state.host_picker_open)
        .group_label("运行主机");
    for host in &state.hosts {
        let hid = host.id.clone();
        let selected = state.selected_host_id == host.id;
        let badge = if selected {
            "✓"
        } else if !host.online {
            "离线"
        } else if host.is_local {
            "本机"
        } else {
            host.channel_label.as_str()
        };
        let mut item = MenuItem::new(host.name.clone())
            .icon(&icons::LAPTOP)
            .badge(badge);
        if host.online {
            item = item.on_select(move |s: &mut DesktopState| {
                s.select_draft_host(&hid);
            });
        } else {
            item = item.disabled(true);
        }
        host_menu = host_menu.item(item);
    }
    let host_picker = host_menu
        .separator()
        .item(MenuItem::new("添加远程主机…").icon(&icons::PLUS).on_select(
            |s: &mut DesktopState| {
                s.host_picker_open = false;
                s.open_add_remote_host_dialog(None);
            },
        ))
        .item(
            MenuItem::new("管理远程主机与本机共享")
                .icon(&icons::HOST_NODE)
                .on_select(|s: &mut DesktopState| {
                    s.host_picker_open = false;
                    s.open_settings(crate::state::SettingsSection::RemoteHosts);
                }),
        )
        .on_close(|s: &mut DesktopState| {
            s.host_picker_open = false;
        })
        .build(&t.kit, layer);

    let trigger_divider = || el().w(1.0).h(12.0).fill(t.hairline).a11y_hidden();

    let mut trigger_strip = row()
        .key("new-thread-triggers")
        .w_full()
        .min_w(0.0)
        .h(28.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .scroll_x()
        .scroll_edge_fade(12.0)
        .child(project_picker);

    if !state.hosts.is_empty() {
        trigger_strip = trigger_strip.child(trigger_divider()).child(host_picker);
    }

    // Legacy `NewThreadView` (`{ready ? workspaceControls : null}`):
    // Workspace / Worktree picker and Git Branch picker appear only once a project is selected.
    if has_project {
        let workdir_label = state
            .selected_worktree_id
            .as_deref()
            .and_then(|wid| {
                let pid = state.selected_project_id.as_deref()?;
                state
                    .store
                    .worktrees_for_project(&ProjectId(pid.to_owned()))
                    .iter()
                    .find(|w| w.id.0 == wid)
                    .and_then(|w| w.branch.clone())
            })
            .unwrap_or_else(|| "项目文件夹".into());

        let workdir_trigger_el = quiet_trigger(
            "trig-workdir",
            Some(icon(&icons::FOLDER, 12.5).color(t.text_muted)),
            &workdir_label,
            t,
        )
        .on_press(|s: &mut DesktopState| {
            let next = !s.workdir_picker_open;
            s.workdir_picker_open = next;
            s.project_picker_open = false;
            s.host_picker_open = false;
            s.branch_picker_open = false;
            s.agent_picker_open = false;
            if next
                && let Some(pid) = s.selected_project_id.clone()
                && s.live_mode
            {
                let host_id = s
                    .project_by_id(&pid)
                    .map(|p| pigcode_protocol::HostId(p.host_id.clone()))
                    .unwrap_or_else(|| pigcode_protocol::HostId(s.selected_host_id.clone()));
                s.send_bridge(crate::host_bridge::BridgeCommand::WorktreeList {
                    host_id,
                    project_id: ProjectId(pid),
                });
            }
        });

        mount_workdir_popover(state, t, layer);

        trigger_strip = trigger_strip
            .child(trigger_divider())
            .child(workdir_trigger_el);

        if state.workspace_is_git && !state.selected_branch.is_empty() {
            let branch_trigger_el = quiet_trigger(
                "trig-branch",
                Some(icon(&icons::GIT_BRANCH, 13.0).color(t.text_muted)),
                &state.selected_branch,
                t,
            )
            .on_press(|s: &mut DesktopState| {
                let next = !s.branch_picker_open;
                s.branch_picker_open = next;
                s.project_picker_open = false;
                s.host_picker_open = false;
                s.workdir_picker_open = false;
                s.agent_picker_open = false;
                if next {
                    s.branch_search_edit.replace_text("");
                    s.refresh_draft_git();
                }
            });

            mount_branch_popover(state, t, layer);

            trigger_strip = trigger_strip.child(branch_trigger_el);
        }
    }

    mount_composer_popup(state, t, layer);

    let editor = TextArea::new(&state.composer.edit)
        .plain()
        .label("新会话输入框")
        .placeholder("想做什么？输入 @ 引用文件，/ 触发快捷命令")
        .auto_grow(2, 6)
        .width(None)
        .on_edit(|s: &mut DesktopState| &mut s.composer.edit)
        .on_key(|s: &mut DesktopState, ev, _tx| s.handle_composer_key(ev))
        .on_change(|s: &mut DesktopState, _tx| s.composer.sync_after_change())
        .build(&t.kit)
        .key("composer_input");

    let card_footer = build_composer_controls(state, t, layer);

    // Inner independent white/content card: ALL FOUR corners rounded (16px), ZERO focus border.
    let inner_card = col()
        .key("composer_box")
        .w_full()
        .radius(16.0)
        .fill(t.content_bg)
        .px(12.0)
        .pt(8.0)
        .pb(10.0)
        .gap(8.0)
        .child(editor)
        .child(card_footer);

    // Outer gray frame (r=18): 2px soft gray tray margin around the inner card, ZERO outer border.
    // Uses `w_full().max_w(680.0).min_w(0.0)` unless "页面全宽显示" is enabled.
    let mut outer_frame = col()
        .key("new-thread-composer-frame")
        .w_full()
        .min_w(0.0)
        .radius(18.0)
        .fill(t.field_bg)
        .px(2.0)
        .pb(2.0)
        .pt(0.0)
        .child(trigger_strip)
        .child(inner_card);
    if !state.appearance.full_width_page {
        outer_frame = outer_frame.max_w(680.0);
    }

    let mut quick_pills = row()
        .key("new-thread-quick-pills")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .justify_center()
        .center_y()
        .flex_wrap()
        .child(quick_capsule(
            "pill-intro",
            &icons::BOT,
            "介绍项目",
            "帮我梳理一下这个仓库的模块结构与核心入口",
            t,
        ))
        .child(quick_capsule(
            "pill-fix",
            &icons::REFRESH,
            "修复问题",
            "帮我排查当前分支里最可能出问题的边界条件",
            t,
        ))
        .child(quick_capsule(
            "pill-test",
            &icons::SLIDERS,
            "补测试",
            "为核心状态机补充单元与回归测试",
            t,
        ))
        .child(quick_capsule(
            "pill-review",
            &icons::CHECK,
            "检查改动",
            "检查当前工作区改动是否符合规范与测试要求",
            t,
        ));
    if !state.appearance.full_width_page {
        quick_pills = quick_pills.max_w(680.0);
    }

    let top_bar = row()
        .key("new-thread-header")
        .w_full()
        .h(36.0)
        .px(12.0)
        .gap(4.0)
        .center_y()
        .child(el().grow(1.0))
        .child(build_main_layout_controls(state, t));

    let mut stage = col()
        .key("new-thread-stage")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .px(24.0)
        .justify_center()
        .items_center()
        .gap(16.0);

    if let Some(err) = &state.local_host_error {
        stage = stage.child(
            col()
                .key("new-thread-host-error-banner")
                .w_full()
                .max_w(640.0)
                .px(14.0)
                .py(10.0)
                .gap(4.0)
                .radius(10.0)
                .fill(t.field_bg)
                .border(0.5, t.danger.alpha(0.55))
                .child(
                    text("本机 Host 未就绪")
                        .font(t.ty_ui_medium)
                        .color(t.danger),
                )
                .child(
                    text(err.clone())
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .wrap(),
                ),
        );
    }

    stage = stage.child(logo).child(greeting);
    if state.live_mode && !has_project && state.local_host_error.is_none() {
        stage = stage.child(
            text("请先添加或选择一个项目文件夹开始对话")
                .font(t.ty_caption)
                .color(t.text_muted),
        );
    }
    stage = stage
        .child(el().h(6.0))
        .child(outer_frame)
        .child(quick_pills);

    col()
        .key("new-thread-canvas")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .clip_rounded(0.0)
        .child(top_bar)
        .child(stage)
}

fn build_schedules_view(state: &DesktopState, t: &PigcodeTheme) -> El {
    let top_bar = row()
        .key("schedules-header")
        .w_full()
        .h(36.0)
        .px(12.0)
        .gap(4.0)
        .center_y()
        .child(el().grow(1.0))
        .child(build_main_layout_controls(state, t));

    col()
        .key("home-schedules-view")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .child(top_bar)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .center()
                .gap(8.0)
                .child(icon(&icons::CLOCK, 24.0).color(t.text_muted))
                .child(text("定时任务").font(t.ty_heading).color(t.text_primary))
                .child(
                    text("按计划在本地或远程主机自动触发 Agent 会话，将在后续 M2 迭代接入")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
        )
}

/// Center panel layout controls matching legacy Electron `PanelLayoutControls(maximizable = false)`:
/// always renders the bottom terminal toggle, and renders the right workbench toggle ONLY when
/// the right workbench is closed (when open, it moves to the trailing edge of the workbench bar).
fn build_main_layout_controls(state: &DesktopState, t: &PigcodeTheme) -> El {
    let term_open = state.terminal_drawer_open;
    let mut term_btn = el()
        .key("panel-terminal-toggle")
        .role("button")
        .label("切换底部终端")
        .size(26.0, 26.0)
        .radius(6.0)
        .center()
        .fill(if term_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            s.toggle_terminal_drawer();
        })
        .child(icon(&icons::PANEL_BOTTOM, 14.5).color(if term_open {
            t.text_primary
        } else {
            t.text_secondary
        }));
    if !term_open {
        term_btn = term_btn.hover(t.hover).press(t.selected);
    }

    let mut group = row()
        .key("main-layout-controls")
        .gap(2.0)
        .center_y()
        .child(term_btn);

    if !state.workbench.open {
        let right_btn = el()
            .key("panel-right-toggle")
            .role("button")
            .label("打开右侧工作台")
            .size(26.0, 26.0)
            .radius(6.0)
            .center()
            .fill(Color::TRANSPARENT)
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| {
                s.toggle_workbench();
            })
            .child(icon(&icons::PANEL_RIGHT, 14.5).color(t.text_secondary));
        group = group.child(right_btn);
    }

    group
}

fn build_active_thread_view(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let active_thread = state.active_thread();
    let title = active_thread
        .map(|th| th.title.as_str())
        .unwrap_or("showcase");
    let project_item = active_thread.and_then(|th| state.project_by_id(&th.project_id));
    let project_name = project_item
        .map(|p| p.name.as_str())
        .unwrap_or(state.selected_project_name.as_str());
    let worktree_root = active_thread.and_then(|th| {
        let store_th = state
            .store
            .thread(&pigcode_protocol::ThreadId(th.id.clone()))?;
        let wt_id = store_th.worktree_id.as_ref()?;
        state
            .store
            .worktrees_for_project(&store_th.project_id)
            .iter()
            .find(|w| &w.id == wt_id)
            .map(|w| w.cwd.as_deref().unwrap_or(w.path.as_str()))
    });
    let project_root = worktree_root
        .or_else(|| project_item.and_then(|p| p.root_path.as_deref()))
        .unwrap_or("~/workspace/rust/pigcode");
    let host_name = active_thread
        .and_then(|th| state.host_meta(&th.host_id))
        .map(|h| h.name.as_str())
        .unwrap_or(state.selected_host_name.as_str());
    let offline_host = state.active_thread_offline_host();

    // Legacy Electron `.panel-top` (`chat-view.tsx` + `thread-tabs.tsx` + `thread-details.tsx`):
    // Left: compact thread tab pill (`main` + optional subagent tabs); Right: `ThreadDetailsToggle`
    // opening the workspace + plan details popover (zero invented subtitle or "已就绪" status text).
    let main_tab_active = state.active_thread_tab == "main";
    let mut main_tab = row()
        .key("thread-tab-main")
        .role("tab")
        .h(26.0)
        .max_w(220.0)
        .px(9.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(if main_tab_active {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            s.active_thread_tab = "main".into();
        })
        .child(
            text(title)
                .font(if main_tab_active {
                    t.ty_ui_medium
                } else {
                    t.ty_ui
                })
                .color(if main_tab_active {
                    t.text_primary
                } else {
                    t.text_secondary
                })
                .truncate()
                .shrink()
                .min_w(0.0),
        );
    if !main_tab_active {
        main_tab = main_tab.hover(t.hover).press(t.selected);
    }

    let details_open = state.thread_details_open;
    let mut details_toggle = el()
        .key("thread-details-toggle")
        .role("button")
        .label("会话详情")
        .size(26.0, 26.0)
        .radius(6.0)
        .center()
        .fill(if details_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            s.thread_details_open = !s.thread_details_open;
        })
        .child(icon(&icons::DETAILS_CARD, 14.5).color(if details_open {
            t.text_primary
        } else {
            t.text_secondary
        }));
    if !details_open {
        details_toggle = details_toggle.hover(t.hover).press(t.selected);
    }

    if details_open {
        let diff_count = state.workbench.diff_file_count;
        let diff_added = state.workbench.diff_added;
        let diff_removed = state.workbench.diff_removed;
        let details_body = col()
            .key("thread-details-card")
            .w(276.0)
            .padding(12.0)
            .gap(10.0)
            .child(
                col()
                    .w_full()
                    .gap(6.0)
                    .child(text("工作区").font(t.ty_small).color(t.text_muted))
                    .child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .center_y()
                            .child(icon(&icons::FOLDER, 13.0).color(t.text_muted))
                            .child(
                                text(project_name)
                                    .font(t.ty_ui_medium)
                                    .color(t.text_primary)
                                    .grow(1.0),
                            )
                            .child(text(host_name).font(t.ty_small).color(t.text_muted)),
                    )
                    .child(
                        text(project_root)
                            .font(t.ty_mono)
                            .color(t.text_muted)
                            .truncate(),
                    )
                    .child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .center_y()
                            .child(icon(&icons::GIT_BRANCH, 13.0).color(t.text_muted))
                            .child(
                                text(state.selected_branch.clone())
                                    .font(t.ty_caption)
                                    .color(t.text_secondary)
                                    .grow(1.0),
                            )
                            .child(
                                row()
                                    .key("details-open-diff-btn")
                                    .role("button")
                                    .px(6.0)
                                    .py(2.0)
                                    .gap(4.0)
                                    .radius(5.0)
                                    .center_y()
                                    .hover(t.hover)
                                    .on_press(|s: &mut DesktopState| {
                                        s.thread_details_open = false;
                                        s.workbench.open = true;
                                        let badge = (s.workbench.diff_file_count > 0)
                                            .then(|| s.workbench.diff_file_count.to_string());
                                        s.workbench.open_or_focus(crate::state::WorkbenchTab {
                                            id: "tab:diff".into(),
                                            kind: WorkbenchTabKind::Diff,
                                            title: "改动".into(),
                                            badge,
                                            closable: true,
                                            preview: false,
                                        });
                                    })
                                    .child(
                                        text(format!("{diff_count} 改动"))
                                            .font(t.ty_small)
                                            .color(t.text_secondary),
                                    )
                                    .child(
                                        text(format!("+{diff_added}"))
                                            .font(t.ty_small)
                                            .color(t.success),
                                    )
                                    .child(
                                        text(format!("-{diff_removed}"))
                                            .font(t.ty_small)
                                            .color(t.danger),
                                    ),
                            ),
                    ),
            )
            .child(hairline(t.hairline).w_full())
            .child(build_details_plan_section(state, t));
        layer.push(
            scrim::<DesktopState>("thread-details-scrim", |s| {
                s.thread_details_open = false;
            })
            .fill(Color::TRANSPARENT),
        );
        let surface =
            popover::raised(&t.kit, details_body, 12.0).on_press(|_: &mut DesktopState| {});
        layer.push(popover::anchored(
            &t.kit,
            surface,
            "thread-details-toggle",
            Placement::BottomEnd,
            6.0,
        ));
    }

    let header = row()
        .key("thread-header")
        .w_full()
        .h(36.0)
        .px(12.0)
        .gap(4.0)
        .center_y()
        .child(main_tab)
        .child(el().grow(1.0))
        .child(details_toggle)
        .child(build_main_layout_controls(state, t));

    let offline_banner = offline_host.as_ref().map(|host| {
        let hid = host.id.clone();
        col()
            .key("thread-offline-banner")
            .w_full()
            .fill(t.field_bg)
            .child(
                row()
                    .w_full()
                    .min_h(32.0)
                    .px(16.0)
                    .py(6.0)
                    .gap(8.0)
                    .center_y()
                    .child(
                        el().size(6.0, 6.0)
                            .radius(3.0)
                            .fill(Color::TRANSPARENT)
                            .border(1.0, t.text_muted),
                    )
                    .child(
                        text(format!(
                            "主机「{}」当前离线 · 仅可读缓存，重连后可继续发送",
                            host.name
                        ))
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                    )
                    .child(
                        el().key("thread-offline-retry-btn")
                            .role("button")
                            .h(22.0)
                            .px(10.0)
                            .radius(11.0)
                            .center()
                            .cursor(Cursor::Pointer)
                            .fill(t.content_bg)
                            .border(0.5, t.control_border)
                            .hover(t.hover)
                            .press(t.selected)
                            .on_press(move |s: &mut DesktopState| {
                                s.reconnect_remote_host(&hid);
                            })
                            .child(text("立即重试").font(t.ty_small).color(t.text_primary)),
                    ),
            )
            .child(hairline(t.hairline).w_full())
    });

    let transcript = if state.live_mode {
        build_live_transcript(state, t)
    } else {
        build_sample_transcript(state, t)
    };

    let bottom_dock = if let Some(host) = &offline_host {
        let hid = host.id.clone();
        let readonly_capsule = row()
            .key("composer_offline_readonly")
            .w_full()
            .min_h(40.0)
            .px(14.0)
            .py(6.0)
            .gap(10.0)
            .center_y()
            .radius(20.0)
            .fill(t.field_bg)
            .border(0.5, t.hairline)
            .child(
                text("主机离线，重连后可继续发送")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .grow(1.0)
                    .truncate(),
            )
            .child(
                el().key("composer-offline-retry-btn")
                    .role("button")
                    .h(24.0)
                    .px(10.0)
                    .radius(12.0)
                    .center()
                    .cursor(Cursor::Pointer)
                    .fill(t.content_bg)
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(move |s: &mut DesktopState| {
                        s.reconnect_remote_host(&hid);
                    })
                    .child(text("立即重试").font(t.ty_small).color(t.text_primary)),
            );

        col()
            .key("thread-composer-dock")
            .w_full()
            .px(24.0)
            .pb(12.0)
            .gap(10.0)
            .child(readonly_capsule)
    } else {
        // Anchored approval or question card above the composer (always fully visible, zero shadow).
        let pending_card = if state.live_mode {
            state
                .active_timeline()
                .and_then(|tl| tl.first_pending_request())
                .map(|req| build_live_pending_request_card(req, state, t))
        } else {
            Some(build_approval_card(state, t))
        };

        // Single-line capsule composer pinned right above the bottom terminal drawer.
        mount_composer_popup(state, t, layer);
        let inline_editor = TextArea::new(&state.composer.edit)
            .plain()
            .label("会话输入框")
            .placeholder("接着说…")
            .auto_grow(1, 5)
            .width(None)
            .on_edit(|s: &mut DesktopState| &mut s.composer.edit)
            .on_key(|s: &mut DesktopState, ev, _tx| s.handle_composer_key(ev))
            .on_change(|s: &mut DesktopState, _tx| s.composer.sync_after_change())
            .build(&t.kit)
            .key("composer_input");

        let capsule = row()
            .key("composer_box")
            .w_full()
            .min_h(40.0)
            .px(10.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .radius(20.0)
            .fill(t.content_bg)
            .border(0.5, t.control_border)
            .child(
                el().key("composer-attach-btn")
                    .role("button")
                    .label("引用工作区文件")
                    .size(24.0, 24.0)
                    .radius(12.0)
                    .center()
                    .cursor(Cursor::Pointer)
                    .fill(t.field_bg)
                    .hover(t.selected)
                    .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                        s.trigger_composer_mention(tx);
                    })
                    .child(icon(&icons::PLUS, 13.0).color(t.text_secondary)),
            )
            .child(el().grow(1.0).shrink().min_w(0.0).child(inline_editor))
            .child(build_agent_and_send_cluster(state, t, layer));

        col()
            .key("thread-composer-dock")
            .w_full()
            .px(24.0)
            .pb(12.0)
            .gap(10.0)
            .children(pending_card)
            .child(capsule)
    };

    col()
        .key("active-thread-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .clip_rounded(0.0)
        .child(header)
        .children(offline_banner)
        .child(transcript)
        .child(bottom_dock)
}

fn build_details_plan_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let mut section = col()
        .w_full()
        .gap(5.0)
        .child(text("执行步骤").font(t.ty_small).color(t.text_muted));

    if state.live_mode {
        let steps = state
            .active_timeline()
            .map(|tl| tl.plan_steps.as_slice())
            .unwrap_or(&[]);
        if steps.is_empty() {
            return section.child(
                text("Agent 尚未提交计划步骤")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            );
        }
        for step in steps {
            let lead = match step.status {
                PlanStepStatus::Completed => icon(&icons::CHECK, 12.0).color(t.success),
                PlanStepStatus::InProgress => el().size(6.0, 6.0).radius(3.0).fill(t.warning),
                PlanStepStatus::Pending | PlanStepStatus::Skipped => el()
                    .size(6.0, 6.0)
                    .radius(3.0)
                    .fill(t.text_muted.alpha(0.5)),
            };
            section = section.child(
                row().gap(6.0).center_y().child(lead).child(
                    text(step.title.clone())
                        .font(t.ty_caption)
                        .color(if step.status == PlanStepStatus::InProgress {
                            t.text_primary
                        } else {
                            t.text_secondary
                        })
                        .wrap(),
                ),
            );
        }
        return section;
    }

    section
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(icon(&icons::CHECK, 12.0).color(t.success))
                .child(
                    text("检查 README 与工作区结构")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
        )
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(el().size(6.0, 6.0).radius(3.0).fill(t.warning))
                .child(
                    text("等待确认运行 cargo test")
                        .font(t.ty_caption)
                        .color(t.text_primary),
                ),
        )
}

fn build_live_transcript(state: &DesktopState, t: &PigcodeTheme) -> El {
    let mut transcript = col()
        .key("thread-transcript-scroll")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(24.0)
        .py(18.0)
        .gap(14.0)
        .scroll(ScrollSpec { stick_bottom: true });

    let Some(tl) = state.active_timeline() else {
        return transcript.child(
            row().w_full().py(24.0).justify_center().child(
                text("正在加载会话记录…")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    };

    if tl.has_more {
        transcript = transcript.child(
            row().w_full().justify_center().child(
                el().key("thread-load-older-btn")
                    .role("button")
                    .h(26.0)
                    .px(12.0)
                    .radius(13.0)
                    .center()
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .on_press(|s: &mut DesktopState| s.load_older_thread_events())
                    .child(
                        text("加载更早消息")
                            .font(t.ty_caption)
                            .color(t.text_secondary),
                    ),
            ),
        );
    }

    let items = tl.projected_items();
    if items.is_empty() && !state.is_active_thread_running() {
        return transcript.child(
            row().w_full().py(24.0).justify_center().child(
                text("暂无消息，在下方输入开始对话")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    }

    for (idx, item) in items.iter().enumerate() {
        match item {
            TimelineItem::UserMessage { seq, text: body } => {
                transcript = transcript.child(
                    row()
                        .key(format!("live-user-{seq}"))
                        .w_full()
                        .justify_end()
                        .child(
                            el().max_w(520.0)
                                .px(14.0)
                                .py(8.0)
                                .radius(12.0)
                                .fill(t.field_bg)
                                .child(
                                    text(body.clone())
                                        .font(t.ty_ui)
                                        .color(t.text_primary)
                                        .wrap(),
                                ),
                        ),
                );
            }
            TimelineItem::Reasoning {
                text: thought,
                streaming,
            } => {
                let heading = if *streaming {
                    "思考中…"
                } else {
                    "思考过程"
                };
                let expanded = state.process_expanded || *streaming;
                let chevron = if expanded {
                    &icons::CHEVRON_DOWN
                } else {
                    &icons::CHEVRON_RIGHT
                };
                let mut box_el = col()
                    .key(format!("live-reasoning-{idx}"))
                    .w_full()
                    .gap(4.0)
                    .child(
                        row()
                            .key(format!("live-reasoning-toggle-{idx}"))
                            .role("button")
                            .gap(6.0)
                            .py(2.0)
                            .center_y()
                            .on_press(|s: &mut DesktopState| {
                                s.process_expanded = !s.process_expanded;
                            })
                            .child(icon(chevron, 11.0).color(t.text_muted))
                            .child(icon(&icons::CLOCK, 13.0).color(t.text_muted))
                            .child(text(heading).font(t.ty_caption).color(t.text_muted)),
                    );
                if expanded {
                    box_el = box_el.child(
                        row()
                            .w_full()
                            .pl(6.0)
                            .gap(10.0)
                            .child(el().w(1.0).h_full().fill(t.hairline))
                            .child(
                                text(thought.clone())
                                    .font(t.ty_caption)
                                    .color(t.text_muted)
                                    .wrap()
                                    .grow(1.0),
                            ),
                    );
                }
                transcript = transcript.child(box_el);
            }
            TimelineItem::AssistantMessage {
                seq,
                text: body,
                streaming,
            } => {
                let md_key = match seq {
                    Some(s) => format!("live-assistant-{s}"),
                    None => format!("live-assistant-stream-{idx}"),
                };
                let rendered = Markdown::new(body)
                    .streaming(*streaming)
                    .build(&t.kit)
                    .key(md_key);
                transcript = transcript.child(el().w_full().child(rendered));
            }
            TimelineItem::ToolGroup { items: tools } => {
                transcript = transcript.child(build_live_tool_group(idx, tools, state, t));
            }
            TimelineItem::Subagent {
                tool_id,
                name,
                prompt,
                summary,
                completed,
                is_error,
            } => {
                let title = name.as_deref().unwrap_or("子代理");
                let detail = summary
                    .as_deref()
                    .or(prompt.as_deref())
                    .unwrap_or("运行中…");
                let dot_color = if !*completed {
                    t.warning
                } else if *is_error {
                    t.danger
                } else {
                    t.success
                };
                transcript = transcript.child(
                    row()
                        .key(format!("live-subagent-{tool_id}"))
                        .w_full()
                        .px(12.0)
                        .py(8.0)
                        .gap(8.0)
                        .center_y()
                        .radius(10.0)
                        .fill(t.field_bg)
                        .border(0.5, t.hairline)
                        .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color))
                        .child(text(title).font(t.ty_ui_medium).color(t.text_primary))
                        .child(
                            text(detail)
                                .font(t.ty_caption)
                                .color(t.text_secondary)
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        ),
                );
            }
            TimelineItem::Checkpoint {
                checkpoint_id,
                phase,
                label,
            } => {
                let phase_txt = match phase {
                    ProtoCheckpointPhase::Baseline => "基线检查点",
                    ProtoCheckpointPhase::Final => "结束检查点",
                    ProtoCheckpointPhase::Manual => "手动检查点",
                };
                let desc = match label {
                    Some(l) => format!("{phase_txt} · {l}"),
                    None => phase_txt.to_owned(),
                };
                transcript = transcript.child(
                    row()
                        .key(format!("live-cp-{}", checkpoint_id.0))
                        .role("button")
                        .h(28.0)
                        .px(10.0)
                        .gap(6.0)
                        .center_y()
                        .radius(8.0)
                        .border(0.5, t.hairline)
                        .hover(t.hover)
                        .on_press(|s: &mut DesktopState| {
                            s.workbench.open = true;
                            s.workbench.open_or_focus(WorkbenchTab {
                                id: "tab:checkpoints".into(),
                                kind: WorkbenchTabKind::Checkpoints,
                                title: "检查点".into(),
                                badge: None,
                                closable: true,
                                preview: false,
                            });
                        })
                        .child(icon(&icons::CLOCK, 12.0).color(t.text_muted))
                        .child(text(desc).font(t.ty_caption).color(t.text_secondary)),
                );
            }
            TimelineItem::Notice { level, message } => {
                let col_accent = match level {
                    NoticeLevel::Info => t.text_secondary,
                    NoticeLevel::Warning => t.warning,
                    NoticeLevel::Error => t.danger,
                };
                transcript = transcript.child(
                    el().key(format!("live-notice-{idx}"))
                        .w_full()
                        .px(12.0)
                        .py(8.0)
                        .radius(8.0)
                        .fill(t.field_bg)
                        .border(0.5, t.hairline)
                        .child(
                            text(message.clone())
                                .font(t.ty_caption)
                                .color(col_accent)
                                .wrap(),
                        ),
                );
            }
            TimelineItem::RunFailed { message } => {
                transcript = transcript.child(
                    el().key(format!("live-failed-{idx}"))
                        .w_full()
                        .px(12.0)
                        .py(9.0)
                        .radius(8.0)
                        .fill(t.field_bg)
                        .border(0.5, t.danger.alpha(0.45))
                        .child(
                            text(format!("运行失败：{message}"))
                                .font(t.ty_caption)
                                .color(t.danger)
                                .wrap(),
                        ),
                );
            }
            TimelineItem::RunInterrupted { reason } => {
                let label = match reason {
                    Some(r) => format!("运行已中断（{r}）"),
                    None => "运行已中断".into(),
                };
                transcript = transcript.child(
                    el().key(format!("live-interrupted-{idx}"))
                        .w_full()
                        .px(12.0)
                        .py(7.0)
                        .radius(8.0)
                        .fill(t.field_bg)
                        .child(text(label).font(t.ty_caption).color(t.text_muted)),
                );
            }
        }
    }

    if state.is_active_thread_running() && tl.streaming_text.is_empty() {
        transcript = transcript.child(
            row()
                .key("live-running-indicator")
                .gap(6.0)
                .center_y()
                .child(el().size(6.0, 6.0).radius(3.0).fill(t.success))
                .child(text("Agent 运行中…").font(t.ty_caption).color(t.text_muted)),
        );
    }

    if state.workbench.diff_file_count > 0 {
        let diff_count = state.workbench.diff_file_count;
        let diff_added = state.workbench.diff_added;
        let diff_removed = state.workbench.diff_removed;
        transcript = transcript.child(
            row()
                .key("thread-changes-card")
                .role("button")
                .w_full()
                .h(38.0)
                .px(12.0)
                .gap(8.0)
                .center_y()
                .radius(10.0)
                .fill(t.content_bg)
                .border(0.5, t.hairline)
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.workbench.open = true;
                    s.workbench.open_or_focus(WorkbenchTab {
                        id: "tab:diff".into(),
                        kind: WorkbenchTabKind::Diff,
                        title: "改动".into(),
                        badge: (s.workbench.diff_file_count > 0)
                            .then(|| s.workbench.diff_file_count.to_string()),
                        closable: true,
                        preview: false,
                    });
                })
                .child(icon(&icons::FILE, 14.0).color(t.text_secondary))
                .child(
                    text(format!("工作区改动 {diff_count} 个文件"))
                        .font(t.ty_ui)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(
                    text(format!("+{diff_added}"))
                        .font(t.ty_caption)
                        .color(t.success),
                )
                .child(
                    text(format!("-{diff_removed}"))
                        .font(t.ty_caption)
                        .color(t.danger),
                ),
        );
    }

    transcript
}

fn build_live_tool_group(
    group_idx: usize,
    tools: &[ToolTraceItem],
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let mut cmd_count = 0usize;
    let mut inspect_count = 0usize;
    let mut running = false;
    for tool in tools {
        if !tool.completed {
            running = true;
        }
        let lower = tool.tool_name.to_ascii_lowercase();
        if lower.contains("bash") || lower.contains("shell") || lower.contains("exec") {
            cmd_count += 1;
        } else {
            inspect_count += 1;
        }
    }
    let summary_text = match (inspect_count, cmd_count, running) {
        (0, c, true) => format!("正在执行 {c} 个命令…"),
        (0, c, false) => format!("已执行 {c} 个命令"),
        (i, 0, true) => format!("正在查阅 {i} 项…"),
        (i, 0, false) => format!("已查阅 {i} 项"),
        (i, c, true) => format!("正在查阅 {i} 项，执行 {c} 个命令…"),
        (i, c, false) => format!("已查阅 {i} 项，已执行 {c} 个命令"),
    };

    let chevron = if state.process_expanded {
        &icons::CHEVRON_DOWN
    } else {
        &icons::CHEVRON_RIGHT
    };
    let toggle = row()
        .key(format!("live-trace-toggle-{group_idx}"))
        .role("button")
        .gap(5.0)
        .py(2.0)
        .center_y()
        .on_press(|s: &mut DesktopState| {
            s.process_expanded = !s.process_expanded;
        })
        .child(icon(chevron, 13.0).color(t.text_muted))
        .child(text(summary_text).font(t.ty_ui).color(t.text_secondary));

    let mut block = col().w_full().gap(6.0).child(toggle);
    if !state.process_expanded {
        return block;
    }

    let mut lines_col = col().grow(1.0).shrink().min_w(0.0).gap(5.0);
    for tool in tools {
        let lower = tool.tool_name.to_ascii_lowercase();
        let glyph = if lower.contains("bash") || lower.contains("shell") || lower.contains("exec") {
            &icons::TERMINAL
        } else if lower.contains("grep") || lower.contains("search") || lower.contains("glob") {
            &icons::SEARCH
        } else {
            &icons::FILE
        };
        let label = match &tool.summary {
            Some(s) if !s.trim().is_empty() => format!("{} · {}", tool.tool_name, s.trim()),
            _ => tool.tool_name.clone(),
        };
        let status_color = if !tool.completed {
            t.warning
        } else if tool.is_error {
            t.danger
        } else {
            t.text_muted
        };
        let tid = tool.tool_id.clone();
        let file_path = tool.file_path.clone();
        let expanded = state.expanded_tool_ids.contains(&tool.tool_id);

        let item_row = row()
            .key(format!("live-tool-row-{}", tool.tool_id))
            .role("button")
            .w_full()
            .gap(7.0)
            .py(1.0)
            .center_y()
            .radius(5.0)
            .hover(t.hover)
            .on_press(move |s: &mut DesktopState| {
                if let Some(ref fp) = file_path {
                    s.open_workspace_file_from_trace(fp);
                } else if s.expanded_tool_ids.contains(&tid) {
                    s.expanded_tool_ids.remove(&tid);
                } else {
                    s.expanded_tool_ids.insert(tid.clone());
                }
            })
            .child(icon(glyph, 13.0).color(status_color))
            .child(
                text(label)
                    .font(t.ty_ui)
                    .color(if tool.is_error {
                        t.danger
                    } else {
                        t.text_secondary
                    })
                    .truncate()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            );

        lines_col = lines_col.child(item_row);
        if expanded
            && let Some(out) = &tool.output
            && !out.trim().is_empty()
        {
            let clipped: String = out.chars().take(1200).collect();
            lines_col = lines_col.child(
                el().w_full()
                    .px(10.0)
                    .py(6.0)
                    .radius(6.0)
                    .fill(t.code_inset_bg)
                    .border(0.5, t.hairline)
                    .child(text(clipped).font(t.ty_mono).color(t.text_secondary).wrap()),
            );
        }
    }

    block = block.child(
        row()
            .w_full()
            .pl(6.0)
            .gap(12.0)
            .child(el().w(1.0).h_full().fill(t.hairline))
            .child(lines_col),
    );
    block
}

fn build_live_pending_request_card(
    req: &PendingRequestView,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    match req.kind {
        PendingRequestKind::Approval => {
            let approval = req.approval.as_ref();
            let tool_name = approval.map_or("工具调用", |a| a.tool_name.as_str());
            let title = approval
                .and_then(|a| a.summary.as_deref())
                .filter(|s| !s.trim().is_empty())
                .map(|s| format!("允许 {tool_name}：{s}？"))
                .unwrap_or_else(|| format!("允许执行 {tool_name}？"));
            let command_text = approval
                .and_then(|a| a.command.clone())
                .or_else(|| {
                    approval
                        .and_then(|a| a.input.as_ref())
                        .and_then(|v| serde_json::to_string_pretty(v).ok())
                })
                .unwrap_or_else(|| tool_name.to_owned());
            let copy_cmd = command_text.clone();
            let allows_session = approval.is_some_and(|a| a.allows_session_grant);

            let mut actions = row().w_full().justify_end().gap(8.0).center_y().child(
                el().key("approval-deny-btn")
                    .role("button")
                    .h(24.0)
                    .px(10.0)
                    .radius(12.0)
                    .center()
                    .hover(t.hover)
                    .on_press(|s: &mut DesktopState| {
                        s.respond_pending_approval(ProtoApprovalDecision::Deny);
                    })
                    .child(text("拒绝").font(t.ty_caption).color(t.text_secondary)),
            );

            if allows_session {
                actions = actions.child(
                    el().key("approval-session-btn")
                        .role("button")
                        .h(24.0)
                        .px(12.0)
                        .radius(12.0)
                        .center()
                        .fill(t.content_bg)
                        .border(0.5, t.control_border)
                        .hover(t.hover)
                        .on_press(|s: &mut DesktopState| {
                            s.respond_pending_approval(ProtoApprovalDecision::AllowForSession);
                        })
                        .child(
                            text("这个会话都允许")
                                .font(t.ty_caption)
                                .color(t.text_primary),
                        ),
                );
            }

            actions = actions.child(
                el().key("approval-once-btn")
                    .role("button")
                    .h(24.0)
                    .px(12.0)
                    .radius(12.0)
                    .center()
                    .fill(t.primary_bg)
                    .on_press(|s: &mut DesktopState| {
                        s.respond_pending_approval(ProtoApprovalDecision::AllowOnce);
                    })
                    .child(text("允许一次").font(t.ty_caption).color(t.primary_fg)),
            );

            col()
                .key("thread-approval-card")
                .w_full()
                .padding(14.0)
                .gap(10.0)
                .radius(12.0)
                .fill(t.elevated_bg)
                .border(0.5, t.hairline)
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(icon(&icons::HAND, 15.0).color(t.text_primary))
                        .child(
                            text(title)
                                .font(t.ty_ui_medium)
                                .color(t.text_primary)
                                .wrap()
                                .grow(1.0),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .px(12.0)
                        .py(9.0)
                        .gap(8.0)
                        .center_y()
                        .radius(8.0)
                        .fill(t.code_inset_bg)
                        .border(0.5, t.hairline)
                        .child(
                            text(command_text)
                                .font(t.ty_mono)
                                .color(t.text_primary)
                                .wrap()
                                .grow(1.0),
                        )
                        .child(
                            el().key("approval-copy-btn")
                                .role("button")
                                .label("复制命令")
                                .size(22.0, 22.0)
                                .radius(5.0)
                                .center()
                                .hover(t.hover)
                                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                                    tx.copy(&copy_cmd);
                                    s.show_toast("已复制内容");
                                })
                                .child(icon(&icons::COPY, 13.0).color(t.text_muted)),
                        ),
                )
                .child(actions)
        }
        PendingRequestKind::Question => {
            let questions = req.questions.as_deref().unwrap_or(&[]);
            build_live_question_card(questions, state, t)
        }
    }
}

fn build_live_question_card(
    questions: &[QuestionItem],
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let mut card = col()
        .key("thread-question-card")
        .w_full()
        .padding(14.0)
        .gap(12.0)
        .radius(12.0)
        .fill(t.elevated_bg)
        .border(0.5, t.hairline)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::SPARK, 15.0).color(t.text_primary))
                .child(
                    text("Agent 需要你确认")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                ),
        );

    for q in questions {
        let selected_list = state
            .question_draft_selected
            .get(&q.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut q_col = col().w_full().gap(6.0).child(
            text(q.question.clone())
                .font(t.ty_ui)
                .color(t.text_primary)
                .wrap(),
        );
        if !q.options.is_empty() {
            let mut opts_row = row().w_full().gap(6.0).flex_wrap();
            for opt in &q.options {
                let is_sel = selected_list.iter().any(|x| x == &opt.label);
                let qid = q.id.clone();
                let lbl = opt.label.clone();
                let multi = q.multi_select;
                let mut pill = el()
                    .key(format!("q-opt-{}-{}", q.id, opt.label))
                    .role("button")
                    .px(10.0)
                    .py(5.0)
                    .radius(8.0)
                    .fill(if is_sel { t.primary_bg } else { t.content_bg })
                    .border(
                        0.5,
                        if is_sel {
                            t.primary_bg
                        } else {
                            t.control_border
                        },
                    )
                    .on_press(move |s: &mut DesktopState| {
                        s.toggle_question_option(&qid, &lbl, multi);
                    })
                    .child(text(opt.label.clone()).font(t.ty_caption).color(if is_sel {
                        t.primary_fg
                    } else {
                        t.text_primary
                    }));
                if !is_sel {
                    pill = pill.hover(t.hover);
                }
                opts_row = opts_row.child(pill);
            }
            q_col = q_col.child(opts_row);
        }
        let qid_edit = q.id.clone();
        let fallback_edit = rune::TextEdit::new("");
        let edit_ref = state
            .question_draft_custom
            .get(&q.id)
            .unwrap_or(&fallback_edit);
        q_col = q_col.child(
            el().w_full()
                .radius(8.0)
                .fill(t.content_bg)
                .border(0.5, t.control_border)
                .child(
                    TextInput::new(edit_ref)
                        .plain()
                        .label("补充说明")
                        .placeholder("可选：输入自定义回答…")
                        .width(None)
                        .on_edit(move |s: &mut DesktopState| {
                            s.question_draft_custom
                                .entry(qid_edit.clone())
                                .or_insert_with(|| rune::TextEdit::new(""))
                        })
                        .build(&t.kit),
                ),
        );
        card = card.child(q_col);
    }

    card.child(
        row().w_full().justify_end().child(
            el().key("question-submit-btn")
                .role("button")
                .h(26.0)
                .px(14.0)
                .radius(13.0)
                .center()
                .fill(t.primary_bg)
                .on_press(|s: &mut DesktopState| s.submit_pending_question())
                .child(text("提交回答").font(t.ty_caption).color(t.primary_fg)),
        ),
    )
}

fn build_sample_transcript(state: &DesktopState, t: &PigcodeTheme) -> El {
    // User message bubble (right-aligned light gray solid pill r=12).
    let user_bubble = row().w_full().justify_end().child(
        el().max_w(480.0)
            .px(14.0)
            .py(8.0)
            .radius(12.0)
            .fill(t.field_bg)
            .child(
                text("检查 README 是否需要更新")
                    .font(t.ty_ui)
                    .color(t.text_primary)
                    .wrap(),
            ),
    );

    // Process timing & thinking line (13px regular sans-serif gray).
    let process_meta = row()
        .gap(6.0)
        .center_y()
        .child(icon(&icons::CLOCK, 13.0).color(t.text_muted))
        .child(
            text("用时 1 秒 · 思考 持续了 1 秒")
                .font(t.ty_ui)
                .color(t.text_muted),
        );

    // Assistant plain prose (15/24, zero bubble).
    let assistant_prose = text("先看一下项目结构和现有的格式化逻辑。")
        .font(t.ty_transcript)
        .color(t.text_primary)
        .wrap()
        .w_full();

    // Collapsible tool trace summary + thin vertical guide line (non-mono UI sans-serif!).
    let chevron = if state.process_expanded {
        &icons::CHEVRON_DOWN
    } else {
        &icons::CHEVRON_RIGHT
    };
    let trace_toggle = row()
        .key("thread-trace-toggle")
        .role("button")
        .gap(5.0)
        .py(2.0)
        .center_y()
        .on_press(|s: &mut DesktopState| {
            s.process_expanded = !s.process_expanded;
        })
        .child(icon(chevron, 13.0).color(t.text_muted))
        .child(
            text("已查阅 5 项，已执行 1 命令")
                .font(t.ty_ui)
                .color(t.text_secondary),
        );

    let mut trace_block = col().w_full().gap(6.0).child(trace_toggle);
    if state.process_expanded {
        let trace_lines = row()
            .w_full()
            .pl(6.0)
            .gap(12.0)
            .child(el().w(1.0).h_full().fill(t.hairline))
            .child(
                col()
                    .grow(1.0)
                    .gap(5.0)
                    .child(trace_line(&icons::FILE, "已读取 README.md", t))
                    .child(trace_line(&icons::SEARCH, "已搜索 src/**/*.ts", t))
                    .child(trace_line(&icons::TERMINAL, "已执行 git status --short", t)),
            );
        trace_block = trace_block.child(trace_lines);
    }

    // Compact single-line changed-files card (click jumps straight to Diff tab in right workbench!).
    let changes_card = row()
        .key("thread-changes-card")
        .role("button")
        .w_full()
        .h(38.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .radius(10.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .hover(t.hover)
        .on_press(|s: &mut DesktopState| {
            s.workbench.open = true;
            s.workbench.select_tab("tab:diff");
            if s.workbench.active_tab_id.as_deref() != Some("tab:diff") {
                s.workbench.open_or_focus(WorkbenchTab {
                    id: "tab:diff".into(),
                    kind: WorkbenchTabKind::Diff,
                    title: "改动".into(),
                    badge: Some("3".into()),
                    closable: true,
                    preview: false,
                });
            }
        })
        .child(icon(&icons::FILE, 14.0).color(t.text_secondary))
        .child(
            text("改了 3 个文件")
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.0),
        )
        .child(text("+18").font(t.ty_caption).color(t.success))
        .child(text("-2").font(t.ty_caption).color(t.danger));

    let mut transcript = col()
        .key("thread-transcript-scroll")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(24.0)
        .py(18.0)
        .gap(14.0)
        .scroll(ScrollSpec { stick_bottom: true })
        .child(user_bubble)
        .child(process_meta)
        .child(assistant_prose)
        .child(trace_block)
        .child(changes_card);

    // Render any live messages submitted through the composer (skip initial M0 welcome placeholder).
    for (idx, msg) in state.composer.messages.iter().skip(1).enumerate() {
        let mut bubble = col()
            .key(format!("live-user-msg-{idx}"))
            .max_w(520.0)
            .px(14.0)
            .py(8.0)
            .gap(6.0)
            .radius(12.0)
            .fill(t.field_bg)
            .child(
                text(msg.text.clone())
                    .font(t.ty_ui)
                    .color(t.text_primary)
                    .wrap(),
            );
        if !msg.pills.is_empty() {
            let mut pills = row().gap(6.0).flex_wrap();
            for p in &msg.pills {
                pills = pills.child(
                    el().px(6.0)
                        .py(2.0)
                        .radius(4.0)
                        .fill(t.code_inset_bg)
                        .border(0.5, t.hairline)
                        .child(text(p.clone()).font(t.ty_mono).color(t.text_secondary)),
                );
            }
            bubble = bubble.child(pills);
        }
        transcript = transcript.child(row().w_full().justify_end().child(bubble));
    }

    transcript
}

fn build_approval_card(state: &DesktopState, t: &PigcodeTheme) -> El {
    let status_note = match state.approval_decision {
        ApprovalDecision::Pending => None,
        ApprovalDecision::AllowedOnce => Some(("已允许本次执行", t.success)),
        ApprovalDecision::AllowedSession => Some(("已允许本会话同类命令", t.success)),
        ApprovalDecision::Denied => Some(("已拒绝执行", t.danger)),
    };

    let mut card = col()
        .key("thread-approval-card")
        .w_full()
        .padding(14.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.elevated_bg)
        .border(0.5, t.hairline)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::HAND, 15.0).color(t.text_primary))
                .child(
                    text("运行这条命令？")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .children(status_note.map(|(msg, col)| text(msg).font(t.ty_caption).color(col))),
        )
        .child(
            row()
                .w_full()
                .px(12.0)
                .py(9.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .fill(t.code_inset_bg)
                .border(0.5, t.hairline)
                .child(
                    text("cargo test -p pigcode-protocol")
                        .font(t.ty_mono)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(
                    el().key("approval-copy-btn")
                        .role("button")
                        .label("复制命令")
                        .size(22.0, 22.0)
                        .radius(5.0)
                        .center()
                        .hover(t.hover)
                        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                            tx.copy("cargo test -p pigcode-protocol");
                            s.show_toast("已复制命令");
                        })
                        .child(icon(&icons::COPY, 13.0).color(t.text_muted)),
                ),
        );

    let actions = row()
        .w_full()
        .justify_end()
        .gap(8.0)
        .center_y()
        .child(
            el().key("approval-deny-btn")
                .role("button")
                .h(24.0)
                .px(10.0)
                .radius(12.0)
                .center()
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.approval_decision = ApprovalDecision::Denied;
                })
                .child(text("拒绝").font(t.ty_caption).color(t.text_secondary)),
        )
        .child(
            el().key("approval-session-btn")
                .role("button")
                .h(24.0)
                .px(12.0)
                .radius(12.0)
                .center()
                .fill(t.content_bg)
                .border(0.5, t.control_border)
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.approval_decision = ApprovalDecision::AllowedSession;
                })
                .child(
                    text("这个会话都允许")
                        .font(t.ty_caption)
                        .color(t.text_primary),
                ),
        )
        .child(
            el().key("approval-once-btn")
                .role("button")
                .h(24.0)
                .px(12.0)
                .radius(12.0)
                .center()
                .fill(t.primary_bg)
                .on_press(|s: &mut DesktopState| {
                    s.approval_decision = ApprovalDecision::AllowedOnce;
                })
                .child(text("允许一次").font(t.ty_caption).color(t.primary_fg)),
        );

    card = card.child(actions);
    card
}

fn build_terminal_divider(state: &DesktopState, t: &PigcodeTheme) -> El {
    let open = state.terminal_drawer_open;
    let active = state.active_splitter == Some(SplitterId::Terminal);
    let hovered = state.hovered_splitter == Some(SplitterId::Terminal);

    let line_color = if !open {
        Color::TRANSPARENT
    } else if active {
        t.focus_border.alpha(0.55)
    } else if hovered {
        t.focus_border.alpha(0.32)
    } else {
        t.hairline
    };

    el().key("terminal-splitter-wrap")
        .w_full()
        .h(if open { 1.0 } else { 0.0 })
        .min_h(if open { 1.0 } else { 0.0 })
        .fill(line_color)
        .a11y_hidden()
        .transition(Transition::none())
}

fn build_terminal_splitter_anchor(open: bool) -> El {
    let mut anchor = el()
        .key("terminal-splitter-anchor")
        .w_full()
        .h(if open { 1.0 } else { 0.0 })
        .min_h(if open { 1.0 } else { 0.0 });

    if open {
        let hit = el()
            .key("terminal-splitter-handle")
            .role("separator")
            .label("调整底部终端高度")
            .pin(Some(0.0), Some(-4.0), Some(0.0), Some(-4.0))
            .hit()
            .fill(Color::TRANSPARENT)
            .cursor(Cursor::ResizeNs)
            .transition(Transition::none())
            .on_hover_change(|s: &mut DesktopState, inside, _tx: &mut Tx| {
                if inside {
                    s.hovered_splitter = Some(SplitterId::Terminal);
                } else if s.hovered_splitter == Some(SplitterId::Terminal) {
                    s.hovered_splitter = None;
                }
            })
            .on_drag(
                |s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| match d.phase {
                    Phase::Down => {
                        s.active_splitter = Some(SplitterId::Terminal);
                        s.terminal_drag_origin_frac = Some(s.terminal_drawer_frac);
                    }
                    Phase::Move => {
                        let origin = s
                            .terminal_drag_origin_frac
                            .unwrap_or(s.terminal_drawer_frac);
                        let total_h = s.main_col_height.max(360.0);
                        s.set_terminal_frac(origin - d.dy / total_h);
                        tx.instant();
                    }
                    Phase::Up => {
                        s.active_splitter = None;
                        s.terminal_drag_origin_frac = None;
                    }
                },
            )
            .on_double_press(|s: &mut DesktopState| {
                s.set_terminal_frac(TERMINAL_DRAWER_DEFAULT_FRAC);
            });
        anchor = anchor.child(hit);
    }

    anchor
}

fn build_bottom_terminal_drawer(state: &DesktopState, t: &PigcodeTheme) -> El {
    let open = state.terminal_drawer_open;
    let active_tab = state
        .bottom_terminals
        .iter()
        .find(|tab| Some(tab.seq) == state.active_bottom_terminal_seq)
        .or_else(|| state.bottom_terminals.first());
    let active_seq = active_tab.map(|tab| tab.seq);
    let shell_label = active_tab
        .map(|tab| tab.terminal.shell_name.as_str())
        .filter(|s| !s.is_empty());

    let titles = state.bottom_terminal_titles();
    let mut tab_list = row()
        .key("terminal-drawer-tab-list")
        .h_full()
        .gap(4.0)
        .center_y();

    for (tab, title) in state.bottom_terminals.iter().zip(titles) {
        let seq = tab.seq;
        let selected = active_seq == Some(seq);

        let mut close_btn = el()
            .key(format!("bottom-term-close-{seq}"))
            .role("button")
            .label(format!("关闭终端 {title}"))
            .size(16.0, 16.0)
            .radius(4.0)
            .center()
            .hover(t.hover)
            .on_press(move |s: &mut DesktopState| s.close_bottom_terminal(seq))
            .child(icon(&icons::CLOSE, 9.5).color(t.text_muted));
        if !selected {
            close_btn = close_btn.group_opacity(0.0, 1.0);
        }

        let mut pill = row()
            .key(format!("bottom-term-tab-{seq}"))
            .role("tab")
            .h(24.0)
            .max_w(148.0)
            .pl(8.0)
            .pr(4.0)
            .gap(4.0)
            .center_y()
            .radius(6.0)
            .hover_group_pointer()
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| s.select_bottom_terminal(seq))
            .on_middle_press(move |s: &mut DesktopState, _tx: &mut Tx| {
                s.close_bottom_terminal(seq);
            })
            .child(
                text(title)
                    .font(t.ty_caption)
                    .color(if selected {
                        t.text_primary
                    } else {
                        t.text_secondary
                    })
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            )
            .child(close_btn);
        if !selected {
            pill = pill.hover(t.hover).press(t.selected);
        }
        tab_list = tab_list.child(pill);
    }

    let tabs_strip = row()
        .key("terminal-drawer-tabs")
        .shrink()
        .min_w(0.0)
        .h_full()
        .ml(6.0)
        .center_y()
        .scroll_x()
        .scroll_edge_fade(10.0)
        .child(tab_list);

    let mut tab_bar = row()
        .key("terminal-drawer-bar")
        .w_full()
        .h(34.0)
        .pl(12.0)
        .pr(8.0)
        .gap(6.0)
        .center_y()
        .fill(t.content_bg)
        .child(icon(&icons::TERMINAL, 13.5).color(t.text_muted))
        .child(text("终端").font(t.ty_caption).color(t.text_secondary));

    if let Some(shell) = shell_label {
        tab_bar = tab_bar.child(text(shell).font(t.ty_small).color(t.text_muted));
    }

    tab_bar = tab_bar
        .child(tabs_strip)
        .child(el().grow(1.0))
        .child(
            el().key("terminal-drawer-new-tab")
                .role("button")
                .label("新建终端标签")
                .size(24.0, 24.0)
                .radius(5.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    let _ = s.open_new_bottom_terminal();
                })
                .child(icon(&icons::PLUS, 13.0).color(t.text_muted)),
        )
        .child(
            el().key("terminal-drawer-close")
                .role("button")
                .label("收起底部终端")
                .size(24.0, 24.0)
                .radius(5.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    s.terminal_drawer_open = false;
                })
                .child(icon(&icons::CLOSE, 12.0).color(t.text_muted)),
        );

    let surface = if let Some(tab) = active_tab {
        let seq = tab.seq;
        build_terminal_surface_with_keys::<DesktopState, _, _>(
            &t.kit,
            &tab.terminal,
            TerminalSurfaceKeys::default(),
            Some(t.content_bg),
            move |s| {
                s.bottom_terminals
                    .iter_mut()
                    .find(|item| item.seq == seq)
                    .map(|item| &mut item.terminal)
            },
            DesktopState::focus_terminal,
        )
    } else {
        el().w_full().grow(1.0).fill(t.content_bg)
    };

    // Always mounted inside a zero-min clipped container so collapsing/expanding animates
    // height `0 <-> h_frac` on the exact same `PANEL_SPRING` as the composer dock above it.
    let mut drawer = col()
        .key("terminal-drawer")
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.content_bg)
        .clip_rounded(0.0)
        .opacity(if open { 1.0 } else { 0.0 })
        .child(tab_bar)
        .child(hairline(t.hairline).w_full())
        .child(surface);

    drawer = if open {
        drawer.h_frac(state.terminal_drawer_frac).min_h(96.0)
    } else {
        drawer.h(0.0)
    };

    drawer
}

fn build_composer_controls(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    row()
        .w_full()
        .center_y()
        .child(
            el().key("new-composer-attach")
                .role("button")
                .label("引用工作区文件")
                .size(24.0, 24.0)
                .radius(12.0)
                .center()
                .cursor(Cursor::Pointer)
                .fill(t.field_bg)
                .hover(t.selected)
                .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                    s.trigger_composer_mention(tx);
                })
                .child(icon(&icons::PLUS, 13.0).color(t.text_secondary)),
        )
        .child(el().grow(1.0))
        .child(build_agent_and_send_cluster(state, t, layer))
}

fn build_agent_and_send_cluster(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let shield_color = match state.selected_permission_mode {
        PermissionMode::FullAccess => t.warning,
        PermissionMode::ApprovalRequired => t.success,
        PermissionMode::AutoAcceptEdits | PermissionMode::Auto => t.text_secondary,
    };

    let chip_trigger = row()
        .key("composer-agent-chip")
        .role("button")
        .h(24.0)
        .px(6.0)
        .gap(5.0)
        .center_y()
        .radius(6.0)
        .hover(t.hover)
        .on_press(|s: &mut DesktopState| {
            if s.live_mode {
                s.agent_picker_open = !s.agent_picker_open;
                s.project_picker_open = false;
                s.host_picker_open = false;
                s.workdir_picker_open = false;
                s.branch_picker_open = false;
            } else {
                s.selected_agent_label = match s.selected_agent_label.as_str() {
                    "Fake Sage" => "Claude Sonnet".into(),
                    "Claude Sonnet" => "Codex".into(),
                    _ => "Fake Sage".into(),
                };
            }
        })
        .child(icon(&icons::BOT, 13.0).color(t.text_secondary))
        .child(
            text(state.selected_agent_label.clone())
                .font(t.ty_caption)
                .color(t.text_primary),
        )
        .child(icon(&icons::SHIELD, 13.0).color(shield_color))
        .child(icon(&icons::CHEVRON_DOWN, 11.0).color(t.text_muted));

    let agent_selector = if state.live_mode {
        let mut menu = Menu::new("composer-agent-menu")
            .trigger(chip_trigger)
            .placement(Placement::TopEnd)
            .gutter(6.0)
            .min_width(236.0)
            .open(state.agent_picker_open)
            .group_label("Agent 与模型");

        let options = state.composer_agent_options();
        if options.is_empty() {
            menu = menu.item(
                MenuItem::new("打开 Agent 设置…")
                    .icon(&icons::SETTINGS)
                    .on_select(|s: &mut DesktopState| {
                        s.agent_picker_open = false;
                        s.open_settings(crate::state::SettingsSection::Agents);
                    }),
            );
        } else {
            for inst in options {
                if inst.models.is_empty() {
                    let iid = inst.id.clone();
                    let active = state.selected_instance_id.as_deref() == Some(inst.id.as_str());
                    let badge = if active {
                        "✓"
                    } else if !inst.available {
                        "未安装"
                    } else {
                        ""
                    };
                    menu = menu.item(
                        MenuItem::new(inst.display_name.clone())
                            .icon(&icons::BOT)
                            .badge(badge)
                            .on_select(move |s: &mut DesktopState| {
                                s.select_composer_agent(&iid, None);
                            }),
                    );
                } else {
                    for model in &inst.models {
                        let iid = inst.id.clone();
                        let mid = model.id.clone();
                        let active = state.selected_instance_id.as_deref()
                            == Some(inst.id.as_str())
                            && state.selected_model_id.as_deref() == Some(model.id.as_str());
                        let badge = if active {
                            "✓"
                        } else if !inst.available {
                            "未安装"
                        } else {
                            ""
                        };
                        menu = menu.item(
                            MenuItem::new(format!(
                                "{} · {}",
                                inst.display_name, model.display_name
                            ))
                            .icon(&icons::BOT)
                            .badge(badge)
                            .on_select(move |s: &mut DesktopState| {
                                s.select_composer_agent(&iid, Some(mid.clone()));
                            }),
                        );
                    }
                }
            }
        }

        menu = menu.separator().group_label("权限策略");
        for mode in [
            PermissionMode::FullAccess,
            PermissionMode::AutoAcceptEdits,
            PermissionMode::ApprovalRequired,
            PermissionMode::Auto,
        ] {
            let active = state.selected_permission_mode == mode;
            menu = menu.item(
                MenuItem::new(permission_mode_label(mode))
                    .badge(if active { "✓" } else { "" })
                    .on_select(move |s: &mut DesktopState| {
                        s.selected_permission_mode = mode;
                        s.agent_picker_open = false;
                    }),
            );
        }

        menu = menu.separator().item(
            MenuItem::new("Plan 模式（先规划再执行）")
                .badge(if state.selected_plan_mode { "✓" } else { "" })
                .on_select(|s: &mut DesktopState| {
                    s.selected_plan_mode = !s.selected_plan_mode;
                    s.agent_picker_open = false;
                }),
        );

        menu.on_close(|s: &mut DesktopState| {
            s.agent_picker_open = false;
        })
        .build(&t.kit, layer)
    } else {
        chip_trigger
    };

    let action_btn = if state.is_active_thread_running() {
        el().key("composer-stop-btn")
            .role("button")
            .label("停止运行")
            .size(24.0, 24.0)
            .radius(12.0)
            .center()
            .fill(t.primary_bg)
            .on_press(|s: &mut DesktopState| s.interrupt_active_run())
            .child(el().size(8.0, 8.0).radius(2.0).fill(t.primary_fg))
    } else {
        el().key("composer-send-btn")
            .role("button")
            .label("发送")
            .size(24.0, 24.0)
            .radius(12.0)
            .center()
            .fill(t.primary_bg)
            .on_press(|s: &mut DesktopState| s.submit_composer())
            .child(icon(&icons::ARROW_UP, 13.0).color(t.primary_fg))
    };

    row()
        .gap(8.0)
        .center_y()
        .child(agent_selector)
        .child(action_btn)
}

fn mount_composer_popup(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let trigger = state.composer.active_trigger();
    let candidates = state.composer.filtered_candidates();
    let popup_open = trigger.is_some() && !candidates.is_empty() && !state.composer.is_composing();

    let popup_items: Vec<PopupItem> = candidates
        .iter()
        .map(|item| {
            PopupItem::new(item.id.clone(), item.label.clone())
                .description(item.description.clone())
        })
        .collect();

    PopupList::<DesktopState>::new("composer_popup", "composer_box")
        .anchored("composer_box", Side::Top, Align::Start, 6.0)
        .open(popup_open)
        .width(380.0)
        .max_height(200.0)
        .items(popup_items)
        .active(Some(state.composer.popup_active))
        .on_active(|s: &mut DesktopState, idx| {
            s.composer.popup_active = idx;
        })
        .on_choose(|s: &mut DesktopState, id, _tx| {
            s.composer.apply_candidate(id);
        })
        .on_close(|s: &mut DesktopState| {
            if let Some(trig) = s.composer.active_trigger() {
                s.composer.popup_dismissed_at = Some(trig.range.start);
            }
        })
        .build(&t.kit, layer);
}

fn mount_workdir_popover(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    if !state.workdir_picker_open {
        return;
    }

    let mut body = col()
        .key("draft-workdir-popover")
        .w(264.0)
        .padding(6.0)
        .gap(4.0);

    body = body.child(
        el().px(8.0)
            .py(4.0)
            .child(text("选择工作区").font(t.ty_small).color(t.text_muted)),
    );

    let root_selected = state.selected_worktree_id.is_none();
    let mut root_row = row()
        .key("workdir-opt-root")
        .role("button")
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(if root_selected {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| s.select_draft_worktree(None))
        .child(icon(&icons::FOLDER, 13.0).color(t.text_secondary))
        .child(
            text("项目文件夹")
                .font(if root_selected {
                    t.ty_ui_medium
                } else {
                    t.ty_ui
                })
                .color(t.text_primary)
                .grow(1.0),
        )
        .children(root_selected.then(|| icon(&icons::CHECK, 12.0).color(t.text_primary)));
    if !root_selected {
        root_row = root_row.hover(t.hover);
    }
    body = body.child(root_row);

    if let Some(pid) = state.selected_project_id.as_deref() {
        let wts = state
            .store
            .worktrees_for_project(&ProjectId(pid.to_owned()));
        if !wts.is_empty() {
            body = body.child(hairline(t.hairline).w_full()).child(
                el().px(8.0)
                    .py(4.0)
                    .child(text("Git Worktrees").font(t.ty_small).color(t.text_muted)),
            );
            let mut list = col().w_full().max_h(168.0).scroll(ScrollSpec {
                stick_bottom: false,
            });
            for wt in wts {
                let wid = wt.id.0.clone();
                let label = wt
                    .branch
                    .clone()
                    .unwrap_or_else(|| wt.path.rsplit('/').next().unwrap_or("worktree").to_owned());
                let selected = state.selected_worktree_id.as_deref() == Some(wt.id.0.as_str());
                let mut wt_row = row()
                    .key(format!("workdir-opt-{}", wt.id.0))
                    .role("button")
                    .w_full()
                    .px(8.0)
                    .py(6.0)
                    .gap(8.0)
                    .center_y()
                    .radius(6.0)
                    .fill(if selected {
                        t.selected
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press(move |s: &mut DesktopState| {
                        s.select_draft_worktree(Some(wid.clone()));
                    })
                    .child(icon(&icons::GIT_BRANCH, 13.0).color(t.text_secondary))
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(1.0)
                            .child(
                                text(label)
                                    .font(if selected { t.ty_ui_medium } else { t.ty_ui })
                                    .color(t.text_primary)
                                    .truncate(),
                            )
                            .child(
                                text(wt.path.clone())
                                    .font(t.ty_small)
                                    .color(t.text_muted)
                                    .truncate(),
                            ),
                    )
                    .children(selected.then(|| icon(&icons::CHECK, 12.0).color(t.text_primary)));
                if !selected {
                    wt_row = wt_row.hover(t.hover);
                }
                list = list.child(wt_row);
            }
            body = body.child(list);
        }
    }

    if state.workspace_is_git {
        body = body
            .child(hairline(t.hairline).w_full())
            .child(
                el().px(8.0).pt(4.0).child(
                    text("新建隔离 Worktree")
                        .font(t.ty_small)
                        .color(t.text_muted),
                ),
            )
            .child(
                row()
                    .w_full()
                    .px(4.0)
                    .pb(4.0)
                    .gap(6.0)
                    .center_y()
                    .child(
                        el().grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .radius(6.0)
                            .fill(t.field_bg)
                            .border(0.5, t.control_border)
                            .child(
                                TextInput::new(&state.new_worktree_edit)
                                    .plain()
                                    .label("Worktree 分支名")
                                    .placeholder("feat/my-task")
                                    .width(None)
                                    .on_edit(|s: &mut DesktopState| &mut s.new_worktree_edit)
                                    .on_submit(|s: &mut DesktopState, _tx| {
                                        let name = s.new_worktree_edit.text.clone();
                                        s.create_draft_worktree(&name);
                                    })
                                    .build(&t.kit),
                            ),
                    )
                    .child(
                        el().key("workdir-create-btn")
                            .role("button")
                            .h(26.0)
                            .px(9.0)
                            .radius(6.0)
                            .center()
                            .fill(t.primary_bg)
                            .on_press(|s: &mut DesktopState| {
                                let name = s.new_worktree_edit.text.clone();
                                s.create_draft_worktree(&name);
                            })
                            .child(text("创建").font(t.ty_small).color(t.primary_fg)),
                    ),
            );
    }

    layer.push(scrim("workdir-popover-scrim", |s: &mut DesktopState| {
        s.workdir_picker_open = false;
    }));
    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "trig-workdir",
        Placement::BottomStart,
        6.0,
    ));
}

fn mount_branch_popover(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    if !state.branch_picker_open {
        return;
    }

    let q = state.branch_search_edit.text.trim().to_lowercase();
    let filtered: Vec<&String> = state
        .workspace_branches
        .iter()
        .filter(|b| q.is_empty() || b.to_lowercase().contains(&q))
        .collect();

    let mut body = col()
        .key("draft-branch-popover")
        .w(264.0)
        .padding(6.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .px(8.0)
                .gap(6.0)
                .center_y()
                .radius(6.0)
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .child(icon(&icons::SEARCH, 12.0).color(t.text_muted))
                .child(
                    el().grow(1.0).shrink().min_w(0.0).child(
                        TextInput::new(&state.branch_search_edit)
                            .plain()
                            .label("搜索 Git 分支")
                            .placeholder("搜索分支…")
                            .width(None)
                            .on_edit(|s: &mut DesktopState| &mut s.branch_search_edit)
                            .build(&t.kit),
                    ),
                ),
        );

    let mut list = col().w_full().max_h(196.0).gap(1.0).scroll(ScrollSpec {
        stick_bottom: false,
    });
    if filtered.is_empty() {
        list = list.child(
            el().w_full().px(8.0).py(10.0).child(
                text("没有匹配的本地分支")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    } else {
        for branch in filtered {
            let b_name = branch.clone();
            let current = state.selected_branch == *branch;
            let mut b_row = row()
                .key(format!("branch-opt-{branch}"))
                .role("button")
                .w_full()
                .h(28.0)
                .px(8.0)
                .gap(7.0)
                .center_y()
                .radius(6.0)
                .fill(if current {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    if s.selected_branch == b_name {
                        s.branch_picker_open = false;
                    } else {
                        s.switch_or_create_draft_branch(&b_name, false);
                    }
                })
                .child(
                    el().size(12.0, 12.0)
                        .center()
                        .children(current.then(|| icon(&icons::CHECK, 11.0).color(t.text_primary))),
                )
                .child(
                    text(branch.clone())
                        .font(if current { t.ty_ui_medium } else { t.ty_ui })
                        .color(t.text_primary)
                        .truncate()
                        .grow(1.0),
                )
                .children(current.then(|| text("当前").font(t.ty_small).color(t.text_muted)));
            if !current {
                b_row = b_row.hover(t.hover);
            }
            list = list.child(b_row);
        }
    }
    body = body.child(list);

    body = body
        .child(hairline(t.hairline).w_full())
        .child(
            el().px(6.0)
                .child(text("新建分支并切换").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            row()
                .w_full()
                .px(2.0)
                .pb(2.0)
                .gap(6.0)
                .center_y()
                .child(
                    el().grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .radius(6.0)
                        .fill(t.field_bg)
                        .border(0.5, t.control_border)
                        .child(
                            TextInput::new(&state.new_branch_edit)
                                .plain()
                                .label("新分支名")
                                .placeholder("feature/new-branch")
                                .width(None)
                                .on_edit(|s: &mut DesktopState| &mut s.new_branch_edit)
                                .on_submit(|s: &mut DesktopState, _tx| {
                                    let name = s.new_branch_edit.text.clone();
                                    s.switch_or_create_draft_branch(&name, true);
                                })
                                .build(&t.kit),
                        ),
                )
                .child(
                    el().key("branch-create-btn")
                        .role("button")
                        .h(26.0)
                        .px(9.0)
                        .radius(6.0)
                        .center()
                        .fill(t.primary_bg)
                        .on_press(|s: &mut DesktopState| {
                            let name = s.new_branch_edit.text.clone();
                            s.switch_or_create_draft_branch(&name, true);
                        })
                        .child(text("创建").font(t.ty_small).color(t.primary_fg)),
                ),
        );

    layer.push(scrim("branch-popover-scrim", |s: &mut DesktopState| {
        s.branch_picker_open = false;
    }));
    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "trig-branch",
        Placement::BottomStart,
        6.0,
    ));
}

fn quiet_trigger(key: &'static str, lead: Option<El>, label: &str, t: &PigcodeTheme) -> El {
    row()
        .key(key)
        .role("button")
        .h(22.0)
        .px(5.0)
        .gap(4.0)
        .center_y()
        .radius(5.0)
        .hover(t.hover)
        .children(lead)
        .child(text(label).font(t.ty_caption).color(t.text_secondary))
        .child(icon(&icons::CHEVRON_DOWN, 10.0).color(t.text_muted))
}

fn quick_capsule(
    key: &'static str,
    glyph: &'static Icon,
    label: &'static str,
    prompt: &'static str,
    t: &PigcodeTheme,
) -> El {
    row()
        .key(key)
        .role("button")
        .h(28.0)
        .px(12.0)
        .gap(6.0)
        .center_y()
        .radius(14.0)
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .hover(t.hover)
        .press(t.selected)
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            s.composer.edit.replace_text(prompt);
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.composer.edit.focused = true;
            tx.focus("composer_input", false);
        })
        .child(icon(glyph, 13.0).color(t.text_secondary))
        .child(text(label).font(t.ty_caption).color(t.text_body))
}

fn trace_line(glyph: &'static Icon, label: &'static str, t: &PigcodeTheme) -> El {
    row()
        .gap(7.0)
        .center_y()
        .child(icon(glyph, 13.0).color(t.text_muted))
        .child(text(label).font(t.ty_ui).color(t.text_secondary))
}
