//! Home main column:
//! - New-thread empty state: cube logo, greeting, 2px hairline nested four-rounded-corner
//!   composer card (`r=18` outer gray tray + `r=16` inner white/content card with 2px side/bottom
//!   gap), and 4 quick-action outline capsules.
//! - Active-thread view: flat 36px header, transcript with user bubble, gray process lines,
//!   collapsible tool trace with vertical guide, compact single-line changes card, anchored
//!   approval card above the single-line capsule composer, and bottom collapsible PTY terminal drawer.

use chrono::Timelike;
use pigcode_protocol::{
    ApprovalDecision as ProtoApprovalDecision, DelegatedTaskStatus, PendingRequestKind,
    PendingRequestView, PlanStepStatus, ProjectId, QuestionItem, ThreadContextUsage,
    ThreadContextUsageSource,
};
use rune::{
    Anim, Color, Cursor, Drag, El, FileDialogOptions, Icon, LineCap, Phase, ScrollSpec, Shape,
    Spring, SurfaceFit, Transition, Tx, canvas, col, el, hairline, icon, row, text,
};
use rune_kit::{Placement, TextArea, TextInput, popover, scrim};

use crate::state::{
    ApprovalDecision, DesktopState, FloatingChatMode, HomeView, RunningSendMode, SplitterId,
    TERMINAL_DRAWER_DEFAULT_FRAC,
};
use crate::terminal_view::{TerminalSurfaceKeys, build_terminal_surface_with_keys};
use crate::ui::icons;
use crate::ui::model_picker::build_composer_agent_selector;
use crate::ui::settings::{instant_interactive, status_dot_label};
use crate::ui::settings_agents::{format_remaining_percent, format_reset_countdown};
use crate::ui::theme::{HostDotColor, PigcodeTheme};
use crate::ui::transcript::{
    TRANSCRIPT_DOCK_W, build_transcript_stage, display_agent_name, format_duration_compact_ms,
    render_styled_markdown, strip_subagent_brand_prefix,
};
use serde_json::Value;

/// Critically damped panel motion shared by the center column, composer dock, and terminal drawer
/// so collapse/expand frames remain strictly 1:1 synchronized.
pub const PANEL_SPRING: Spring = Spring::new(0.22, 0.0);

pub fn build_home_main(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let body = match &state.home_view {
        HomeView::NewThread => build_new_thread_view(state, t, layer),
        HomeView::Schedules => crate::ui::schedules::build_schedules_view(state, t, layer),
        HomeView::PendingThread(_) | HomeView::Thread(_) => {
            build_active_thread_view(state, t, layer)
        }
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
        .fill(t.pane_bg)
        .clip_rounded(0.0)
        .on_drop_hover(|s: &mut DesktopState, hovering, _tx| {
            s.set_composer_drop_hover(hovering);
        })
        .on_drop_files(|s: &mut DesktopState, paths, tx| {
            let was_expanded = s.composer.is_expanded(false);
            s.attach_dropped_files(paths);
            if s.composer.is_expanded(false) != was_expanded {
                tx.focus_when_shown("composer_input", false);
            }
        })
        .on_layout(|s: &mut DesktopState, rect| {
            if rect[2] > 120.0 {
                s.main_col_width = rect[2];
            }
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
    let available_h = state.main_col_height
        - 36.0
        - if state.terminal_drawer_open {
            (state.main_col_height * state.terminal_drawer_frac).max(96.0) + 1.0
        } else {
            0.0
        };
    let compact = available_h < 360.0;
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

    // Top quiet 28px trigger strip inside the outer gray frame (RFC 04 U6: zero vertical divider
    // pipes; custom popovers with clean checkmarks & zero `<kbd>` keycap badges, matching Electron
    // `NewThreadView` + `ProjectMenu` + `HostPickerMenu` + `ProjectWorktreeMenu` + `BranchPicker`).
    let project_trigger_el = quiet_trigger(
        "trig-project",
        Some(
            icon(&icons::FOLDER, 13.0).color(if state.project_picker_open {
                t.text_primary
            } else {
                t.text_muted
            }),
        ),
        if has_project {
            &state.selected_project_name
        } else {
            "选择项目"
        },
        state.project_picker_open,
        t,
    )
    .on_press(|s: &mut DesktopState| {
        s.project_picker_open = !s.project_picker_open;
        s.host_picker_open = false;
        s.workdir_picker_open = false;
        s.branch_picker_open = false;
        s.agent_picker_open = false;
        s.composer_attach_menu_open = false;
    });
    mount_project_popover(state, t, layer);

    let active_host_meta = state.host_meta(&state.selected_host_id);
    let active_host_dot = active_host_meta.map_or(HostDotColor::Blue, |h| h.dot);
    let active_host_icon = if active_host_meta.is_none_or(|h| h.is_local) {
        &icons::LAPTOP
    } else {
        &icons::HOST_NODE
    };

    // Interactive Host picker matching Electron `HostPickerMenu` (`[icon] [dot] [name] [v]`).
    let host_trigger_el = quiet_trigger(
        "trig-host",
        Some(
            row()
                .gap(5.0)
                .center_y()
                .child(
                    icon(active_host_icon, 13.0).color(if state.host_picker_open {
                        t.text_primary
                    } else {
                        t.text_muted
                    }),
                )
                .child(
                    el().size(6.0, 6.0)
                        .radius(3.0)
                        .fill(active_host_dot.color(t.dark)),
                ),
        ),
        &state.selected_host_name,
        state.host_picker_open,
        t,
    )
    .on_press(|s: &mut DesktopState| {
        s.host_picker_open = !s.host_picker_open;
        s.project_picker_open = false;
        s.workdir_picker_open = false;
        s.branch_picker_open = false;
        s.agent_picker_open = false;
        s.composer_attach_menu_open = false;
    });
    mount_host_popover(state, t, layer);

    let mut trigger_strip = row()
        .key("new-thread-triggers")
        .w_full()
        .min_w(0.0)
        .h(28.0)
        .px(8.0)
        .gap(4.0)
        .center_y()
        .scroll_x()
        .scroll_edge_fade(12.0)
        .child(project_trigger_el);

    if !state.hosts.is_empty() {
        trigger_strip = trigger_strip.child(host_trigger_el);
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
            Some(
                icon(&icons::FOLDER, 12.5).color(if state.workdir_picker_open {
                    t.text_primary
                } else {
                    t.text_muted
                }),
            ),
            &workdir_label,
            state.workdir_picker_open,
            t,
        )
        .on_press(|s: &mut DesktopState| {
            let next = !s.workdir_picker_open;
            s.workdir_picker_open = next;
            s.project_picker_open = false;
            s.host_picker_open = false;
            s.branch_picker_open = false;
            s.agent_picker_open = false;
            s.composer_attach_menu_open = false;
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

        trigger_strip = trigger_strip.child(workdir_trigger_el);

        if state.workspace_is_git && !state.selected_branch.is_empty() {
            let branch_trigger_el = quiet_trigger(
                "trig-branch",
                Some(
                    icon(&icons::GIT_BRANCH, 13.0).color(if state.branch_picker_open {
                        t.text_primary
                    } else {
                        t.text_muted
                    }),
                ),
                &state.selected_branch,
                state.branch_picker_open,
                t,
            )
            .on_press(|s: &mut DesktopState| {
                let next = !s.branch_picker_open;
                s.branch_picker_open = next;
                s.project_picker_open = false;
                s.host_picker_open = false;
                s.workdir_picker_open = false;
                s.agent_picker_open = false;
                s.composer_attach_menu_open = false;
                if next {
                    s.branch_search_edit.replace_text("");
                    s.refresh_draft_git();
                }
            });

            mount_branch_popover(state, t, layer);

            trigger_strip = trigger_strip.child(branch_trigger_el);
        }
    }

    mount_composer_popup(state, t, "new-thread-composer-frame", layer);

    let editor = TextArea::new(&state.composer.edit)
        .plain()
        .label("新会话输入框")
        .placeholder(if start::setup_needed(state) {
            if state.projects.is_empty() {
                "先写下任务，添加项目后即可继续"
            } else {
                "先写下任务，选择项目后即可继续"
            }
        } else if state.main_col_width < 410.0 || t.ty_ui.size > 16.0 {
            "输入任务，@ 文件，/ 命令，$ 技能"
        } else {
            "输入任务，@ 引用文件，/ 命令，$ 技能与 MCP"
        })
        .auto_grow(2, 6)
        .width(None)
        .pill_style(composer_pill_style(t))
        .on_edit(|s: &mut DesktopState| &mut s.composer.edit)
        .on_key(|s: &mut DesktopState, ev, tx| s.handle_composer_key_tx(ev, tx))
        .on_change(|s: &mut DesktopState, _tx| s.sync_composer_after_change())
        .on_input_paste(|s: &mut DesktopState, content, _tx| s.handle_composer_paste(content))
        .build(&t.kit)
        .key("composer_input");

    let card_footer = build_composer_controls(state, t, layer);
    let skills_strip = build_composer_skills_strip(state, t);
    let attach_strip = build_composer_attachments_strip(state, t);
    let drop_hover = state.composer.image_drop_hover;

    // Inner independent white/content card: ALL FOUR corners rounded (16px), subtle hairline
    // highlight only while dragging image files over the drop zone.
    let mut inner_card = col()
        .key("composer_box")
        .w_full()
        .radius(16.0)
        .fill(t.composer_bg)
        .px(12.0)
        .pt(8.0)
        .pb(10.0)
        .gap(8.0);
    if drop_hover {
        inner_card = inner_card.border(1.0, t.focus_border);
    }
    if let Some(strip) = skills_strip {
        inner_card = inner_card.child(strip);
    }
    if let Some(strip) = attach_strip {
        inner_card = inner_card.child(strip);
    }
    if drop_hover {
        inner_card = inner_card.child(build_composer_drop_hint(t));
    }
    inner_card = inner_card.child(editor).child(card_footer);

    // Outer gray frame (r=18): 2px soft gray tray margin around the inner card, ZERO outer border.
    // Uses `w_full().max_w(680.0).min_w(0.0)` unless "页面全宽显示" is enabled.
    let mut outer_frame = col()
        .key("new-thread-composer-frame")
        .w_full()
        .min_w(0.0)
        .radius(18.0)
        .fill(t.composer_tray_bg)
        .px(2.0)
        .pb(2.0)
        .pt(0.0)
        .on_layout(|s: &mut DesktopState, rect| {
            if rect[2] > 120.0 && (s.composer.last_new_thread_frame_width - rect[2]).abs() > 0.25 {
                s.composer.last_new_thread_frame_width = rect[2];
            }
        })
        .child(trigger_strip)
        .child(inner_card);
    if !state.appearance.full_width_page {
        outer_frame = outer_frame.max_w(680.0);
    }

    let quick_pills = start::shortcuts(state, t);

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
        .min_w(0.0)
        .min_h(available_h.max(0.0))
        .px(if state.main_col_width < 420.0 {
            16.0
        } else {
            24.0
        })
        .py(12.0)
        .justify_center()
        .items_center()
        .gap(if compact { 10.0 } else { 16.0 });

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
                .child(text("本机主机未就绪").font(t.ty_ui_medium).color(t.danger))
                .child(
                    text(err.clone())
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .wrap(),
                ),
        );
    }

    if !compact {
        stage = stage.child(logo);
    }
    if available_h > 300.0 {
        stage = stage.child(greeting);
    }
    if let Some(hint) = start::agent_hint(state, t) {
        stage = stage.child(hint);
    } else if !compact {
        stage = stage.child(el().h(6.0));
    }
    if let Some(mut fallback_banner) = build_draft_fallback_banner(state, t) {
        if !state.appearance.full_width_page {
            fallback_banner = fallback_banner.max_w(680.0);
        }
        stage = stage.child(fallback_banner);
    }
    if let Some(mut quota_banner) = build_composer_quota_banner(state, t) {
        if !state.appearance.full_width_page {
            quota_banner = quota_banner.max_w(680.0);
        }
        stage = stage.child(quota_banner);
    }
    if let Some(mut cap_bar) = draft_action_bar(state, t) {
        if !state.appearance.full_width_page {
            cap_bar = cap_bar.max_w(680.0);
        }
        stage = stage.child(cap_bar);
    }
    stage = stage.child(outer_frame).child(quick_pills);

    col()
        .key("new-thread-canvas")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .clip_rounded(0.0)
        .child(top_bar)
        .child(
            col()
                .key("new-thread-scroll")
                .w_full()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(stage),
        )
}

/// Center panel layout controls matching legacy Electron `PanelLayoutControls(maximizable = false)`:
/// always renders the bottom terminal toggle, and renders the right workbench toggle ONLY when
/// the right workbench is closed (when open, it moves to the trailing edge of the workbench bar).
pub(crate) fn build_main_layout_controls(state: &DesktopState, t: &PigcodeTheme) -> El {
    let term_open = state.terminal_drawer_open;
    let mut term_btn = el()
        .key("panel-terminal-toggle")
        .role("button")
        .label("切换底部终端")
        .help(if cfg!(target_os = "macos") {
            "切换终端 ⌘J"
        } else {
            "切换终端 Ctrl+J"
        })
        .cursor(t.interactive_cursor())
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
        .child(icon(&icons::PANEL_BOTTOM, 16.0).color(if term_open {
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
            .help("打开右侧工作台")
            .cursor(t.interactive_cursor())
            .size(26.0, 26.0)
            .radius(6.0)
            .center()
            .fill(Color::TRANSPARENT)
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| {
                s.toggle_workbench();
            })
            .child(icon(&icons::PANEL_RIGHT, 16.0).color(t.text_secondary));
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

    // Main conversation multi-tab strip (`thread-header`):
    // Left: scrollable tab strip holding `thread-tab-main` + closable subagent tabs belonging to
    // the current parent thread (+ optional `子代理目录` tab); Right: `ThreadDetailsToggle` +
    // bottom terminal / right workbench controls.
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
        .cursor(t.interactive_cursor())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .fill(if main_tab_active {
            t.surface_active
        } else {
            Color::TRANSPARENT
        })
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            tx.instant();
            s.active_thread_tab = "main".into();
        })
        .child(
            text(title)
                .font(t.ty_ui)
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

    let mut tab_list = row()
        .key("thread-tab-list")
        .h_full()
        .gap(4.0)
        .center_y()
        .child(main_tab);

    // Collect delegated + explicitly opened subagent tabs scoped strictly to this parent thread.
    struct HeaderSubagentTab {
        cid: String,
        title: String,
        raw_agent: String,
        inst_id: Option<String>,
        status_dot: Option<Color>,
    }
    let mut seen_subagent_cids: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let mut subagent_tabs: Vec<HeaderSubagentTab> = Vec::new();
    if let Some(parent_tid) = active_thread.map(|th| th.id.as_str()) {
        for task in state.delegated_tasks_for_thread(parent_tid) {
            let cid = task.child_thread_id.0.clone();
            if state.dismissed_thread_subagent_tabs.contains(&cid)
                || !seen_subagent_cids.insert(cid.clone())
            {
                continue;
            }
            let summary = state.store.thread(&pigcode_protocol::ThreadId(cid.clone()));
            let raw_title = if task.title.trim().is_empty() {
                summary
                    .map(|s| s.title.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("子代理")
            } else {
                task.title.as_str()
            };
            let clean_title = strip_subagent_brand_prefix(raw_title).to_owned();
            let status_dot = match (task.pending_kind, summary.map(|s| s.status), task.status) {
                (Some(_), _, _)
                | (_, Some(pigcode_protocol::ThreadStatus::WaitingApproval), _)
                | (_, _, DelegatedTaskStatus::Waiting) => Some(t.warning),
                (
                    _,
                    Some(
                        pigcode_protocol::ThreadStatus::Running
                        | pigcode_protocol::ThreadStatus::Queued,
                    ),
                    _,
                )
                | (
                    _,
                    _,
                    DelegatedTaskStatus::Queued
                    | DelegatedTaskStatus::Starting
                    | DelegatedTaskStatus::Running,
                ) => Some(t.success),
                (_, Some(pigcode_protocol::ThreadStatus::Failed), _)
                | (_, _, DelegatedTaskStatus::Failed) => Some(t.danger),
                _ => None,
            };
            subagent_tabs.push(HeaderSubagentTab {
                cid,
                title: clean_title,
                raw_agent: task.target_agent_id.clone(),
                inst_id: task.target_instance_id.clone(),
                status_dot,
            });
        }

        if let Some(pinned) = state.pinned_thread_subagent_tabs.get(parent_tid) {
            for (cid, hint_title) in pinned {
                if state.dismissed_thread_subagent_tabs.contains(cid)
                    || !seen_subagent_cids.insert(cid.clone())
                {
                    continue;
                }
                let summary = state.store.thread(&pigcode_protocol::ThreadId(cid.clone()));
                let raw_agent = summary
                    .map(|s| s.default_agent_id.clone())
                    .unwrap_or_else(|| "agent".into());
                let inst_id = summary.and_then(|s| s.default_instance_id.clone());
                let clean_title = if hint_title.trim().is_empty() {
                    summary
                        .map(|s| strip_subagent_brand_prefix(&s.title).to_owned())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "子代理".into())
                } else {
                    strip_subagent_brand_prefix(hint_title).to_owned()
                };
                let status_dot = match summary.map(|s| s.status) {
                    Some(pigcode_protocol::ThreadStatus::WaitingApproval) => Some(t.warning),
                    Some(
                        pigcode_protocol::ThreadStatus::Running
                        | pigcode_protocol::ThreadStatus::Queued,
                    ) => Some(t.success),
                    Some(pigcode_protocol::ThreadStatus::Failed) => Some(t.danger),
                    _ => None,
                };
                subagent_tabs.push(HeaderSubagentTab {
                    cid: cid.clone(),
                    title: clean_title,
                    raw_agent,
                    inst_id,
                    status_dot,
                });
            }
        }
    }

    for HeaderSubagentTab {
        cid,
        title: clean_title,
        raw_agent,
        inst_id,
        status_dot,
    } in subagent_tabs
    {
        let tab_id = format!("subagent:{cid}");
        let active = state.active_thread_tab == tab_id;
        let open_cid = cid.clone();
        let open_title = clean_title.clone();
        let close_cid = cid.clone();
        let mid_cid = cid.clone();
        let agent_label = display_agent_name(&raw_agent);

        let mut close_btn = el()
            .key(format!("thread-tab-close-subagent-{cid}"))
            .role("button")
            .label(format!("关闭 {clean_title}"))
            .size(16.0, 16.0)
            .radius(4.0)
            .center()
            .cursor(t.interactive_cursor())
            .hover(t.hover)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                tx.instant();
                s.close_thread_subagent_tab(&close_cid);
            })
            .child(icon(&icons::CLOSE, 9.5).color(t.text_muted));
        if !active {
            close_btn = close_btn.group_opacity(0.0, 1.0);
        }

        let mut sub_tab = row()
            .key(format!("thread-tab-subagent-{cid}"))
            .role("tab")
            .h(26.0)
            .min_w(64.0)
            .max_w(176.0)
            .pl(8.0)
            .pr(4.0)
            .gap(5.0)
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
                s.open_subagent_tab(&open_cid, Some(&open_title));
            })
            .on_middle_press(move |s: &mut DesktopState, tx: &mut Tx| {
                tx.instant();
                s.close_thread_subagent_tab(&mid_cid);
            })
            .child(icons::agent_brand_icon(
                &raw_agent,
                inst_id.as_deref(),
                agent_label,
                13.0,
                t,
            ))
            .child(
                text(clean_title)
                    .font(t.ty_ui)
                    .color(if active {
                        t.text_primary
                    } else {
                        t.text_secondary
                    })
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            );
        if let Some(dot) = status_dot {
            sub_tab = sub_tab.child(el().size(6.0, 6.0).radius(3.0).fill(dot).a11y_hidden());
        }
        sub_tab = sub_tab.child(close_btn);
        if !active {
            sub_tab = sub_tab.hover(t.hover).press(t.selected);
        }
        tab_list = tab_list.child(sub_tab);
    }

    let show_dir_tab = state.active_thread_tab == "subagent-directory"
        || active_thread.is_some_and(|th| state.thread_subagent_directory_open.contains(&th.id));
    if show_dir_tab {
        let dir_active = state.active_thread_tab == "subagent-directory";
        let mut dir_close = el()
            .key("thread-tab-close-subagent-directory")
            .role("button")
            .label("关闭 子代理目录")
            .size(16.0, 16.0)
            .radius(4.0)
            .center()
            .cursor(t.interactive_cursor())
            .hover(t.hover)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                tx.instant();
                s.close_subagent_directory_tab();
            })
            .child(icon(&icons::CLOSE, 9.5).color(t.text_muted));
        if !dir_active {
            dir_close = dir_close.group_opacity(0.0, 1.0);
        }
        let mut dir_tab = row()
            .key("thread-tab-subagent-directory")
            .role("tab")
            .h(26.0)
            .pl(8.0)
            .pr(4.0)
            .gap(5.0)
            .center_y()
            .radius(6.0)
            .cursor(t.interactive_cursor())
            .hover_group_pointer()
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .fill(if dir_active {
                t.surface_active
            } else {
                Color::TRANSPARENT
            })
            .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                tx.instant();
                s.open_subagent_directory_tab();
            })
            .on_middle_press(|s: &mut DesktopState, tx: &mut Tx| {
                tx.instant();
                s.close_subagent_directory_tab();
            })
            .child(icon(&icons::FORK, 12.5).color(if dir_active {
                t.text_primary
            } else {
                t.text_secondary
            }))
            .child(text("子代理目录").font(t.ty_ui).color(if dir_active {
                t.text_primary
            } else {
                t.text_secondary
            }))
            .child(dir_close);
        if !dir_active {
            dir_tab = dir_tab.hover(t.hover).press(t.selected);
        }
        tab_list = tab_list.child(dir_tab);
    }

    let tab_strip = row()
        .key("thread-tab-strip")
        .shrink()
        .min_w(0.0)
        .h_full()
        .center_y()
        .scroll_x()
        .scroll_edge_fade(12.0)
        .child(tab_list);

    let can_dock_details = state.can_dock_thread_details();
    let details_visible = state.is_thread_details_visible();
    let (plan_done, plan_total) = details_plan_progress(state);
    let show_plan_pill = !details_visible && plan_total > 0 && plan_done < plan_total;
    let worktree_badge = active_thread.and_then(|th| {
        if th.worktree_id.is_some() {
            th.worktree_branch
                .clone()
                .or_else(|| Some("Worktree".into()))
        } else {
            None
        }
    });

    let mut details_toggle = if show_plan_pill {
        row()
            .key("thread-details-toggle")
            .role("button")
            .label("会话详情")
            .help("会话详情")
            .h(26.0)
            .px(7.0)
            .gap(5.0)
            .center_y()
            .radius(6.0)
            .cursor(t.interactive_cursor())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .fill(Color::TRANSPARENT)
            .on_press(|s: &mut DesktopState| {
                s.toggle_thread_details();
            })
            .child(icon(&icons::DETAILS_CARD, 14.5).color(t.text_secondary))
            .child(
                text(format!("{plan_done}/{plan_total}"))
                    .font(t.ty_small)
                    .color(t.text_muted),
            )
    } else {
        el().key("thread-details-toggle")
            .role("button")
            .label("会话详情")
            .help("会话详情")
            .size(26.0, 26.0)
            .radius(6.0)
            .center()
            .cursor(t.interactive_cursor())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .fill(if details_visible {
                t.surface_active
            } else {
                Color::TRANSPARENT
            })
            .on_press(|s: &mut DesktopState| {
                s.toggle_thread_details();
            })
            .child(icon(&icons::DETAILS_CARD, 14.5).color(if details_visible {
                t.text_primary
            } else {
                t.text_secondary
            }))
    };
    if !details_visible {
        details_toggle = details_toggle.hover(t.hover).press(t.selected);
    }

    let docked_details_panel = if details_visible {
        let details_body = build_thread_details_body(
            state,
            project_name,
            host_name,
            project_root,
            worktree_badge.as_deref(),
            t,
        );
        if can_dock_details {
            Some(
                col()
                    .key("thread-details-docked")
                    .w(288.0)
                    .h_full()
                    .min_h(0.0)
                    .pr(12.0)
                    .pt(8.0)
                    .pb(12.0)
                    .child(
                        col()
                            .w(276.0)
                            .shrink()
                            .min_h(0.0)
                            .radius(12.0)
                            .fill(t.elevated_bg)
                            .border(0.5, t.hairline)
                            .clip_rounded(12.0)
                            .scroll(ScrollSpec {
                                stick_bottom: false,
                            })
                            .child(details_body),
                    ),
            )
        } else {
            layer.push(
                scrim::<DesktopState>("thread-details-scrim", |s| {
                    s.thread_details_popover_open = false;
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
            None
        }
    } else {
        None
    };

    let header = row()
        .key("thread-header")
        .w_full()
        .h(36.0)
        .px(12.0)
        .gap(4.0)
        .center_y()
        .child(tab_strip)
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
                            .cursor(t.interactive_cursor())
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

    let transcript = build_transcript_stage(state, t, layer);

    let (dock_inner, pending) = if let Some(host) = &offline_host {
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
                    .cursor(t.interactive_cursor())
                    .fill(t.content_bg)
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(move |s: &mut DesktopState| {
                        s.reconnect_remote_host(&hid);
                    })
                    .child(text("立即重试").font(t.ty_small).color(t.text_primary)),
            );

        let mut inner = col().w_full().min_w(0.0).gap(10.0).child(readonly_capsule);
        if !state.appearance.full_width_page {
            inner = inner.max_w(TRANSCRIPT_DOCK_W);
        }
        (inner, false)
    } else {
        // Anchored approval or question card above the composer (matches `approval-card.tsx`:
        // shown only while pending so completed turns finish cleanly right above the composer).
        let pending_card = if state.live_mode {
            state
                .active_timeline()
                .and_then(|tl| tl.first_pending_request())
                .map(|req| build_live_pending_request_card(req, state, t))
                .or_else(|| {
                    state
                        .active_thread_subagent_pending_request()
                        .map(|(task, req)| build_main_subagent_pending_card(task, req, t))
                })
        } else if let Some((task, req)) = state.active_thread_subagent_pending_request() {
            Some(build_main_subagent_pending_card(task, req, t))
        } else if state.approval_decision == ApprovalDecision::Pending {
            Some(build_approval_card(state, t))
        } else {
            None
        };

        // Active-thread composer matching `pigcode/pigcode-electron` (`composer.tsx` +
        // `composer-layout.ts` + `composer-input.css`): starts compact on wide single-line empty
        // input and expands smoothly (sticky until cleared, or when split-pane width is narrow)
        // into the 2-row card with the editor above and internal action bar (`+`, Agent/Model,
        // Send/Stop) below inside the same `r=20` card.
        mount_composer_popup(state, t, "composer_box", layer);
        let drop_hover = state.composer.image_drop_hover;
        let expanded = state.composer.is_expanded(false) || drop_hover;
        let composer_placeholder = if state.is_active_thread_running() {
            match state.settings.running_send_mode {
                RunningSendMode::Queue => "接着说…（Enter 排队，⌘↩ 立即插话）",
                RunningSendMode::Steer => "接着说…（Enter 立即插话，⌘↩ 排队）",
            }
        } else {
            "接着说…"
        };
        let editor = TextArea::new(&state.composer.edit)
            .plain()
            .label("会话输入框")
            .placeholder(composer_placeholder)
            .auto_grow(1, 6)
            .width(None)
            .pill_style(composer_pill_style(t))
            .on_edit(|s: &mut DesktopState| &mut s.composer.edit)
            .on_key(|s: &mut DesktopState, ev, tx| {
                let was_expanded = s.composer.is_expanded(false);
                let handled = s.handle_composer_key_tx(ev, tx);
                if s.composer.is_expanded(false) != was_expanded {
                    tx.focus_when_shown("composer_input", false);
                }
                handled
            })
            .on_change(|s: &mut DesktopState, tx| {
                let was_expanded = s.composer.is_expanded(false);
                s.sync_composer_after_change();
                if s.composer.is_expanded(false) != was_expanded {
                    tx.focus_when_shown("composer_input", false);
                }
            })
            .on_input_paste(|s: &mut DesktopState, content, tx| {
                let was_expanded = s.composer.is_expanded(false);
                let consumed = s.handle_composer_paste(content);
                if consumed && s.composer.is_expanded(false) != was_expanded {
                    tx.focus_when_shown("composer_input", false);
                }
                consumed
            })
            .build(&t.kit)
            .key("composer_input");

        let attach_btn = build_composer_attach_trigger("composer-attach-btn", state, t);
        mount_composer_attach_menu(state, t, "composer-attach-btn", layer);
        let cua_entry_btn =
            build_composer_cua_entry_btn("composer-cua-entry-btn", !expanded, state, t);

        let skills_strip = build_composer_skills_strip(state, t);
        let attach_strip = build_composer_attachments_strip(state, t);
        let right_cluster = build_agent_and_send_cluster(state, t, layer);
        let box_border_w = if drop_hover { 1.0 } else { 0.5 };
        let box_border_col = if drop_hover {
            t.focus_border
        } else {
            t.control_border
        };

        let composer_card = if expanded {
            let mut bottom_bar = row()
                .key("composer-bottom-bar")
                .w_full()
                .center_y()
                .gap(6.0)
                .child(attach_btn);
            if let Some(cua_btn) = cua_entry_btn {
                bottom_bar = bottom_bar.child(cua_btn);
            }
            let bottom_bar = bottom_bar.child(el().grow(1.0)).child(right_cluster);

            let mut card = col()
                .key("composer_box")
                .w_full()
                .px(12.0)
                .pt(10.0)
                .pb(8.0)
                .gap(8.0)
                .radius(20.0)
                .fill(t.composer_bg)
                .border(box_border_w, box_border_col)
                .on_layout(|s: &mut DesktopState, rect| {
                    if rect[2] > 120.0 {
                        s.composer.last_box_width = rect[2];
                        s.composer.box_width_measured = true;
                    }
                });
            if let Some(strip) = skills_strip {
                card = card.child(strip);
            }
            if let Some(strip) = attach_strip {
                card = card.child(strip);
            }
            if drop_hover {
                card = card.child(build_composer_drop_hint(t));
            }
            card.child(
                el().w_full()
                    .min_w(0.0)
                    .on_layout(|s: &mut DesktopState, rect| {
                        s.composer.observe_editor_height(rect[3], 22.0);
                    })
                    .child(editor),
            )
            .child(bottom_bar)
        } else {
            let mut collapsed_row = row()
                .key("composer_box")
                .w_full()
                .min_h(42.0)
                .px(10.0)
                .py(8.0)
                .gap(6.0)
                .center_y()
                .radius(20.0)
                .fill(t.composer_bg)
                .border(box_border_w, box_border_col)
                .on_layout(|s: &mut DesktopState, rect| {
                    if rect[2] > 120.0 {
                        s.composer.last_box_width = rect[2];
                        s.composer.box_width_measured = true;
                    }
                })
                .child(attach_btn);
            if let Some(cua_btn) = cua_entry_btn {
                collapsed_row = collapsed_row.child(cua_btn);
            }
            collapsed_row
                .child(
                    el().grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .on_layout(|s: &mut DesktopState, rect| {
                            s.composer.observe_editor_height(rect[3], 22.0);
                        })
                        .child(editor),
                )
                .child(right_cluster)
        };

        let sticky_plan_bar = build_sticky_plan_progress_bar(state, t);
        let plan_execute_bar = build_plan_execute_bar(state, t);
        let subagent_capsule = build_composer_subagent_capsule(state, t, layer);
        let follow_up_queue = build_composer_follow_up_queue_strip(state, t);
        let quota_banner = build_composer_quota_banner(state, t);
        let capability_enable_bar = draft_action_bar(state, t);
        let pending = pending_card.is_some();
        let mut inner = col()
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .children(pending_card)
            .children(sticky_plan_bar)
            .children(plan_execute_bar)
            .children(subagent_capsule)
            .children(follow_up_queue)
            .children(quota_banner)
            .children(capability_enable_bar)
            .child(composer_card);
        if !state.appearance.full_width_page {
            inner = inner.max_w(TRANSCRIPT_DOCK_W);
        }
        (inner, pending)
    };

    let bottom_dock = col()
        .key("thread-composer-dock")
        .w_full()
        .px(24.0)
        .pt(8.0)
        .pb(12.0)
        .items_center()
        .on_layout(|s: &mut DesktopState, rect| {
            if rect[3] > 20.0 {
                s.composer_dock_height = rect[3];
            }
        })
        .child(dock_inner);
    // Both the terminal and a long approval can be open. Let the user read
    // the entire request and still reach the composer at the bottom.
    let bottom_dock = if pending {
        bottom_dock
            .max_h(state.conversation_col_size[1])
            .scroll(ScrollSpec { stick_bottom: true })
    } else {
        bottom_dock
    };

    let conversation_col = col()
        .key("thread-conversation-col")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .on_layout(|s: &mut DesktopState, rect| {
            if rect[2] > 100.0 && rect[3] > 100.0 {
                s.conversation_col_size = [rect[2], rect[3]];
            }
        })
        .child(transcript)
        .child(bottom_dock);

    let active_tab_col = if state.active_thread_tab == "subagent-directory" {
        crate::ui::workbench::build_subagent_directory_tab_body(state, t)
    } else if let Some(cid) = state.active_thread_tab.strip_prefix("subagent:") {
        crate::ui::workbench::build_subagent_tab_body(cid, state, t, layer)
    } else {
        conversation_col
    };

    let body_content = if let Some(docked) = docked_details_panel {
        row()
            .key("thread-body-split")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .child(active_tab_col)
            .child(docked)
    } else {
        active_tab_col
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
        .child(body_content)
}

/// Builds the 7-anchor draggable Floating Conversation Host overlaid on top of
/// Side Pane Full View (`⇧⌘F`) when viewing a preview tab (`FullViewSurface::SidePane`).
///
/// Shares the single `state.composer` (`"composer_input"`) and active thread timeline so users
/// can send prompts, review replies, approve requests, and inspect the transcript without leaving
/// 100% full-width Browser / Files / Diff / Terminal previews.
pub fn build_full_view_floating_chat(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let fv = &state.workbench.full_view_chat;
    let pos = fv.resolved_position();
    let cursor = t.interactive_cursor();
    let is_running = state.is_active_thread_running();
    let has_pending = if state.live_mode {
        state
            .active_timeline()
            .and_then(|tl| tl.first_pending_request())
            .is_some()
    } else {
        state.approval_decision == ApprovalDecision::Pending
    };

    if fv.floating_mode == FloatingChatMode::Minimized {
        let dot_color = if has_pending {
            Some(t.warning)
        } else if is_running {
            Some(t.primary_bg)
        } else {
            None
        };
        let drag_cursor = if fv.drag_pos.is_some() {
            Cursor::Grabbing
        } else {
            Cursor::Grab
        };
        let mut orb = el()
            .key("wb-floating-chat-minimized")
            .role("button")
            .label("恢复浮动对话窗")
            .help("点击恢复对话，拖动停靠 7 锚点")
            .absolute(pos[0], pos[1])
            .size(48.0, 48.0)
            .radius(24.0)
            .center()
            .fill(t.elevated_bg)
            .border(1.0, t.control_border)
            .box_shadow(t.overlay_shadow_key)
            .cursor(drag_cursor)
            .hover(t.hover)
            .press(t.selected)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_drag(|s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
                let is_click = s.workbench.full_view_chat.handle_drag(d.dx, d.dy, d.phase);
                if is_click {
                    s.set_full_view_floating_mode(FloatingChatMode::Collapsed, Some(tx));
                } else {
                    tx.instant();
                }
            })
            .child(icon(&icons::MESSAGE_SQUARE, 18.0).color(t.text_primary));
        if let Some(color) = dot_color {
            orb = orb.child(
                el().absolute(33.0, 7.0)
                    .size(8.0, 8.0)
                    .radius(4.0)
                    .fill(color)
                    .border(1.0, t.elevated_bg)
                    .a11y_hidden(),
            );
        }
        return orb;
    }

    let width = fv.floating_width();
    let title = state
        .active_thread()
        .map(|th| th.title.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("新会话");

    let pending_card = if state.live_mode {
        state
            .active_timeline()
            .and_then(|tl| tl.first_pending_request())
            .map(|req| build_live_pending_request_card(req, state, t))
            .or_else(|| {
                state
                    .active_thread_subagent_pending_request()
                    .map(|(task, req)| build_main_subagent_pending_card(task, req, t))
            })
    } else if let Some((task, req)) = state.active_thread_subagent_pending_request() {
        Some(build_main_subagent_pending_card(task, req, t))
    } else if state.approval_decision == ApprovalDecision::Pending
        && !matches!(state.home_view, HomeView::NewThread | HomeView::Schedules)
    {
        Some(build_approval_card(state, t))
    } else {
        None
    };

    let composer_card = build_floating_composer_card(state, t, layer);
    let drag_cursor = if fv.drag_pos.is_some() {
        Cursor::Grabbing
    } else {
        Cursor::Grab
    };

    mount_full_view_chat_menu(state, t, layer);

    let icon_ctrl = |key: &'static str,
                     label: &'static str,
                     glyph: &'static Icon,
                     on_click: fn(&mut DesktopState, &mut Tx)| {
        el().key(key)
            .role("button")
            .label(label)
            .help(label)
            .size(22.0, 22.0)
            .radius(5.0)
            .center()
            .cursor(cursor)
            .hover(t.hover)
            .press(t.selected)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press_tx(on_click)
            .child(icon(glyph, 12.5).color(t.text_secondary))
    };

    let mut grip_btn = el()
        .key("wb-floating-chat-grip")
        .role("button")
        .label("拖动或打开菜单")
        .help("拖动停靠到 7 锚点，点击打开菜单")
        .size(22.0, 22.0)
        .radius(5.0)
        .center()
        .cursor(drag_cursor)
        .fill(if fv.menu_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .on_drag(|s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
            let is_click = s.workbench.full_view_chat.handle_drag(d.dx, d.dy, d.phase);
            if is_click {
                s.workbench.full_view_chat.menu_open = !s.workbench.full_view_chat.menu_open;
            } else {
                tx.instant();
            }
        })
        .child(icon(&icons::GRIP_VERTICAL, 12.5).color(if fv.menu_open {
            t.text_primary
        } else {
            t.text_muted
        }));
    if !fv.menu_open {
        grip_btn = grip_btn.hover(t.hover);
    }

    if fv.floating_mode == FloatingChatMode::Expanded {
        let height = fv.expanded_height();
        let header_bar = row()
            .key("wb-floating-chat-expanded-header")
            .w_full()
            .h(36.0)
            .px(12.0)
            .gap(6.0)
            .center_y()
            .cursor(drag_cursor)
            .on_drag(|s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
                let _ = s.workbench.full_view_chat.handle_drag(d.dx, d.dy, d.phase);
                tx.instant();
            })
            .child(icon(&icons::MESSAGE_SQUARE, 13.5).color(t.text_secondary))
            .child(
                text(title)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
            .children(is_running.then(|| el().size(6.0, 6.0).radius(3.0).fill(t.primary_bg)))
            .child(icon_ctrl(
                "wb-floating-chat-minimize",
                "最小化对话窗",
                &icons::MINUS,
                |s, _tx| s.set_full_view_floating_mode(FloatingChatMode::Minimized, None),
            ))
            .child(icon_ctrl(
                "wb-floating-chat-collapse",
                "收起为单行输入框",
                &icons::CHEVRON_DOWN,
                |s, tx| s.set_full_view_floating_mode(FloatingChatMode::Collapsed, Some(tx)),
            ))
            .child(icon_ctrl(
                "wb-floating-chat-full-conv",
                "在完整视图中打开对话",
                &icons::MAXIMIZE_2,
                |s, _tx| s.open_full_view_conversation_tab(),
            ))
            .child(grip_btn);

        let middle = match &state.home_view {
            HomeView::Thread(_) | HomeView::PendingThread(_) => {
                build_transcript_stage(state, t, layer)
            }
            HomeView::NewThread | HomeView::Schedules => col()
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .center()
                .px(20.0)
                .gap(6.0)
                .child(icon(&icons::CUBE_LOGO, 22.0).color(t.text_muted))
                .child(
                    text("在下方输入指令，边看全屏预览边与 Agent 协作")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
        };

        let bottom = col()
            .w_full()
            .px(10.0)
            .py(8.0)
            .gap(6.0)
            .children(pending_card)
            .child(composer_card);

        return col()
            .key("wb-floating-chat-expanded")
            .absolute(pos[0], pos[1])
            .size(width, height)
            .radius(16.0)
            .fill(t.content_bg)
            .border(0.5, t.control_border)
            .box_shadow(t.overlay_shadow_key)
            .clip_rounded(16.0)
            .on_layout(|s: &mut DesktopState, rect| {
                if rect[2] > 60.0 && rect[3] > 60.0 {
                    s.workbench.full_view_chat.measured_size = [rect[2], rect[3]];
                }
            })
            .child(header_bar)
            .child(hairline(t.hairline).w_full())
            .child(middle)
            .child(hairline(t.hairline).w_full())
            .child(bottom);
    }

    // Collapsed mode: compact 560px elevated capsule with quiet top control bar + optional 2-line answer bubble.
    let answer_bubble = fv.answer_bubble.as_ref().map(|(_, preview)| {
        row()
            .key("wb-floating-chat-answer-bubble")
            .w_full()
            .px(12.0)
            .py(9.0)
            .gap(8.0)
            .center_y()
            .radius(14.0)
            .fill(t.elevated_bg)
            .border(0.5, t.control_border)
            .box_shadow(t.overlay_shadow_key)
            .cursor(cursor)
            .hover(t.hover)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                s.set_full_view_floating_mode(FloatingChatMode::Expanded, Some(tx));
            })
            .child(
                text(preview.clone())
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .max_lines(2)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
            .child(
                el().key("wb-floating-chat-answer-dismiss")
                    .role("button")
                    .label("关闭回复气泡")
                    .size(20.0, 20.0)
                    .radius(5.0)
                    .center()
                    .cursor(cursor)
                    .hover(t.selected)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|s: &mut DesktopState| {
                        s.workbench.full_view_chat.answer_bubble = None;
                    })
                    .child(icon(&icons::CLOSE, 11.0).color(t.text_muted)),
            )
    });

    let controls_emphasized =
        fv.controls_visible || state.composer.edit.focused || fv.menu_open || is_running;
    let controls_strip = row()
        .key("wb-floating-chat-controls")
        .w_full()
        .h(26.0)
        .px(10.0)
        .gap(5.0)
        .center_y()
        .opacity(if controls_emphasized { 1.0 } else { 0.62 })
        .cursor(drag_cursor)
        .on_drag(|s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
            let _ = s.workbench.full_view_chat.handle_drag(d.dx, d.dy, d.phase);
            tx.instant();
        })
        .child(icon(&icons::MESSAGE_SQUARE, 12.0).color(t.text_muted))
        .child(
            text(if is_running {
                format!("{title} · 运行中")
            } else {
                title.to_owned()
            })
            .font(t.ty_small)
            .color(if is_running {
                t.text_primary
            } else {
                t.text_secondary
            })
            .truncate()
            .grow(1.0)
            .shrink()
            .min_w(0.0),
        )
        .children(is_running.then(|| el().size(6.0, 6.0).radius(3.0).fill(t.primary_bg)))
        .child(icon_ctrl(
            "wb-floating-chat-minimize",
            "最小化对话窗",
            &icons::MINUS,
            |s, _tx| s.set_full_view_floating_mode(FloatingChatMode::Minimized, None),
        ))
        .child(icon_ctrl(
            "wb-floating-chat-expand",
            "展开对话面板",
            &icons::CHEVRON_UP,
            |s, tx| s.set_full_view_floating_mode(FloatingChatMode::Expanded, Some(tx)),
        ))
        .child(grip_btn);

    let capsule_shell = col()
        .key("wb-floating-chat-collapsed-card")
        .w_full()
        .radius(18.0)
        .fill(t.elevated_bg)
        .border(0.5, t.control_border)
        .box_shadow(t.overlay_shadow_key)
        .pt(3.0)
        .pb(6.0)
        .px(6.0)
        .gap(4.0)
        .child(controls_strip)
        .children(pending_card)
        .child(composer_card);

    let mut stack = col()
        .key("wb-floating-chat-collapsed")
        .absolute(pos[0], pos[1])
        .w(width)
        .gap(8.0)
        .on_hover_change(|s: &mut DesktopState, inside, _tx: &mut Tx| {
            s.workbench.full_view_chat.controls_visible = inside;
        })
        .on_layout(|s: &mut DesktopState, rect| {
            if rect[2] > 60.0 && rect[3] > 24.0 {
                s.workbench.full_view_chat.measured_size = [rect[2], rect[3]];
            }
        });

    if fv.is_top_anchored() {
        stack = stack.child(capsule_shell).children(answer_bubble);
    } else {
        stack = stack.children(answer_bubble).child(capsule_shell);
    }
    stack
}

fn build_floating_composer_card(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    mount_composer_popup(state, t, "composer_box", layer);
    let drop_hover = state.composer.image_drop_hover;
    let expanded = state.composer.is_expanded(false) || drop_hover;
    let composer_placeholder = if state.is_active_thread_running() {
        match state.settings.running_send_mode {
            RunningSendMode::Queue => "接着说…（Enter 排队，⌘↩ 立即插话）",
            RunningSendMode::Steer => "接着说…（Enter 立即插话，⌘↩ 排队）",
        }
    } else {
        "接着说…"
    };
    let editor = TextArea::new(&state.composer.edit)
        .plain()
        .label("浮动对话输入框")
        .placeholder(composer_placeholder)
        .auto_grow(1, 5)
        .width(None)
        .pill_style(composer_pill_style(t))
        .on_edit(|s: &mut DesktopState| &mut s.composer.edit)
        .on_key(|s: &mut DesktopState, ev, tx| {
            let was_expanded = s.composer.is_expanded(false);
            let handled = s.handle_composer_key_tx(ev, tx);
            if s.composer.is_expanded(false) != was_expanded {
                tx.focus_when_shown("composer_input", false);
            }
            handled
        })
        .on_change(|s: &mut DesktopState, tx| {
            let was_expanded = s.composer.is_expanded(false);
            s.sync_composer_after_change();
            if s.composer.is_expanded(false) != was_expanded {
                tx.focus_when_shown("composer_input", false);
            }
        })
        .on_input_paste(|s: &mut DesktopState, content, tx| {
            let was_expanded = s.composer.is_expanded(false);
            let consumed = s.handle_composer_paste(content);
            if consumed && s.composer.is_expanded(false) != was_expanded {
                tx.focus_when_shown("composer_input", false);
            }
            consumed
        })
        .build(&t.kit)
        .key("composer_input");

    let attach_btn = build_composer_attach_trigger("composer-attach-btn", state, t);
    mount_composer_attach_menu(state, t, "composer-attach-btn", layer);
    let cua_entry_btn = build_composer_cua_entry_btn("composer-cua-entry-btn", !expanded, state, t);
    let skills_strip = build_composer_skills_strip(state, t);
    let attach_strip = build_composer_attachments_strip(state, t);
    let right_cluster = build_agent_and_send_cluster(state, t, layer);
    let box_border_w = if drop_hover { 1.0 } else { 0.5 };
    let box_border_col = if drop_hover {
        t.focus_border
    } else {
        t.control_border
    };

    let card = if expanded {
        let mut bottom_bar = row()
            .key("composer-bottom-bar")
            .w_full()
            .center_y()
            .gap(6.0)
            .child(attach_btn);
        if let Some(cua_btn) = cua_entry_btn {
            bottom_bar = bottom_bar.child(cua_btn);
        }
        let bottom_bar = bottom_bar.child(el().grow(1.0)).child(right_cluster);
        let mut card = col()
            .key("composer_box")
            .w_full()
            .px(10.0)
            .pt(8.0)
            .pb(6.0)
            .gap(6.0)
            .radius(14.0)
            .fill(t.composer_bg)
            .border(box_border_w, box_border_col);
        if let Some(strip) = skills_strip {
            card = card.child(strip);
        }
        if let Some(strip) = attach_strip {
            card = card.child(strip);
        }
        card.child(editor).child(bottom_bar)
    } else {
        let mut collapsed = row()
            .key("composer_box")
            .w_full()
            .min_h(38.0)
            .px(8.0)
            .py(6.0)
            .gap(6.0)
            .center_y()
            .radius(14.0)
            .fill(t.composer_bg)
            .border(box_border_w, box_border_col)
            .child(attach_btn);
        if let Some(cua_btn) = cua_entry_btn {
            collapsed = collapsed.child(cua_btn);
        }
        collapsed
            .child(el().grow(1.0).shrink().min_w(0.0).child(editor))
            .child(right_cluster)
    };
    if let Some(cap_bar) = draft_action_bar(state, t) {
        col().w_full().gap(6.0).child(cap_bar).child(card)
    } else {
        card
    }
}

fn mount_full_view_chat_menu(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    if !state.workbench.full_view_chat.menu_open {
        return;
    }
    let cursor = t.interactive_cursor();
    let is_expanded = state.workbench.full_view_chat.floating_mode == FloatingChatMode::Expanded;
    layer.push(
        scrim::<DesktopState>("wb-floating-chat-menu-scrim", |s| {
            s.workbench.full_view_chat.menu_open = false;
        })
        .fill(Color::TRANSPARENT),
    );
    let item =
        |key: &'static str, label: &'static str, on_click: fn(&mut DesktopState, &mut Tx)| {
            row()
                .key(key)
                .role("menuitem")
                .w_full()
                .h(28.0)
                .px(10.0)
                .radius(6.0)
                .center_y()
                .cursor(cursor)
                .hover(t.hover)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press_tx(on_click)
                .child(text(label).font(t.ty_caption).color(t.text_primary))
        };
    let menu_body = col()
        .w(188.0)
        .padding(4.0)
        .gap(2.0)
        .child(item(
            "wb-floating-menu-open-full-conv",
            "在完整视图中打开对话",
            |s, _tx| s.open_full_view_conversation_tab(),
        ))
        .child(item(
            "wb-floating-menu-toggle-expand",
            if is_expanded {
                "收起为单行输入框"
            } else {
                "展开浮动对话面板"
            },
            |s, tx| {
                let next = if s.workbench.full_view_chat.floating_mode == FloatingChatMode::Expanded
                {
                    FloatingChatMode::Collapsed
                } else {
                    FloatingChatMode::Expanded
                };
                s.set_full_view_floating_mode(next, Some(tx));
            },
        ))
        .child(item(
            "wb-floating-menu-minimize",
            "最小化编辑器",
            |s, _tx| s.set_full_view_floating_mode(FloatingChatMode::Minimized, None),
        ));
    let surface = popover::raised(&t.kit, menu_body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "wb-floating-chat-grip",
        Placement::TopEnd,
        6.0,
    ));
}

fn details_plan_progress(state: &DesktopState) -> (usize, usize) {
    if state.live_mode {
        let steps = state
            .active_timeline()
            .map(|tl| tl.plan_steps.as_slice())
            .unwrap_or(&[]);
        let done = steps
            .iter()
            .filter(|s| s.status == PlanStepStatus::Completed)
            .count();
        (done, steps.len())
    } else {
        (1, 2)
    }
}

fn build_thread_details_body(
    state: &DesktopState,
    project_name: &str,
    host_name: &str,
    project_root: &str,
    worktree_badge: Option<&str>,
    t: &PigcodeTheme,
) -> El {
    let diff_count = state.workbench.diff_file_count;
    let diff_added = state.workbench.diff_added;
    let diff_removed = state.workbench.diff_removed;

    let mut project_row = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(icon(&icons::FOLDER, 13.0).color(t.text_muted))
        .child(
            text(project_name)
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        );
    if let Some(wt_label) = worktree_badge {
        project_row = project_row.child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .child(text(wt_label).font(t.ty_small).color(t.text_muted)),
        );
    }
    project_row = project_row.child(text(host_name).font(t.ty_small).color(t.text_muted));

    let mut diff_btn = row()
        .key("details-open-diff-btn")
        .role("button")
        .px(6.0)
        .py(2.0)
        .gap(4.0)
        .radius(5.0)
        .center_y()
        .cursor(t.interactive_cursor())
        .hover(t.hover)
        .press(t.selected)
        .on_press(|s: &mut DesktopState| {
            // Dismiss transient narrow popover without clobbering persistent docked preference.
            s.thread_details_popover_open = false;
            s.open_diff_for_turn_or_session(None);
        })
        .child(
            text(format!("{diff_count} 改动"))
                .font(t.ty_small)
                .color(t.text_secondary),
        );
    if diff_added > 0 || diff_removed > 0 {
        diff_btn = diff_btn
            .child(
                text(format!("+{diff_added}"))
                    .font(t.ty_small)
                    .color(t.success),
            )
            .child(
                text(format!("-{diff_removed}"))
                    .font(t.ty_small)
                    .color(t.danger),
            );
    }

    let mut card = col()
        .key("thread-details-card")
        .w(276.0)
        .padding(12.0)
        .gap(10.0)
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .child(text("工作区").font(t.ty_small).color(t.text_muted))
                .child(project_row)
                .child(
                    text(project_root)
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate(),
                )
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .gap(6.0)
                        .center_y()
                        .child(icon(&icons::GIT_BRANCH, 13.0).color(t.text_muted))
                        .child(
                            text(state.selected_branch.clone())
                                .font(t.ty_caption)
                                .color(t.text_secondary)
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        )
                        .child(diff_btn),
                ),
        )
        .child(hairline(t.hairline).w_full())
        .child(build_details_plan_section(state, t));

    if let Some(subagents_sec) = build_details_subagents_section(state, t) {
        card = card
            .child(hairline(t.hairline).w_full())
            .child(subagents_sec);
    }

    if let Some(running_sec) = build_details_running_section(state, t) {
        card = card.child(hairline(t.hairline).w_full()).child(running_sec);
    }

    if let Some(quota_sec) = build_details_remaining_quota_section(state, t) {
        card = card.child(hairline(t.hairline).w_full()).child(quota_sec);
    }

    card
}

/// Hairline-flat「子代理」section inside `ThreadDetails` (ZCode-inspired): lists cross-agent
/// delegated child tasks owned by the active thread; clicking any entry opens the live child
/// thread in the main conversation's multi-tab header.
fn build_details_subagents_section(state: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    let active_tid = state.active_thread().map(|th| th.id.as_str())?;
    let tasks = state.delegated_tasks_for_thread(active_tid);
    if tasks.is_empty() {
        return None;
    }

    let active_count = tasks
        .iter()
        .filter(|task| !task.status.is_terminal())
        .count();
    let header_summary = if active_count > 0 {
        format!("{active_count} 运行中 / 共 {}", tasks.len())
    } else {
        format!("共 {}", tasks.len())
    };

    let mut list = col()
        .key("details-subagents-section")
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(text("子代理").font(t.ty_small).color(t.text_muted))
                .child(el().grow(1.0))
                .child(text(header_summary).font(t.ty_small).color(t.text_muted))
                .child(
                    row()
                        .key("details-subagents-open-dir")
                        .role("button")
                        .label("打开子代理目录")
                        .px(5.0)
                        .py(2.0)
                        .gap(2.0)
                        .center_y()
                        .radius(4.0)
                        .cursor(t.interactive_cursor())
                        .hover(t.hover)
                        .press(t.selected)
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .press_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                            tx.instant();
                            s.open_subagent_directory_tab();
                        })
                        .child(text("目录").font(t.ty_small).color(t.text_secondary))
                        .child(icon(&icons::CHEVRON_RIGHT, 10.0).color(t.text_muted)),
                ),
        );

    for task in tasks {
        let dot_color = match (task.pending_kind, task.status) {
            (Some(_), _) | (_, pigcode_protocol::DelegatedTaskStatus::Waiting) => t.warning,
            (
                _,
                pigcode_protocol::DelegatedTaskStatus::Queued
                | pigcode_protocol::DelegatedTaskStatus::Starting
                | pigcode_protocol::DelegatedTaskStatus::Running,
            ) => t.success,
            (
                _,
                pigcode_protocol::DelegatedTaskStatus::Failed
                | pigcode_protocol::DelegatedTaskStatus::Cancelled
                | pigcode_protocol::DelegatedTaskStatus::Interrupted,
            ) => t.danger,
            (_, pigcode_protocol::DelegatedTaskStatus::Completed) => t.text_muted.alpha(0.55),
        };

        let status_label = match (task.pending_kind, task.status) {
            (Some(PendingRequestKind::Approval), _) => "待审批",
            (Some(PendingRequestKind::Question), _) => "待回答",
            (_, pigcode_protocol::DelegatedTaskStatus::Queued) => "排队中",
            (_, pigcode_protocol::DelegatedTaskStatus::Starting) => "启动中",
            (_, pigcode_protocol::DelegatedTaskStatus::Running) => "运行中",
            (_, pigcode_protocol::DelegatedTaskStatus::Waiting) => "等待中",
            (_, pigcode_protocol::DelegatedTaskStatus::Completed) => "已完成",
            (_, pigcode_protocol::DelegatedTaskStatus::Failed) => "失败",
            (_, pigcode_protocol::DelegatedTaskStatus::Cancelled) => "已取消",
            (_, pigcode_protocol::DelegatedTaskStatus::Interrupted) => "已停止",
        };

        let agent_label = match task.target_agent_id.as_str() {
            "claude" => "Claude Code",
            "codex" => "Codex",
            other => other,
        };

        let child_id = task.child_thread_id.0.clone();
        let tab_title = format!("{agent_label} · {}", task.title);

        let mut meta_row = row()
            .w_full()
            .min_w(0.0)
            .gap(5.0)
            .center_y()
            .child(text(agent_label).font(t.ty_small).color(t.text_secondary));
        if let Some(model) = task
            .target_model_id
            .as_deref()
            .filter(|m| !m.trim().is_empty())
        {
            meta_row = meta_row.child(
                text(format!("· {model}"))
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            );
        }
        if task.isolation == "worktree" {
            meta_row = meta_row.child(
                el().px(4.0)
                    .py(0.5)
                    .radius(4.0)
                    .fill(t.field_bg)
                    .border(0.5, t.hairline)
                    .child(text("Worktree").font(t.ty_small).color(t.text_muted)),
            );
        }
        meta_row = meta_row
            .child(el().grow(1.0))
            .child(text(status_label).font(t.ty_small).color(t.text_muted));

        let item_btn = row()
            .key(format!("details-subagent-row-{}", task.id))
            .role("button")
            .label(format!("打开子代理标签页 {}", task.title))
            .w_full()
            .min_w(0.0)
            .px(6.0)
            .py(5.0)
            .gap(7.0)
            .center_y()
            .radius(6.0)
            .cursor(t.interactive_cursor())
            .hover(t.hover)
            .press(t.selected)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                tx.instant();
                s.thread_details_popover_open = false;
                s.open_subagent_tab(&child_id, Some(&tab_title));
            })
            .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(task.title.clone())
                            .font(t.ty_caption)
                            .color(t.text_primary)
                            .truncate(),
                    )
                    .child(meta_row),
            )
            .child(icon(&icons::CHEVRON_RIGHT, 12.0).color(t.text_muted));

        list = list.child(item_btn);
    }

    Some(list)
}

/// Compact T3-style「账号剩余额度」section inside `ThreadDetails`:
/// shows the active thread's instance remaining quota bars + pacing tick + reset countdown.
/// Clicking jumps directly to the dedicated「用量」dashboard.
fn build_details_remaining_quota_section(state: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    let inst = state.active_thread_agent_option()?;
    let limits = inst.usage_limits.as_ref()?;
    if limits.windows.is_empty() {
        return None;
    }
    let now_ms = crate::state::now_unix_ms();
    let cursor = t.interactive_cursor();

    let mut header = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(
            text("账号剩余额度")
                .font(t.ty_small)
                .color(t.text_muted)
                .grow(1.0),
        )
        .child(
            text(inst.display_name.clone())
                .font(t.ty_small)
                .color(t.text_secondary)
                .truncate(),
        );
    if let Some(plan) = limits
        .plan
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        header = header.child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(t.field_bg)
                .child(text(plan).font(t.ty_small).color(t.text_muted)),
        );
    }

    let mut rows_col = col().w_full().min_w(0.0).gap(7.0);
    for win in &limits.windows {
        let used = win.used_percent.clamp(0.0, 100.0);
        let remaining = (100.0 - used).clamp(0.0, 100.0);
        let countdown = win
            .resets_at_ms
            .and_then(|ms| format_reset_countdown(ms, now_ms));
        let bar_color = crate::ui::usage::remaining_quota_color(remaining, t);
        let pct_color = if remaining <= 10.0 {
            t.danger
        } else if remaining <= 25.0 {
            t.warning
        } else {
            t.text_secondary
        };
        let summary_text = if remaining <= 0.5 {
            match countdown {
                Some(cd) => format!("已用尽 · {cd}"),
                None => "已用尽".to_owned(),
            }
        } else {
            let rem_str = format_remaining_percent(used);
            match countdown {
                Some(cd) => format!("剩余 {rem_str} · {cd}"),
                None => format!("剩余 {rem_str}"),
            }
        };
        let pacing = crate::ui::usage::compute_pacing_fraction(win, now_ms);
        let track_color = t.text_muted.alpha(if t.dark { 0.22 } else { 0.16 });
        let bar = crate::ui::usage::build_remaining_quota_bar(
            remaining as f32,
            pacing,
            bar_color,
            track_color,
            t.text_primary.alpha(if t.dark { 0.60 } else { 0.48 }),
            5.0,
        );
        rows_col = rows_col.child(
            col()
                .key(format!("details-quota-win-{}", win.id))
                .w_full()
                .min_w(0.0)
                .gap(4.0)
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .gap(8.0)
                        .center_y()
                        .child(
                            text(win.label.clone())
                                .font(t.ty_small)
                                .color(t.text_primary)
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        )
                        .child(text(summary_text).font(t.ty_small).color(pct_color)),
                )
                .child(bar),
        );
    }

    Some(instant_interactive(
        col()
            .key("details-remaining-quota-section")
            .role("button")
            .label("查看账号剩余额度与用量详情")
            .w_full()
            .min_w(0.0)
            .px(4.0)
            .py(4.0)
            .gap(6.0)
            .radius(7.0)
            .cursor(cursor)
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| {
                s.thread_details_popover_open = false;
                s.open_usage_page();
            })
            .child(header)
            .child(rows_col),
    ))
}

fn build_details_running_section(state: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    if !state.live_mode {
        return None;
    }
    let tl = state.active_timeline()?;
    let mut active_items: Vec<(&'static str, String)> = Vec::new();
    for turn in tl.projected_turns() {
        for item in &turn.work {
            match item {
                pigcode_client::TurnWorkItem::Tool { tool, .. }
                    if tool.status == pigcode_client::ToolStatus::Running =>
                {
                    let label = tool
                        .command
                        .clone()
                        .or_else(|| tool.summary.clone())
                        .unwrap_or_else(|| tool.name.clone());
                    active_items.push(("命令", label));
                }
                pigcode_client::TurnWorkItem::Subagent { subagent, .. }
                    if subagent.status == pigcode_client::ToolStatus::Running =>
                {
                    let label = subagent
                        .name
                        .clone()
                        .or_else(|| subagent.prompt.clone())
                        .unwrap_or_else(|| "子 Agent".into());
                    active_items.push(("子 Agent", label));
                }
                _ => {}
            }
        }
    }
    if active_items.is_empty() {
        return None;
    }

    let mut sec = col().w_full().min_w(0.0).gap(5.0).child(
        row()
            .w_full()
            .center_y()
            .child(
                text("正在执行")
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .grow(1.0),
            )
            .child(
                text(active_items.len().to_string())
                    .font(t.ty_small)
                    .color(t.text_muted),
            ),
    );
    for (kind, label) in active_items.into_iter().take(4) {
        sec = sec.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(el().size(6.0, 6.0).radius(3.0).fill(t.success))
                .child(text(kind).font(t.ty_small).color(t.text_muted))
                .child(
                    text(label)
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                ),
        );
    }
    Some(sec)
}

fn build_details_plan_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let (done, total) = details_plan_progress(state);
    let mut header = row().w_full().center_y().child(
        text("执行步骤")
            .font(t.ty_small)
            .color(t.text_muted)
            .grow(1.0),
    );
    if total > 0 {
        header = header.child(
            text(format!("{done}/{total}"))
                .font(t.ty_small)
                .color(t.text_muted),
        );
    }
    let mut section = col().w_full().gap(5.0).child(header);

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

fn build_live_pending_request_card(
    req: &PendingRequestView,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    match req.kind {
        PendingRequestKind::Approval => {
            let approval = req.approval.as_ref();
            let tool_name = approval.map_or("工具调用", |a| a.tool_name.as_str());
            if tool_name == "ExitPlanMode" {
                return build_live_plan_approval_card(req, state, t);
            }
            if crate::ui::kb::approval_card::is_kb_write_approval(req) {
                return crate::ui::kb::approval_card::build_kb_batch_approval_card(req, state, t);
            }
            let title = approval
                .and_then(|a| a.summary.as_deref())
                .and_then(|raw| {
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
                    const MAX_TITLE_SUMMARY_CHARS: usize = 72;
                    if first_line.chars().count() > MAX_TITLE_SUMMARY_CHARS {
                        let clipped: String =
                            first_line.chars().take(MAX_TITLE_SUMMARY_CHARS).collect();
                        Some(format!("{clipped}…"))
                    } else if has_more_lines {
                        Some(format!("{first_line}…"))
                    } else {
                        Some(first_line.to_owned())
                    }
                })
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
            let copy_key = format!("approval-copy:{}", req.id.0);
            let copied = state.is_copied_feedback_active(&copy_key);
            let allows_session = approval.is_some_and(|a| a.allows_session_grant);
            let diff_preview =
                extract_approval_diff_preview(tool_name, approval.and_then(|a| a.input.as_ref()));

            // Reserve room for the title, optional feedback, wrapped actions, quota
            // banner and composer. The preview itself stays independently scrollable.
            let preview_height = (state.conversation_col_size[1] - 420.0).clamp(108.0, 220.0);
            let preview_block = if let Some(diff) = diff_preview {
                build_approval_diff_preview_box(diff, copy_cmd, copy_key, copied, preview_height, t)
            } else {
                row()
                    .w_full()
                    .px(12.0)
                    .py(8.0)
                    .gap(8.0)
                    .items_start()
                    .radius(8.0)
                    .fill(t.field_bg)
                    .border(1.0, t.hairline)
                    .child(
                        col()
                            .key(format!("approval-cmd-scroll-{}", req.id.0))
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .max_h(preview_height)
                            .scroll(ScrollSpec {
                                stick_bottom: false,
                            })
                            .child(
                                text(command_text)
                                    .font(t.ty_cv_mono)
                                    .color(t.text_primary)
                                    .wrap_anywhere()
                                    .selectable(true)
                                    .selection_color(t.selection_bg),
                            ),
                    )
                    .child(
                        el().key("approval-copy-btn")
                            .role("button")
                            .label("复制命令")
                            .size(22.0, 22.0)
                            .radius(5.0)
                            .center()
                            .cursor(t.interactive_cursor())
                            .hover(t.hover)
                            .press(t.selected)
                            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                                tx.copy(&copy_cmd);
                                s.mark_copied(copy_key.clone(), "已复制命令");
                            })
                            .child(
                                icon(if copied { &icons::CHECK } else { &icons::COPY }, 12.5)
                                    .color(if copied { t.cv_added } else { t.cv_subtle }),
                            ),
                    )
            };

            let mut buttons = row()
                .key("approval-action-buttons")
                .gap(6.0)
                .center_y()
                .flex_wrap()
                .shrink()
                .justify_end()
                .child(
                    el().key("approval-once-btn")
                        .role("button")
                        .help("允许一次（⌘↩）")
                        .h(24.0)
                        .px(12.0)
                        .radius(12.0)
                        .center()
                        .cursor(t.interactive_cursor())
                        .fill(t.primary_bg)
                        .on_press(|s: &mut DesktopState| {
                            s.respond_pending_approval(ProtoApprovalDecision::AllowOnce);
                        })
                        .child(text("允许一次").font(t.ty_caption).color(t.primary_fg)),
                );

            if allows_session {
                buttons = buttons.child(
                    el().key("approval-session-btn")
                        .role("button")
                        .h(24.0)
                        .px(12.0)
                        .radius(12.0)
                        .center()
                        .cursor(t.interactive_cursor())
                        .fill(t.content_bg)
                        .border(0.5, t.control_border)
                        .hover(t.hover)
                        .press(t.selected)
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

            let mut deny_feedback_btn = instant_interactive(
                el().key("approval-deny-feedback-toggle-btn")
                    .role("button")
                    .h(24.0)
                    .px(10.0)
                    .radius(12.0)
                    .center()
                    .cursor(t.interactive_cursor())
                    .fill(if state.approval_deny_feedback_open {
                        t.selected
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                        s.approval_deny_feedback_open = !s.approval_deny_feedback_open;
                        if s.approval_deny_feedback_open {
                            tx.focus_when_shown("approval-deny-feedback-input", false);
                        }
                    })
                    .child(text("拒绝并说明").font(t.ty_caption).color(
                        if state.approval_deny_feedback_open {
                            t.text_primary
                        } else {
                            t.text_secondary
                        },
                    )),
            );
            if !state.approval_deny_feedback_open {
                deny_feedback_btn = deny_feedback_btn.hover(t.hover).press(t.selected);
            }

            buttons = buttons.child(deny_feedback_btn).child(instant_interactive(
                el().key("approval-deny-btn")
                    .role("button")
                    .h(24.0)
                    .px(10.0)
                    .radius(12.0)
                    .center()
                    .cursor(t.interactive_cursor())
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(|s: &mut DesktopState| {
                        s.respond_pending_approval(ProtoApprovalDecision::Deny);
                    })
                    .child(text("拒绝").font(t.ty_caption).color(t.text_secondary)),
            ));

            let actions = row()
                .w_full()
                .center_y()
                .gap(8.0)
                .justify_end()
                .children((state.main_col_width >= 520.0).then(|| {
                    text("⌘↩ 允许一次")
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .grow(1.0)
                        .shrink()
                        .truncate()
                }))
                .child(buttons);

            let mut card = col()
                .key("thread-approval-card")
                .w_full()
                .padding(16.0)
                .gap(12.0)
                .radius(12.0)
                .fill(t.elevated_bg)
                .border(1.0, t.hairline)
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(icon(&icons::HAND, 15.0).color(t.cv_subtle))
                        .child(
                            text(title)
                                .font(t.ty_cv_ui_medium)
                                .color(t.text_primary)
                                .wrap_anywhere()
                                .grow(1.0)
                                .shrink(),
                        ),
                )
                .child(preview_block)
                .child(actions);

            if state.approval_deny_feedback_open {
                let feedback_row = row()
                    .key("approval-deny-feedback-row")
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(
                        el().grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .radius(8.0)
                            .fill(t.content_bg)
                            .border(0.5, t.control_border)
                            .child(
                                TextInput::new(&state.approval_deny_feedback_edit)
                                    .plain()
                                    .label("拒绝原因")
                                    .placeholder("说明拒绝原因或修改建议，按 Enter 提交…")
                                    .width(None)
                                    .on_edit(|s: &mut DesktopState| {
                                        &mut s.approval_deny_feedback_edit
                                    })
                                    .on_submit(|s: &mut DesktopState, _tx| {
                                        s.submit_pending_approval_deny_feedback();
                                    })
                                    .build(&t.kit)
                                    .key("approval-deny-feedback-input"),
                            ),
                    )
                    .child(instant_interactive(
                        el().key("approval-deny-feedback-submit-btn")
                            .role("button")
                            .h(28.0)
                            .px(12.0)
                            .radius(14.0)
                            .center()
                            .cursor(t.interactive_cursor())
                            .fill(t.primary_bg)
                            .on_press(|s: &mut DesktopState| {
                                s.submit_pending_approval_deny_feedback();
                            })
                            .child(text("发送并拒绝").font(t.ty_caption).color(t.primary_fg)),
                    ));
                card = card.child(feedback_row);
            }

            card
        }
        PendingRequestKind::Question => {
            let questions = req.questions.as_deref().unwrap_or(&[]);
            build_live_question_card(questions, state, t)
        }
    }
}

#[derive(Debug, Clone)]
enum ApprovalDiffLineKind {
    Added,
    Removed,
    Header,
    Context,
}

#[derive(Debug, Clone)]
struct ApprovalDiffPreview {
    file_path: Option<String>,
    lines: Vec<(ApprovalDiffLineKind, String)>,
    truncated_lines: usize,
}

fn push_diff_lines_capped(
    out: &mut Vec<(ApprovalDiffLineKind, String)>,
    truncated: &mut usize,
    kind: ApprovalDiffLineKind,
    prefix: &str,
    content: &str,
    max_lines: usize,
) {
    for line in content.lines() {
        if out.len() < max_lines {
            out.push((kind.clone(), format!("{prefix}{line}")));
        } else {
            *truncated += 1;
        }
    }
}

fn extract_approval_diff_preview(
    tool_name: &str,
    input: Option<&Value>,
) -> Option<ApprovalDiffPreview> {
    const MAX_PREVIEW_LINES: usize = 40;
    let obj = input?.as_object()?;
    let file_path = obj
        .get("file_path")
        .or_else(|| obj.get("path"))
        .or_else(|| obj.get("file"))
        .and_then(Value::as_str)
        .map(str::to_owned);

    let mut lines: Vec<(ApprovalDiffLineKind, String)> = Vec::new();
    let mut truncated = 0usize;

    // 1. Single `old_string` + `new_string` edit (Claude `Edit` / ACP edit)
    if let (Some(old_s), Some(new_s)) = (
        obj.get("old_string").and_then(Value::as_str),
        obj.get("new_string").and_then(Value::as_str),
    ) {
        push_diff_lines_capped(
            &mut lines,
            &mut truncated,
            ApprovalDiffLineKind::Removed,
            "- ",
            old_s,
            MAX_PREVIEW_LINES,
        );
        push_diff_lines_capped(
            &mut lines,
            &mut truncated,
            ApprovalDiffLineKind::Added,
            "+ ",
            new_s,
            MAX_PREVIEW_LINES,
        );
        return Some(ApprovalDiffPreview {
            file_path,
            lines,
            truncated_lines: truncated,
        });
    }

    // 2. MultiEdit `edits: [{ old_string, new_string }]`
    if let Some(edits) = obj.get("edits").and_then(Value::as_array) {
        let mut matched_any = false;
        for (idx, edit) in edits.iter().enumerate() {
            let Some(eobj) = edit.as_object() else {
                continue;
            };
            let old_s = eobj.get("old_string").and_then(Value::as_str).unwrap_or("");
            let new_s = eobj.get("new_string").and_then(Value::as_str).unwrap_or("");
            if old_s.is_empty() && new_s.is_empty() {
                continue;
            }
            matched_any = true;
            if idx > 0 && lines.len() < MAX_PREVIEW_LINES {
                lines.push((
                    ApprovalDiffLineKind::Header,
                    format!("@@ 修改 #{} @@", idx + 1),
                ));
            }
            push_diff_lines_capped(
                &mut lines,
                &mut truncated,
                ApprovalDiffLineKind::Removed,
                "- ",
                old_s,
                MAX_PREVIEW_LINES,
            );
            push_diff_lines_capped(
                &mut lines,
                &mut truncated,
                ApprovalDiffLineKind::Added,
                "+ ",
                new_s,
                MAX_PREVIEW_LINES,
            );
        }
        if matched_any {
            return Some(ApprovalDiffPreview {
                file_path,
                lines,
                truncated_lines: truncated,
            });
        }
    }

    // 3. Unified diff text in `patch` / `diff` (Codex `fileChange` or ACP patch)
    if let Some(patch) = obj
        .get("patch")
        .or_else(|| obj.get("diff"))
        .and_then(Value::as_str)
        && !patch.trim().is_empty()
    {
        for raw in patch.lines() {
            if lines.len() >= MAX_PREVIEW_LINES {
                truncated += 1;
                continue;
            }
            let kind = if raw.starts_with("+++") || raw.starts_with("---") || raw.starts_with("@@")
            {
                ApprovalDiffLineKind::Header
            } else if raw.starts_with('+') {
                ApprovalDiffLineKind::Added
            } else if raw.starts_with('-') {
                ApprovalDiffLineKind::Removed
            } else {
                ApprovalDiffLineKind::Context
            };
            lines.push((kind, raw.to_owned()));
        }
        return Some(ApprovalDiffPreview {
            file_path,
            lines,
            truncated_lines: truncated,
        });
    }

    // 4. Codex `changes` map or array carrying per-file `diff` / `unified_diff`
    if let Some(changes) = obj.get("changes") {
        let mut matched_any = false;
        let collect_change = |path: Option<&str>,
                              val: &Value,
                              lines: &mut Vec<(ApprovalDiffLineKind, String)>,
                              truncated: &mut usize|
         -> bool {
            let diff_str = val.as_str().or_else(|| {
                val.get("diff")
                    .or_else(|| val.get("unified_diff"))
                    .or_else(|| val.get("patch"))
                    .and_then(Value::as_str)
            });
            let Some(diff_text) = diff_str else {
                return false;
            };
            if let Some(p) = path
                && lines.len() < MAX_PREVIEW_LINES
            {
                lines.push((ApprovalDiffLineKind::Header, p.to_owned()));
            }
            for raw in diff_text.lines() {
                if lines.len() >= MAX_PREVIEW_LINES {
                    *truncated += 1;
                    continue;
                }
                let kind =
                    if raw.starts_with("+++") || raw.starts_with("---") || raw.starts_with("@@") {
                        ApprovalDiffLineKind::Header
                    } else if raw.starts_with('+') {
                        ApprovalDiffLineKind::Added
                    } else if raw.starts_with('-') {
                        ApprovalDiffLineKind::Removed
                    } else {
                        ApprovalDiffLineKind::Context
                    };
                lines.push((kind, raw.to_owned()));
            }
            true
        };
        if let Some(map) = changes.as_object() {
            for (p, v) in map {
                if collect_change(Some(p.as_str()), v, &mut lines, &mut truncated) {
                    matched_any = true;
                }
            }
        } else if let Some(arr) = changes.as_array() {
            for item in arr {
                let p = item.get("path").and_then(Value::as_str);
                if collect_change(p, item, &mut lines, &mut truncated) {
                    matched_any = true;
                }
            }
        }
        if matched_any {
            return Some(ApprovalDiffPreview {
                file_path,
                lines,
                truncated_lines: truncated,
            });
        }
    }

    // 5. File write (`Write` / `create_file`) with `content`
    let lower_tool = tool_name.to_ascii_lowercase();
    if (lower_tool.contains("write") || lower_tool.contains("file"))
        && let Some(content) = obj.get("content").and_then(Value::as_str)
        && file_path.is_some()
    {
        push_diff_lines_capped(
            &mut lines,
            &mut truncated,
            ApprovalDiffLineKind::Added,
            "+ ",
            content,
            30,
        );
        return Some(ApprovalDiffPreview {
            file_path,
            lines,
            truncated_lines: truncated,
        });
    }

    None
}

fn build_approval_diff_preview_box(
    diff: ApprovalDiffPreview,
    copy_cmd: String,
    copy_key: String,
    copied: bool,
    preview_height: f32,
    t: &PigcodeTheme,
) -> El {
    let header = row()
        .w_full()
        .px(10.0)
        .py(6.0)
        .gap(6.0)
        .center_y()
        .child(icon(&icons::FILE_CODE, 12.5).color(t.cv_subtle))
        .child(
            text(diff.file_path.unwrap_or_else(|| "文件改动预览".to_owned()))
                .font(t.ty_small)
                .color(t.text_secondary)
                .truncate()
                .grow(1.0)
                .shrink(),
        )
        .child(
            el().key("approval-copy-btn")
                .role("button")
                .label("复制参数")
                .size(20.0, 20.0)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    tx.copy(&copy_cmd);
                    s.mark_copied(copy_key.clone(), "已复制审批内容");
                })
                .child(
                    icon(if copied { &icons::CHECK } else { &icons::COPY }, 11.5)
                        .color(if copied { t.cv_added } else { t.cv_subtle }),
                ),
        );

    let mut diff_lines = col().w_full().py(4.0).gap(1.0);
    for (index, (kind, line)) in diff.lines.into_iter().enumerate() {
        let (bg, fg) = match kind {
            ApprovalDiffLineKind::Added => (t.diff_add_bg, t.cv_added),
            ApprovalDiffLineKind::Removed => (t.diff_del_bg, t.cv_removed),
            ApprovalDiffLineKind::Header => (Color::TRANSPARENT, t.cv_subtle),
            ApprovalDiffLineKind::Context => (Color::TRANSPARENT, t.text_primary),
        };
        diff_lines = diff_lines.child(
            el().w_full().px(10.0).py(1.5).fill(bg).child(
                text(line)
                    .key(format!("approval-diff-line-{index}"))
                    .font(t.ty_cv_mono)
                    .color(fg)
                    .w_full()
                    .shrink()
                    .wrap_anywhere()
                    .selectable(true)
                    .selection_color(t.selection_bg),
            ),
        );
    }
    if diff.truncated_lines > 0 {
        diff_lines = diff_lines.child(
            el().w_full().px(10.0).py(3.0).child(
                text(format!("… 其余 {} 行已省略", diff.truncated_lines))
                    .font(t.ty_small)
                    .color(t.text_muted),
            ),
        );
    }

    col()
        .key("approval-diff-preview")
        .w_full()
        .radius(8.0)
        .clip_rounded(8.0)
        .fill(t.field_bg)
        .border(1.0, t.hairline)
        .child(header)
        .child(hairline(t.hairline).w_full())
        .child(
            col()
                .key("approval-diff-scroll")
                .w_full()
                .max_h(preview_height)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(diff_lines),
        )
}

fn build_live_plan_approval_card(
    req: &PendingRequestView,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let approval = req.approval.as_ref();
    let plan_md = approval
        .and_then(|a| a.input.as_ref())
        .and_then(|v| v.get("plan"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            approval
                .and_then(|a| a.summary.clone())
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "Agent 已拟定实施计划，请审阅并决定是否开始执行。".to_owned());
    // The plan shares the conversation column with the transcript. Account for
    // the dock, card and inner preview padding before laying out code and tables.
    let text_w = (state.conversation_col_size[0] - 2.0 * (24.0 + 16.0 + 12.0)).clamp(160.0, 680.0);
    let plan_body = render_styled_markdown(
        format!("plan-approval-md-{}", req.id.0),
        &plan_md,
        text_w,
        false,
        state,
        t,
    );

    let feedback_row = el()
        .key("plan-approval-feedback-row")
        .w_full()
        .radius(8.0)
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .child(
            TextInput::new(&state.approval_deny_feedback_edit)
                .plain()
                .label("计划修改意见")
                .placeholder("如需调整计划，输入修改意见后点击「打回修改」…")
                .width(None)
                .on_edit(|s: &mut DesktopState| &mut s.approval_deny_feedback_edit)
                .on_submit(|s: &mut DesktopState, _tx| {
                    s.submit_pending_approval_deny_feedback();
                })
                .build(&t.kit)
                .key("approval-deny-feedback-input"),
        );

    let actions = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .justify_end()
        .children((state.main_col_width >= 520.0).then(|| {
            text("⌘↩ 批准执行")
                .font(t.ty_small)
                .color(t.text_muted)
                .grow(1.0)
                .shrink()
                .truncate()
        }))
        .child(
            row()
                .key("plan-approval-action-buttons")
                .gap(6.0)
                .center_y()
                .flex_wrap()
                .shrink()
                .justify_end()
                .child(
                    el().key("approval-once-btn")
                        .role("button")
                        .help("批准执行（⌘↩）")
                        .h(26.0)
                        .px(12.0)
                        .radius(13.0)
                        .center()
                        .cursor(t.interactive_cursor())
                        .fill(t.primary_bg)
                        .on_press(|s: &mut DesktopState| {
                            s.selected_plan_mode = false;
                            s.respond_pending_approval(ProtoApprovalDecision::AllowOnce);
                        })
                        .child(
                            text("批准并开始执行")
                                .font(t.ty_caption)
                                .color(t.primary_fg),
                        ),
                )
                .child(
                    el().key("approval-session-btn")
                        .role("button")
                        .h(26.0)
                        .px(12.0)
                        .radius(13.0)
                        .center()
                        .cursor(t.interactive_cursor())
                        .fill(t.content_bg)
                        .border(0.5, t.control_border)
                        .hover(t.hover)
                        .press(t.selected)
                        .on_press(|s: &mut DesktopState| {
                            s.selected_plan_mode = false;
                            s.respond_pending_approval(ProtoApprovalDecision::AllowForSession);
                        })
                        .child(
                            text("批准并自动接受编辑")
                                .font(t.ty_caption)
                                .color(t.text_primary),
                        ),
                )
                .child(
                    el().key("approval-deny-btn")
                        .role("button")
                        .h(26.0)
                        .px(10.0)
                        .radius(13.0)
                        .center()
                        .cursor(t.interactive_cursor())
                        .hover(t.hover)
                        .press(t.selected)
                        .on_press(|s: &mut DesktopState| {
                            s.submit_pending_approval_deny_feedback();
                        })
                        .child(text("打回修改").font(t.ty_caption).color(t.text_secondary)),
                ),
        );

    col()
        .key("thread-plan-approval-card")
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .radius(12.0)
        .fill(t.elevated_bg)
        .border(1.0, t.hairline)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::DETAILS_CARD, 15.0).color(t.text_primary))
                .child(
                    text("计划已就绪，请审阅")
                        .font(t.ty_cv_ui_medium)
                        .color(t.text_primary)
                        .grow(1.0),
                ),
        )
        .child(
            col()
                .key("approval-plan-scroll")
                .w_full()
                .max_h((state.conversation_col_size[1] - 372.0).clamp(120.0, 320.0))
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .px(12.0)
                .py(10.0)
                .radius(8.0)
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .selection_group(true)
                .child(plan_body),
        )
        .child(feedback_row)
        .child(actions)
}

fn build_sticky_plan_progress_bar(state: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    let tl = state.active_timeline()?;
    if tl.plan_steps.is_empty() {
        return None;
    }
    let steps = &tl.plan_steps;
    let total = steps.len();
    let done = steps
        .iter()
        .filter(|s| s.status == PlanStepStatus::Completed)
        .count();
    let active_step = steps
        .iter()
        .find(|s| s.status == PlanStepStatus::InProgress);
    let summary = if let Some(cur) = active_step {
        format!("计划进度 {done}/{total} · {}", cur.title)
    } else if done == total {
        format!("计划已完成 {done}/{total}")
    } else {
        format!("计划进度 {done}/{total}")
    };
    let status_dot = if done == total {
        icon(&icons::CHECK, 12.0).color(t.success)
    } else if active_step.is_some() {
        el().size(6.0, 6.0).radius(3.0).fill(t.warning)
    } else {
        el().size(6.0, 6.0)
            .radius(3.0)
            .border(1.0, t.control_border)
    };
    let expanded = state.plan_bar_expanded;

    let header = instant_interactive(
        row()
            .key("sticky-plan-toggle-btn")
            .role("button")
            .label("展开或收起计划进度")
            .w_full()
            .px(12.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .cursor(t.interactive_cursor())
            .hover(t.hover)
            .on_press(|s: &mut DesktopState| {
                s.plan_bar_expanded = !s.plan_bar_expanded;
            })
            .child(status_dot)
            .child(
                text(summary)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate()
                    .grow(1.0),
            )
            .child(
                icon(
                    if expanded {
                        &icons::CHEVRON_DOWN
                    } else {
                        &icons::CHEVRON_RIGHT
                    },
                    12.0,
                )
                .color(t.text_muted),
            ),
    );

    let mut bar = col()
        .key("sticky-plan-progress-bar")
        .w_full()
        .radius(10.0)
        .fill(t.elevated_bg)
        .border(0.5, t.hairline)
        .child(header);

    if expanded {
        let mut list = col().w_full().px(12.0).py(8.0).gap(5.0);
        for step in steps {
            let dot = match step.status {
                PlanStepStatus::Completed => icon(&icons::CHECK, 11.5).color(t.success),
                PlanStepStatus::InProgress => el().size(6.0, 6.0).radius(3.0).fill(t.warning),
                PlanStepStatus::Pending | PlanStepStatus::Skipped => el()
                    .size(6.0, 6.0)
                    .radius(3.0)
                    .border(1.0, t.control_border),
            };
            list = list.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(el().size(12.0, 12.0).center().child(dot))
                    .child(
                        text(step.title.clone())
                            .font(t.ty_caption)
                            .color(if step.status == PlanStepStatus::InProgress {
                                t.text_primary
                            } else if step.status == PlanStepStatus::Completed {
                                t.text_muted
                            } else {
                                t.text_secondary
                            })
                            .wrap()
                            .grow(1.0),
                    ),
            );
        }
        bar = bar.child(hairline(t.hairline).w_full()).child(
            el().w_full()
                .max_h(160.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
        );
    }

    Some(bar)
}

fn build_plan_execute_bar(state: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    if !state.should_show_plan_execute_bar() {
        return None;
    }
    let bar = row()
        .key("plan-execute-bar")
        .w_full()
        .px(12.0)
        .py(7.0)
        .gap(8.0)
        .center_y()
        .radius(10.0)
        .fill(t.elevated_bg)
        .border(0.5, t.hairline)
        .child(icon(&icons::DETAILS_CARD, 13.0).color(t.text_secondary))
        .child(
            text("当前处于计划模式，审阅方案无误后可直接开始实施")
                .font(t.ty_caption)
                .color(t.text_secondary)
                .truncate()
                .grow(1.0),
        )
        .child(instant_interactive(
            el().key("plan-execute-now-btn")
                .role("button")
                .h(24.0)
                .px(12.0)
                .radius(12.0)
                .center()
                .cursor(t.interactive_cursor())
                .fill(t.primary_bg)
                .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                    s.execute_current_plan_tx(tx);
                })
                .child(text("按此计划执行").font(t.ty_caption).color(t.primary_fg)),
        ));
    Some(bar)
}

fn build_composer_follow_up_queue_strip(state: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    let items = state.active_thread_queued_follow_ups();
    if items.is_empty() {
        return None;
    }
    let is_running = state.is_active_thread_running();
    let total = items.len();
    let expanded = state.follow_up_queue_expanded || total <= 3;
    let visible_len = if expanded { total } else { 3 };
    let status_hint = if is_running {
        "本轮结束后自动发送"
    } else {
        "已暂停自动发送"
    };
    let cursor = t.interactive_cursor();

    let mut header = row()
        .w_full()
        .px(10.0)
        .pt(6.0)
        .pb(4.0)
        .gap(6.0)
        .center_y()
        .child(icon(&icons::CLOCK, 12.0).color(t.cv_subtle))
        .child(
            text(format!("待发队列 · {total}"))
                .font(t.ty_small)
                .color(t.text_secondary),
        )
        .child(
            text(status_hint)
                .font(t.ty_small)
                .color(t.text_muted)
                .grow(1.0),
        );

    if total > 3 {
        header = header.child(instant_interactive(
            el().key("follow-up-queue-toggle-btn")
                .role("button")
                .px(6.0)
                .py(2.0)
                .radius(5.0)
                .cursor(cursor)
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.follow_up_queue_expanded = !s.follow_up_queue_expanded;
                })
                .child(
                    text(if state.follow_up_queue_expanded {
                        "收起"
                    } else {
                        "展开全部"
                    })
                    .font(t.ty_small)
                    .color(t.text_secondary),
                ),
        ));
    }

    let mut rows_col = col().w_full().pb(4.0);
    for (idx, item) in items.iter().take(visible_len).enumerate() {
        let item_id = item.id;
        let preview = {
            let collapsed: String = item.text.split_whitespace().collect::<Vec<_>>().join(" ");
            if !collapsed.is_empty() {
                collapsed
            } else if !item.attachments.is_empty() {
                format!("[{} 张图片]", item.attachments.len())
            } else if !item.skill_refs.is_empty() {
                format!("[{} 个技能]", item.skill_refs.len())
            } else {
                "空消息".to_owned()
            }
        };
        let mut meta_parts: Vec<String> = Vec::new();
        if !item.attachments.is_empty() && !item.text.trim().is_empty() {
            meta_parts.push(format!("{}图", item.attachments.len()));
        }
        if !item.skill_refs.is_empty() && !item.text.trim().is_empty() {
            meta_parts.push(format!("{}技能", item.skill_refs.len()));
        }
        let meta_badge = (!meta_parts.is_empty()).then(|| meta_parts.join("·"));

        let steer_label = if is_running { "插话" } else { "发送" };
        let steer_help = if is_running {
            "立即插话发送此条"
        } else {
            "立即发送此条"
        };

        let mut item_row = row()
            .key(format!("follow-up-item-{item_id}"))
            .w_full()
            .h(26.0)
            .px(10.0)
            .gap(6.0)
            .center_y()
            .child(
                text(format!("{}.", idx + 1))
                    .font(t.ty_small)
                    .color(t.text_muted),
            )
            .child(
                text(preview)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            );
        if let Some(meta) = meta_badge {
            item_row = item_row.child(text(meta).font(t.ty_small).color(t.text_muted));
        }
        item_row = item_row
            .child(instant_interactive(
                el().key(format!("follow-up-steer-{item_id}"))
                    .role("button")
                    .label(steer_help)
                    .help(steer_help)
                    .help_above()
                    .h(20.0)
                    .px(7.0)
                    .radius(10.0)
                    .center()
                    .cursor(cursor)
                    .fill(t.content_bg)
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(move |s: &mut DesktopState| {
                        s.steer_queued_follow_up(item_id);
                    })
                    .child(text(steer_label).font(t.ty_small).color(t.text_primary)),
            ))
            .child(instant_interactive(
                el().key(format!("follow-up-edit-{item_id}"))
                    .role("button")
                    .label("编辑待发消息")
                    .help("移回输入框编辑")
                    .help_above()
                    .size(20.0, 20.0)
                    .radius(5.0)
                    .center()
                    .cursor(cursor)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.edit_queued_follow_up(item_id);
                        tx.focus_when_shown("composer_input", false);
                    })
                    .child(icon(&icons::PENCIL, 11.5).color(t.text_secondary)),
            ))
            .child(instant_interactive(
                el().key(format!("follow-up-remove-{item_id}"))
                    .role("button")
                    .label("移除待发消息")
                    .help("从队列移除")
                    .help_above()
                    .size(20.0, 20.0)
                    .radius(5.0)
                    .center()
                    .cursor(cursor)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(move |s: &mut DesktopState| {
                        s.remove_queued_follow_up(item_id);
                    })
                    .child(icon(&icons::CLOSE, 11.0).color(t.text_muted)),
            ));

        rows_col = rows_col.child(item_row);
    }

    let strip = col()
        .key("composer-follow-up-queue")
        .w_full()
        .radius(12.0)
        .fill(t.elevated_bg)
        .border(0.5, t.hairline)
        .child(header)
        .child(hairline(t.hairline).w_full())
        .child(rows_col);

    Some(strip)
}

fn build_live_question_card(
    questions: &[QuestionItem],
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let cursor = t.interactive_cursor();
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
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(text("⌘↩ 提交").font(t.ty_small).color(t.text_muted)),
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
            let has_descriptions = q.options.iter().any(|o| {
                o.description
                    .as_deref()
                    .is_some_and(|d| !d.trim().is_empty())
            });
            if has_descriptions {
                let mut opts_col = col().w_full().gap(6.0);
                for (opt_idx, opt) in q.options.iter().enumerate() {
                    let is_sel = selected_list.iter().any(|x| x == &opt.label);
                    let qid = q.id.clone();
                    let lbl = opt.label.clone();
                    let multi = q.multi_select;
                    let mut body = col().grow(1.0).min_w(0.0).gap(2.0).child(
                        text(opt.label.clone())
                            .font(t.ty_caption)
                            .color(if is_sel { t.primary_fg } else { t.text_primary })
                            .wrap(),
                    );
                    if let Some(desc) = opt.description.as_deref().filter(|d| !d.trim().is_empty())
                    {
                        body = body.child(
                            text(desc.to_owned())
                                .font(t.ty_small)
                                .color(if is_sel {
                                    t.primary_fg.alpha(0.82)
                                } else {
                                    t.text_secondary
                                })
                                .wrap(),
                        );
                    }
                    let mut opt_card = row()
                        .key(format!("q-opt-{}-{}", q.id, opt.label))
                        .role("button")
                        .w_full()
                        .px(10.0)
                        .py(7.0)
                        .gap(8.0)
                        .radius(8.0)
                        .cursor(cursor)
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
                        .child(
                            el().size(18.0, 18.0)
                                .radius(9.0)
                                .center()
                                .fill(if is_sel {
                                    t.primary_fg.alpha(0.18)
                                } else {
                                    t.field_bg
                                })
                                .child(text(format!("{}", opt_idx + 1)).font(t.ty_small).color(
                                    if is_sel {
                                        t.primary_fg
                                    } else {
                                        t.text_secondary
                                    },
                                )),
                        )
                        .child(body);
                    if !is_sel {
                        opt_card = opt_card.hover(t.hover);
                    }
                    opts_col = opts_col.child(opt_card);
                }
                q_col = q_col.child(opts_col);
            } else {
                let mut opts_row = row().w_full().gap(6.0).flex_wrap();
                for (opt_idx, opt) in q.options.iter().enumerate() {
                    let is_sel = selected_list.iter().any(|x| x == &opt.label);
                    let qid = q.id.clone();
                    let lbl = opt.label.clone();
                    let multi = q.multi_select;
                    let mut pill = row()
                        .key(format!("q-opt-{}-{}", q.id, opt.label))
                        .role("button")
                        .px(10.0)
                        .py(5.0)
                        .gap(5.0)
                        .center_y()
                        .radius(8.0)
                        .cursor(cursor)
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
                        .child(text(format!("{}.", opt_idx + 1)).font(t.ty_small).color(
                            if is_sel {
                                t.primary_fg.alpha(0.78)
                            } else {
                                t.text_muted
                            },
                        ))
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
                .cursor(cursor)
                .fill(t.primary_bg)
                .on_press(|s: &mut DesktopState| s.submit_pending_question())
                .child(text("提交回答").font(t.ty_caption).color(t.primary_fg)),
        ),
    )
}

fn build_approval_card(state: &DesktopState, t: &PigcodeTheme) -> El {
    let status_note = match state.approval_decision {
        ApprovalDecision::Pending => None,
        ApprovalDecision::AllowedOnce => Some(("已允许本次执行", t.success)),
        ApprovalDecision::AllowedSession => Some(("已允许本会话同类命令", t.success)),
        ApprovalDecision::Denied => Some(("已拒绝执行", t.danger)),
    };
    let copied = state.is_copied_feedback_active("approval-copy:sample");

    let mut card = col()
        .key("thread-approval-card")
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .radius(12.0)
        .fill(t.elevated_bg)
        .border(1.0, t.hairline)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::HAND, 15.0).color(t.cv_subtle))
                .child(
                    text("运行这条命令？")
                        .font(t.ty_cv_ui_medium)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .children(status_note.map(|(msg, col)| text(msg).font(t.ty_caption).color(col))),
        )
        .child(
            row()
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .fill(t.field_bg)
                .border(1.0, t.hairline)
                .child(
                    text("cargo test -p pigcode-protocol")
                        .font(t.ty_cv_mono)
                        .color(t.text_primary)
                        .selectable(true)
                        .selection_color(t.selection_bg)
                        .wrap_anywhere()
                        .grow(1.0)
                        .shrink(),
                )
                .child(
                    el().key("approval-copy-btn")
                        .role("button")
                        .label("复制命令")
                        .size(22.0, 22.0)
                        .radius(5.0)
                        .center()
                        .cursor(t.interactive_cursor())
                        .hover(t.hover)
                        .press(t.selected)
                        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                            tx.copy("cargo test -p pigcode-protocol");
                            s.mark_copied("approval-copy:sample", "已复制命令");
                        })
                        .child(
                            icon(if copied { &icons::CHECK } else { &icons::COPY }, 12.5)
                                .color(if copied { t.cv_added } else { t.cv_subtle }),
                        ),
                ),
        );

    let actions = row()
        .w_full()
        .flex_wrap()
        .justify_end()
        .gap(6.0)
        .center_y()
        .child(
            el().key("approval-once-btn")
                .role("button")
                .h(24.0)
                .px(12.0)
                .radius(12.0)
                .center()
                .cursor(t.interactive_cursor())
                .fill(t.primary_bg)
                .on_press(|s: &mut DesktopState| {
                    s.approval_decision = ApprovalDecision::AllowedOnce;
                })
                .child(text("允许一次").font(t.ty_caption).color(t.primary_fg)),
        )
        .child(
            el().key("approval-session-btn")
                .role("button")
                .h(24.0)
                .px(12.0)
                .radius(12.0)
                .center()
                .cursor(t.interactive_cursor())
                .fill(t.content_bg)
                .border(0.5, t.control_border)
                .hover(t.hover)
                .press(t.selected)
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
            el().key("approval-deny-btn")
                .role("button")
                .h(24.0)
                .px(10.0)
                .radius(12.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    s.approval_decision = ApprovalDecision::Denied;
                })
                .child(text("拒绝").font(t.ty_caption).color(t.text_secondary)),
        );

    card = card.child(actions);
    card
}

fn build_terminal_divider(state: &DesktopState, t: &PigcodeTheme) -> El {
    let open = state.terminal_drawer_open;
    let active = state.active_splitter == Some(SplitterId::Terminal);

    super::divider::Axis::Rows
        .rule(
            t,
            super::divider::handle_key(SplitterId::Terminal),
            open,
            active,
        )
        .key("terminal-splitter-wrap")
}

fn build_terminal_splitter_anchor(open: bool) -> El {
    let mut anchor = el()
        .key("terminal-splitter-anchor")
        .w_full()
        .h(if open { 1.0 } else { 0.0 })
        .min_h(if open { 1.0 } else { 0.0 });

    if open {
        let axis = super::divider::Axis::Rows;
        let pad = super::divider::PAD;
        let hit = axis
            .handle(
                super::divider::handle_key(SplitterId::Terminal),
                "调整底部终端高度",
            )
            .pin(Some(0.), Some(-pad), Some(0.), Some(-pad))
            .on_key(move |s: &mut DesktopState, ev, tx| {
                let Some(delta) = axis.step(ev) else {
                    return false;
                };
                s.set_terminal_frac(s.terminal_drawer_frac - delta / s.main_col_height.max(360.));
                tx.instant();
                true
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
            .cursor(t.interactive_cursor())
            .label(format!("关闭终端 {title}"))
            .size(16.0, 16.0)
            .radius(4.0)
            .center()
            .hover(t.hover)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| s.close_bottom_terminal(seq))
            .child(icon(&icons::CLOSE, 9.5).color(t.text_muted));
        if !selected {
            close_btn = close_btn.group_opacity(0.0, 1.0);
        }

        let mut pill = row()
            .key(format!("bottom-term-tab-{seq}"))
            .role("tab")
            .checked(selected)
            .label(title.clone())
            .help(title.clone())
            .cursor(t.interactive_cursor())
            .h(24.0)
            .max_w(148.0)
            .pl(8.0)
            .pr(4.0)
            .gap(4.0)
            .center_y()
            .radius(6.0)
            .hover_group_pointer()
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .fill(if selected {
                t.surface_active
            } else {
                Color::TRANSPARENT
            })
            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                tx.instant();
                s.select_bottom_terminal(seq);
            })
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
        .fill(t.pane_bg)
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
                .help("新建终端标签")
                .help_above()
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
                .help("收起底部终端")
                .help_above()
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
        el().w_full().grow(1.0).fill(t.pane_bg)
    };

    // Always mounted inside a zero-min clipped container so collapsing/expanding animates
    // height `0 <-> h_frac` on the exact same `PANEL_SPRING` as the composer dock above it.
    let mut drawer = col()
        .key("terminal-drawer")
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.pane_bg)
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

fn build_composer_attach_trigger(key: &'static str, state: &DesktopState, t: &PigcodeTheme) -> El {
    let open = state.composer_attach_menu_open;
    let mut btn = el()
        .key(key)
        .role("button")
        .label("添加图片、文件或快捷命令")
        .help("添加内容")
        .help_above()
        .size(24.0, 24.0)
        .radius(12.0)
        .center()
        .cursor(t.interactive_cursor())
        .fill(if open { t.surface_active } else { t.field_bg })
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(|s: &mut DesktopState| {
            let next = !s.composer_attach_menu_open;
            s.composer_attach_menu_open = next;
            s.project_picker_open = false;
            s.host_picker_open = false;
            s.workdir_picker_open = false;
            s.branch_picker_open = false;
            s.agent_picker_open = false;
            s.model_picker_permission_open = false;
            s.composer_context_popover_open = false;
        })
        .child(icon(&icons::PLUS, 13.0).color(if open {
            t.text_primary
        } else {
            t.text_secondary
        }));
    if !open {
        btn = btn.hover(t.selected);
    }
    btn
}

/// Unified ZCode inline pill styling for all composer `TextArea` editors:
/// transparent chip surface, colored leading vector icon + label, strictly inline on one line.
fn composer_pill_style(t: &PigcodeTheme) -> impl Fn(&str) -> rune::PillStyle + 'static {
    let skill_fg = t.skill_mention_fg;
    let mcp_fg = t.mcp_mention_fg;
    let file_fg = t.file_mention_fg;
    let cmd_fg = t.command_mention_fg;
    let subagent_fg = t.cv_subagent_fg;
    move |id: &str| {
        if id.starts_with("skill:") {
            rune::PillStyle::new()
                .bg(Color::TRANSPARENT)
                .fg(skill_fg)
                .icon(&icons::WAND_SPARKLES)
                .pad_x(2.0)
                .margin_x(2.0)
        } else if id.starts_with("mcp:") {
            rune::PillStyle::new()
                .bg(Color::TRANSPARENT)
                .fg(mcp_fg)
                .icon(&icons::PLUG)
                .pad_x(2.0)
                .margin_x(2.0)
        } else if id.starts_with("subagent:") {
            rune::PillStyle::new()
                .bg(Color::TRANSPARENT)
                .fg(subagent_fg)
                .icon(&icons::BOT)
                .pad_x(2.0)
                .margin_x(2.0)
        } else if id.starts_with("cmd:") {
            rune::PillStyle::new()
                .bg(Color::TRANSPARENT)
                .fg(cmd_fg)
                .icon(&icons::TERMINAL)
                .pad_x(2.0)
                .margin_x(2.0)
        } else if id.starts_with("thread:") {
            rune::PillStyle::new()
                .bg(Color::TRANSPARENT)
                .fg(file_fg)
                .icon(&icons::MESSAGE_SQUARE)
                .pad_x(2.0)
                .margin_x(2.0)
        } else {
            rune::PillStyle::new()
                .bg(Color::TRANSPARENT)
                .fg(file_fg)
                .icon(&icons::FILE_TEXT)
                .pad_x(2.0)
                .margin_x(2.0)
        }
    }
}

/// ZCode-aligned main-chat Subagent permission/approval escalation card
/// (`chat.interactionOrigin.subagent`): surfaces a delegated child's pending human approval or
/// interactive question directly above the main thread composer so users can approve/deny/answer
/// in-place without hunting inside the right Workbench.
fn build_main_subagent_pending_card(
    task: &pigcode_protocol::DelegatedTaskView,
    req: &PendingRequestView,
    t: &PigcodeTheme,
) -> El {
    let cursor = t.interactive_cursor();
    let cid = task.child_thread_id.0.clone();
    let agent_label = display_agent_name(&task.target_agent_id);
    let clean_title = strip_subagent_brand_prefix(&task.title).to_owned();
    let jump_cid = cid.clone();
    let jump_title = clean_title.clone();

    let origin_header = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(icons::agent_brand_icon(
            &task.target_agent_id,
            task.target_instance_id.as_deref(),
            agent_label,
            13.0,
            t,
        ))
        .child(
            text(format!("子代理 · {clean_title}"))
                .font(t.ty_small)
                .color(t.text_muted)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(
            row()
                .key(format!("main-subagent-pending-jump-{}", req.id.0))
                .role("button")
                .label("查看子代理")
                .px(5.0)
                .py(2.0)
                .gap(2.0)
                .center_y()
                .radius(5.0)
                .cursor(cursor)
                .hover(t.hover)
                .press(t.selected)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .press_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    tx.instant();
                    s.open_subagent_tab(&jump_cid, Some(&jump_title));
                })
                .child(text("查看").font(t.ty_small).color(t.text_muted))
                .child(icon(&icons::CHEVRON_RIGHT, 10.5).color(t.text_muted)),
        );

    let mut card = col()
        .key(format!("main-subagent-pending-card-{}", req.id.0))
        .w_full()
        .min_w(0.0)
        .px(14.0)
        .py(11.0)
        .gap(8.0)
        .radius(14.0)
        .fill(t.elevated_bg)
        .border(0.5, t.control_border)
        .child(origin_header);

    match req.kind {
        PendingRequestKind::Approval => {
            let approval = req.approval.as_ref();
            let tool_name = approval.map_or("工具调用", |a| a.tool_name.as_str());
            let title = approval
                .and_then(|a| a.summary.as_deref())
                .filter(|s| !s.trim().is_empty())
                .map(|s| format!("允许 {tool_name}：{s}？"))
                .unwrap_or_else(|| format!("允许执行 {tool_name}？"));
            let detail = approval
                .and_then(|a| a.command.clone())
                .or_else(|| {
                    approval
                        .and_then(|a| a.input.as_ref())
                        .and_then(|v| serde_json::to_string_pretty(v).ok())
                })
                .unwrap_or_default();

            card = card.child(
                text(title)
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .wrap(),
            );
            if !detail.trim().is_empty() {
                card = card.child(
                    el().w_full()
                        .px(10.0)
                        .py(7.0)
                        .radius(8.0)
                        .fill(t.field_bg)
                        .border(0.5, t.hairline)
                        .child(text(detail).font(t.ty_cv_mono).color(t.text_primary).wrap()),
                );
            }

            let cid_once = cid.clone();
            let rid_once = req.id.clone();
            let cid_sess = cid.clone();
            let rid_sess = req.id.clone();
            let cid_deny = cid;
            let rid_deny = req.id.clone();

            let mut buttons = row().gap(6.0).center_y().child(
                el().key(format!("main-subagent-allow-once-{}", req.id.0))
                    .role("button")
                    .h(24.0)
                    .px(12.0)
                    .radius(12.0)
                    .center()
                    .cursor(cursor)
                    .fill(t.primary_bg)
                    .on_press(move |s: &mut DesktopState| {
                        s.respond_subagent_approval(
                            &cid_once,
                            rid_once.clone(),
                            ProtoApprovalDecision::AllowOnce,
                        );
                    })
                    .child(text("允许一次").font(t.ty_caption).color(t.primary_fg)),
            );
            if approval.is_some_and(|a| a.allows_session_grant) {
                buttons = buttons.child(
                    el().key(format!("main-subagent-allow-sess-{}", req.id.0))
                        .role("button")
                        .h(24.0)
                        .px(12.0)
                        .radius(12.0)
                        .center()
                        .cursor(cursor)
                        .fill(t.content_bg)
                        .border(0.5, t.control_border)
                        .hover(t.hover)
                        .press(t.selected)
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .press_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press(move |s: &mut DesktopState| {
                            s.respond_subagent_approval(
                                &cid_sess,
                                rid_sess.clone(),
                                ProtoApprovalDecision::AllowForSession,
                            );
                        })
                        .child(
                            text("这个会话都允许")
                                .font(t.ty_caption)
                                .color(t.text_primary),
                        ),
                );
            }
            buttons = buttons.child(
                el().key(format!("main-subagent-deny-{}", req.id.0))
                    .role("button")
                    .h(24.0)
                    .px(10.0)
                    .radius(12.0)
                    .center()
                    .cursor(cursor)
                    .hover(t.hover)
                    .press(t.selected)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .press_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(move |s: &mut DesktopState| {
                        s.respond_subagent_approval(
                            &cid_deny,
                            rid_deny.clone(),
                            ProtoApprovalDecision::Deny,
                        );
                    })
                    .child(text("拒绝").font(t.ty_caption).color(t.danger)),
            );
            card.child(buttons)
        }
        PendingRequestKind::Question => {
            if let Some(q) = req.questions.as_deref().and_then(|qs| qs.first()) {
                card = card.child(
                    text(q.question.clone())
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .wrap(),
                );
                let mut opts = row().gap(6.0).flex_wrap();
                for (idx, opt) in q.options.iter().enumerate() {
                    let cid_q = cid.clone();
                    let rid_q = req.id.clone();
                    let qid = q.id.clone();
                    let label = opt.label.clone();
                    let label_display = opt.label.clone();
                    opts = opts.child(
                        el().key(format!("main-subagent-qopt-{}-{idx}", req.id.0))
                            .role("button")
                            .h(26.0)
                            .px(11.0)
                            .radius(13.0)
                            .center()
                            .fill(t.content_bg)
                            .border(0.5, t.control_border)
                            .cursor(cursor)
                            .hover(t.hover)
                            .press(t.selected)
                            .hover_motion(Anim::INSTANT, Anim::INSTANT)
                            .press_motion(Anim::INSTANT, Anim::INSTANT)
                            .on_press(move |s: &mut DesktopState| {
                                s.answer_subagent_question(
                                    &cid_q,
                                    rid_q.clone(),
                                    qid.clone(),
                                    label.clone(),
                                );
                            })
                            .child(text(label_display).font(t.ty_caption).color(t.text_primary)),
                    );
                }
                card = card.child(opts);
            }
            card
        }
    }
}

/// ZCode-aligned compact Subagent Activity Status Capsule + anchored Activity Popover
/// (`id="activity"` + `subagent-directory` footer) mounted directly above the active composer
/// whenever the current thread owns cross-agent delegated subagents.
fn build_composer_subagent_capsule(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> Option<El> {
    let HomeView::Thread(tid) = &state.home_view else {
        return None;
    };
    let tasks = state.delegated_tasks_for_thread(tid);
    if tasks.is_empty() {
        return None;
    }

    let cursor = t.interactive_cursor();
    let attention_approval = tasks
        .iter()
        .filter(|d| d.pending_kind == Some(PendingRequestKind::Approval))
        .count();
    let attention_question = tasks
        .iter()
        .filter(|d| d.pending_kind == Some(PendingRequestKind::Question))
        .count();
    let attention_count = attention_approval + attention_question;
    let active_tasks: Vec<&pigcode_protocol::DelegatedTaskView> =
        tasks.iter().filter(|d| !d.status.is_terminal()).collect();
    let ended_tasks: Vec<&pigcode_protocol::DelegatedTaskView> =
        tasks.iter().filter(|d| d.status.is_terminal()).collect();
    let active_count = active_tasks.len();
    let failed_count = ended_tasks
        .iter()
        .filter(|d| d.status == DelegatedTaskStatus::Failed)
        .count();
    let total_count = tasks.len();

    let (primary_label, count_label, label_color) = if attention_approval > 0 {
        ("等待审批", format!("{attention_approval}"), t.warning)
    } else if attention_question > 0 {
        ("等待回答", format!("{attention_question}"), t.warning)
    } else if active_count > 0 {
        ("活跃中", format!("{active_count}"), t.text_primary)
    } else if failed_count > 0 {
        (
            "已结束",
            format!("{total_count} · 失败 {failed_count}"),
            t.danger,
        )
    } else {
        ("已结束", format!("{total_count}"), t.text_primary)
    };

    // Up to 3 distinct target Agent brand icons inside the compact ZCode `KU` capsule.
    let mut seen_agents: Vec<String> = Vec::new();
    let mut avatar_strip = row().gap(3.0).center_y();
    for task in tasks {
        let key = task
            .target_instance_id
            .as_deref()
            .unwrap_or(&task.target_agent_id)
            .to_ascii_lowercase();
        if !seen_agents.contains(&key) {
            seen_agents.push(key);
            avatar_strip = avatar_strip.child(icons::agent_brand_icon(
                &task.target_agent_id,
                task.target_instance_id.as_deref(),
                display_agent_name(&task.target_agent_id),
                13.5,
                t,
            ));
            if seen_agents.len() >= 3 {
                break;
            }
        }
    }

    let is_open = state.composer_subagent_popover_open;
    let capsule_anchor_key = "composer-subagent-capsule-btn";

    let mut capsule_btn = row()
        .key(capsule_anchor_key)
        .role("button")
        .label(format!(
            "展开子代理活动面板（{primary_label} {count_label}）"
        ))
        .h(28.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(999.0)
        .fill(if attention_count > 0 {
            t.warning.alpha(0.10)
        } else if is_open {
            t.selected
        } else {
            t.elevated_bg
        })
        .border(
            0.5,
            if attention_count > 0 {
                t.warning.alpha(0.45)
            } else {
                t.hairline
            },
        )
        .cursor(cursor)
        .press(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(|s: &mut DesktopState| {
            let next = !s.composer_subagent_popover_open;
            s.composer_context_popover_open = false;
            s.composer_attach_menu_open = false;
            s.composer_subagent_popover_open = next;
        })
        .child(avatar_strip)
        .child(text(primary_label).font(t.ty_small).color(label_color))
        .child(
            text(count_label)
                .font(t.ty_small)
                .color(if attention_count > 0 {
                    t.warning
                } else {
                    t.text_muted
                }),
        );
    if !is_open {
        capsule_btn = capsule_btn.hover(if attention_count > 0 {
            t.warning.alpha(0.16)
        } else {
            t.hover
        });
    }
    if active_count > 0 && attention_count == 0 {
        capsule_btn = capsule_btn.child(el().size(5.0, 5.0).radius(2.5).fill(t.warning));
    }

    if is_open {
        let mut list_body = col().w_full().min_w(0.0).px(6.0).py(6.0).gap(4.0);

        if !active_tasks.is_empty() {
            list_body = list_body.child(
                el().px(6.0).py(2.0).child(
                    text(format!("正在运行 · {}", active_tasks.len()))
                        .font(t.ty_small)
                        .color(t.text_muted),
                ),
            );
            for task in &active_tasks {
                let cid = task.child_thread_id.0.clone();
                let stop_cid = cid.clone();
                let clean_title = strip_subagent_brand_prefix(&task.title).to_owned();
                let open_title = clean_title.clone();
                let agent_label = display_agent_name(&task.target_agent_id);
                let depth_prefix = if task.depth > 1 { "↳ " } else { "" };

                let mut meta = agent_label.to_owned();
                if let Some(pending) = task.pending_kind {
                    meta.push_str(match pending {
                        PendingRequestKind::Approval => " · 等待审批",
                        PendingRequestKind::Question => " · 等待回答",
                    });
                } else if let Some(ref act) = task.current_activity
                    && !act.trim().is_empty()
                {
                    meta.push_str(" · ");
                    meta.push_str(act.trim());
                } else if let Some(ms) = task.duration_ms {
                    meta.push_str(" · ");
                    meta.push_str(&format_duration_compact_ms(ms));
                }

                let row_el = row()
                    .key(format!("composer-subagent-pop-row-{}", task.id))
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(6.0)
                    .gap(8.0)
                    .center_y()
                    .radius(8.0)
                    .hover(t.hover)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(
                        row()
                            .role("button")
                            .label(format!("打开子代理：{clean_title}"))
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(7.0)
                            .center_y()
                            .cursor(cursor)
                            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                                tx.instant();
                                s.open_subagent_tab(&cid, Some(&open_title));
                            })
                            .child(icons::agent_brand_icon(
                                &task.target_agent_id,
                                task.target_instance_id.as_deref(),
                                agent_label,
                                14.0,
                                t,
                            ))
                            .child(
                                col()
                                    .grow(1.0)
                                    .shrink()
                                    .min_w(0.0)
                                    .gap(2.0)
                                    .child(
                                        text(format!("{depth_prefix}{clean_title}"))
                                            .font(t.ty_caption)
                                            .color(t.text_primary)
                                            .truncate(),
                                    )
                                    .child(
                                        text(meta)
                                            .font(t.ty_small)
                                            .color(if task.pending_kind.is_some() {
                                                t.warning
                                            } else {
                                                t.text_muted
                                            })
                                            .truncate(),
                                    ),
                            ),
                    )
                    .child(
                        el().key(format!("composer-subagent-pop-stop-{}", task.id))
                            .role("button")
                            .label(format!("停止子代理 {clean_title}"))
                            .h(22.0)
                            .px(6.0)
                            .radius(6.0)
                            .center()
                            .cursor(cursor)
                            .hover(t.hover)
                            .press(t.selected)
                            .hover_motion(Anim::INSTANT, Anim::INSTANT)
                            .press_motion(Anim::INSTANT, Anim::INSTANT)
                            .on_press(move |s: &mut DesktopState| {
                                s.interrupt_subagent(&stop_cid);
                            })
                            .child(text("停止").font(t.ty_small).color(t.danger)),
                    );
                list_body = list_body.child(row_el);
            }
        }

        if !ended_tasks.is_empty() {
            if !active_tasks.is_empty() {
                list_body = list_body.child(hairline(t.hairline).w_full().my(2.0));
            }
            list_body = list_body.child(
                el().px(6.0).py(2.0).child(
                    text(format!("已结束 · {}", ended_tasks.len()))
                        .font(t.ty_small)
                        .color(t.text_muted),
                ),
            );
            for task in &ended_tasks {
                let cid = task.child_thread_id.0.clone();
                let clean_title = strip_subagent_brand_prefix(&task.title).to_owned();
                let open_title = clean_title.clone();
                let agent_label = display_agent_name(&task.target_agent_id);
                let depth_prefix = if task.depth > 1 { "↳ " } else { "" };
                let row_dot = match task.status {
                    DelegatedTaskStatus::Completed => t.success,
                    DelegatedTaskStatus::Failed => t.danger,
                    _ => t.text_muted,
                };
                let mut meta = agent_label.to_owned();
                if task.status == DelegatedTaskStatus::Failed {
                    meta.push_str(" · 失败");
                } else if let Some(ms) = task.duration_ms {
                    meta.push_str(" · ");
                    meta.push_str(&format_duration_compact_ms(ms));
                } else {
                    meta.push_str(" · 已完成");
                }

                list_body = list_body.child(
                    row()
                        .key(format!("composer-subagent-pop-ended-{}", task.id))
                        .role("button")
                        .label(format!("查看子代理：{clean_title}"))
                        .w_full()
                        .min_w(0.0)
                        .px(8.0)
                        .py(6.0)
                        .gap(7.0)
                        .center_y()
                        .radius(8.0)
                        .cursor(cursor)
                        .hover(t.hover)
                        .press(t.selected)
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .press_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                            tx.instant();
                            s.open_subagent_tab(&cid, Some(&open_title));
                        })
                        .child(el().size(6.0, 6.0).radius(3.0).fill(row_dot))
                        .child(icons::agent_brand_icon(
                            &task.target_agent_id,
                            task.target_instance_id.as_deref(),
                            agent_label,
                            13.5,
                            t,
                        ))
                        .child(
                            col()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0)
                                .gap(1.5)
                                .child(
                                    text(format!("{depth_prefix}{clean_title}"))
                                        .font(t.ty_caption)
                                        .color(t.text_primary)
                                        .truncate(),
                                )
                                .child(
                                    text(meta)
                                        .font(t.ty_small)
                                        .color(if task.status == DelegatedTaskStatus::Failed {
                                            t.danger
                                        } else {
                                            t.text_muted
                                        })
                                        .truncate(),
                                ),
                        )
                        .child(icon(&icons::CHEVRON_RIGHT, 11.0).color(t.text_muted)),
                );
            }
        }

        let directory_footer = row()
            .key("composer-subagent-dir-btn")
            .role("button")
            .label("打开子代理目录")
            .w_full()
            .h(34.0)
            .px(12.0)
            .gap(7.0)
            .center_y()
            .cursor(cursor)
            .hover(t.hover)
            .press(t.selected)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                tx.instant();
                s.open_subagent_directory_tab();
            })
            .child(icon(&icons::FORK, 13.0).color(t.text_secondary))
            .child(
                text(format!("子代理目录 · 共 {total_count} 个"))
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.0),
            )
            .child(icon(&icons::CHEVRON_RIGHT, 12.0).color(t.text_muted));

        let popover_body = col()
            .key("composer-subagent-activity-popover")
            .w(344.0)
            .child(
                col()
                    .w_full()
                    .max_h(268.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list_body),
            )
            .child(hairline(t.hairline).w_full())
            .child(directory_footer);

        layer.push(
            scrim::<DesktopState>("composer-subagent-popover-scrim", |s| {
                s.composer_subagent_popover_open = false;
            })
            .fill(Color::TRANSPARENT),
        );
        let surface =
            popover::raised(&t.kit, popover_body, 12.0).on_press(|_: &mut DesktopState| {});
        layer.push(popover::anchored(
            &t.kit,
            surface,
            capsule_anchor_key,
            Placement::TopStart,
            6.0,
        ));
    }

    Some(
        row()
            .key("composer-subagent-status-bar")
            .w_full()
            .min_w(0.0)
            .center_y()
            .gap(8.0)
            .child(capsule_btn),
    )
}

/// Reuse the same compact space in the main, full-screen and new-chat editors.
fn draft_action_bar(state: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    if state.pending_capability_enable.is_some() {
        return build_capability_enable_bar(state, t);
    }
    let count = state.saved_draft_count();
    if count == 0 {
        return None;
    }
    let label = if state.composer.has_content() {
        "切换草稿"
    } else {
        "恢复草稿"
    };
    Some(
        row()
            .w_full()
            .min_w(0.0)
            .h(34.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .child(icon(&icons::PENCIL, 13.0).color(t.text_secondary))
            .child(
                text(format!("另有 {count} 条未发送的草稿"))
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.)
                    .truncate(),
            )
            .child(
                el().key("composer-recover-draft")
                    .role("button")
                    .label(label)
                    .help("切换时保留当前内容，不会自动发送")
                    .cursor(t.interactive_cursor())
                    .px(10.0)
                    .h(26.0)
                    .radius(13.0)
                    .border(0.5, t.control_border)
                    .center()
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                        s.cycle_home_drafts();
                        s.composer.edit.focused = true;
                        tx.focus_when_shown("composer_input", false);
                    })
                    .child(text(label).font(t.ty_caption).color(t.text_primary)),
            ),
    )
}

/// Non-modal enablement confirmation bar mounted directly above the composer when a submission
/// references a currently disabled built-in capability MCP (`computer-use` or `browser-use`).
fn build_capability_enable_bar(state: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    let pending = state.pending_capability_enable.as_ref()?;
    if pending.missing_mcps.is_empty() {
        return None;
    }
    let cursor = t.interactive_cursor();
    let joined_names = pending
        .missing_mcps
        .iter()
        .map(|(_, name)| *name)
        .collect::<Vec<_>>()
        .join("与");
    let message = format!("{joined_names}当前已关闭，是否启用后继续？");

    let enable_btn = el()
        .key("capability-enable-and-send-btn")
        .role("button")
        .label("启用并发送")
        .h(26.0)
        .px(10.0)
        .radius(13.0)
        .center()
        .fill(t.primary_bg)
        .hover(t.primary_bg.alpha(0.88))
        .press(t.primary_bg.alpha(0.76))
        .cursor(cursor)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            s.confirm_pending_capability_enable(true, tx);
        })
        .child(text("启用并发送").font(t.ty_small).color(t.primary_fg));

    let text_only_btn = el()
        .key("capability-send-text-only-btn")
        .role("button")
        .label("仅发送文本")
        .h(26.0)
        .px(10.0)
        .radius(13.0)
        .center()
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .cursor(cursor)
        .hover(t.hover)
        .press(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            s.confirm_pending_capability_enable(false, tx);
        })
        .child(text("仅发送文本").font(t.ty_small).color(t.text_primary));

    let cancel_btn = el()
        .key("capability-enable-cancel-btn")
        .role("button")
        .label("取消")
        .h(26.0)
        .px(8.0)
        .radius(13.0)
        .center()
        .cursor(cursor)
        .hover(t.hover)
        .press(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            s.cancel_pending_capability_enable(tx);
        })
        .child(text("取消").font(t.ty_small).color(t.text_secondary));

    Some(
        row()
            .key("composer-capability-enable-bar")
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .py(8.0)
            .gap(8.0)
            .center_y()
            .radius(12.0)
            .fill(t.field_bg)
            .border(0.5, t.control_border)
            .child(icon(&icons::INFO_CIRCLE, 14.0).color(t.warning))
            .child(
                text(message)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .wrap(),
            )
            .child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(enable_btn)
                    .child(text_only_btn)
                    .child(cancel_btn),
            ),
    )
}

fn mount_composer_attach_menu(
    state: &DesktopState,
    t: &PigcodeTheme,
    anchor_key: &'static str,
    layer: &mut Vec<El>,
) {
    if !state.composer_attach_menu_open {
        return;
    }

    let cursor = t.interactive_cursor();
    let command_enabled = state.composer.edit.text.trim().is_empty();

    let section_header = |key: &'static str, title: &'static str| {
        row()
            .key(key)
            .w_full()
            .h(26.0)
            .px(10.0)
            .center_y()
            .child(text(title).font(t.ty_small).color(t.text_muted))
    };

    let add_image_item = row()
        .key("composer-attach-image")
        .role("menuitem")
        .w_full()
        .h(32.0)
        .my(1.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(10.0)
        .cursor(cursor)
        .hover(t.hover)
        .press(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            s.composer_attach_menu_open = false;
            let options = FileDialogOptions {
                title: "选择图片附件".into(),
                ..Default::default()
            }
            .filter("图片", &["png", "jpg", "jpeg", "webp", "gif"]);
            tx.pick_files(options, |s: &mut DesktopState, result, tx| match result {
                Ok(Some(handles)) => {
                    let was_expanded = s.composer.is_expanded(false);
                    let added = s.attach_picked_file_handles(handles);
                    if added > 0 && s.composer.is_expanded(false) != was_expanded {
                        tx.focus_when_shown("composer_input", false);
                    }
                }
                Ok(None) => {}
                Err(err) => s.show_toast(format!("打开文件选择器失败：{err}")),
            });
        })
        .child(icon(&icons::FILE_IMAGE, 14.0).color(t.text_secondary))
        .child(
            text("添加图片")
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.0),
        )
        .child(text("⌘V").font(t.ty_small).color(t.text_muted));

    let mention_item = row()
        .key("composer-attach-mention")
        .role("menuitem")
        .w_full()
        .h(32.0)
        .my(1.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(10.0)
        .cursor(cursor)
        .hover(t.hover)
        .press(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            s.composer_attach_menu_open = false;
            s.trigger_composer_mention(tx);
        })
        .child(icon(&icons::FILE_TEXT, 14.0).color(t.text_secondary))
        .child(
            text("引用文件或会话")
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.0),
        )
        .child(text("@").font(t.ty_small).color(t.text_muted));

    let mut command_item = row()
        .key("composer-attach-command")
        .role("menuitem")
        .w_full()
        .h(32.0)
        .my(1.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(10.0)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .child(icon(&icons::TERMINAL, 14.0).color(if command_enabled {
            t.text_secondary
        } else {
            t.text_muted
        }))
        .child(
            text("选择命令与技能")
                .font(t.ty_ui)
                .color(if command_enabled {
                    t.text_primary
                } else {
                    t.text_muted
                })
                .grow(1.0),
        )
        .child(text("/").font(t.ty_small).color(t.text_muted));

    if command_enabled {
        command_item = command_item
            .cursor(cursor)
            .hover(t.hover)
            .press(t.selected)
            .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                s.composer_attach_menu_open = false;
                s.trigger_composer_command(tx);
            });
    } else {
        command_item = command_item.opacity(0.5);
    }

    let skill_item = row()
        .key("composer-attach-skill")
        .role("menuitem")
        .w_full()
        .h(32.0)
        .my(1.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(10.0)
        .cursor(cursor)
        .hover(t.hover)
        .press(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            s.composer_attach_menu_open = false;
            s.trigger_composer_skill(tx);
        })
        .child(icon(&icons::WAND_SPARKLES, 14.0).color(t.text_secondary))
        .child(
            text("选择技能")
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.0),
        )
        .child(text("$").font(t.ty_small).color(t.text_muted));

    let footer_hint = row()
        .key("composer-attach-hint")
        .w_full()
        .px(10.0)
        .py(7.0)
        .center_y()
        .child(
            text("@ 引用上下文 · / 选择能力 · $ 选择技能")
                .font(t.ty_small)
                .color(t.text_muted),
        );

    let list = col()
        .w_full()
        .padding(4.0)
        .gap(0.0)
        .child(section_header("composer-attach-section-add", "添加"))
        .child(add_image_item)
        .child(section_header(
            "composer-attach-section-shortcuts",
            "快捷入口",
        ))
        .child(mention_item)
        .child(command_item)
        .child(skill_item);

    let body = col()
        .key("composer-attach-menu")
        .w(248.0)
        .gap(0.0)
        .child(list)
        .child(hairline(t.hairline).w_full())
        .child(footer_hint);

    layer.push(
        scrim::<DesktopState>("composer-attach-menu-scrim", |s| {
            s.composer_attach_menu_open = false;
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, body, 14.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        anchor_key,
        Placement::TopStart,
        6.0,
    ));
}

fn composer_notice_row(
    key: &'static str,
    state: &DesktopState,
    t: &PigcodeTheme,
    color: Color,
    message: String,
    actions: El,
) -> El {
    let label =
        status_dot_label(Some(color), message, t.text_primary, t).key(format!("{key}-message"));
    let compact = super::transcript::effective_transcript_stage_width(state) < 650.0;
    let body = if compact {
        col().gap(4.0).child(label.w_full()).child(actions)
    } else {
        row()
            .gap(10.0)
            .center_y()
            .child(label.grow(1.0).shrink())
            .child(actions)
    };
    body.key(key)
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(7.0)
        .radius(12.0)
        .fill(t.field_bg)
        .border(0.5, t.hairline)
}

fn build_composer_quota_banner(state: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    let warn = state.active_composer_quota_warning()?;
    let now_ms = crate::state::now_unix_ms();
    let countdown = warn
        .resets_at_ms
        .and_then(|ms| format_reset_countdown(ms, now_ms));
    let dot_color = if warn.used_percent >= 99.5 {
        t.danger
    } else {
        t.warning
    };
    let msg = if warn.used_percent >= 99.5 {
        match countdown {
            Some(cd) => format!(
                "{}「{}」配额已用尽（{}）",
                warn.instance_name, warn.window_label, cd
            ),
            None => format!("{}「{}」配额已用尽", warn.instance_name, warn.window_label),
        }
    } else {
        let rem = format_remaining_percent(warn.used_percent);
        match countdown {
            Some(cd) => format!(
                "{}「{}」配额即将耗尽（剩余 {} · {}）",
                warn.instance_name, warn.window_label, rem, cd
            ),
            None => format!(
                "{}「{}」配额即将耗尽（剩余 {}）",
                warn.instance_name, warn.window_label, rem
            ),
        }
    };

    let cursor = t.interactive_cursor();
    let dismiss_key = warn.dismiss_key;
    let mut actions = row().gap(6.0).center_y().min_w(0.0).flex_wrap();
    if let Some((target_id, target_name)) = warn.switch_target {
        let btn_label = format!("切换到 {target_name}");
        actions = actions.child(instant_interactive(
            row()
                .key("composer-quota-switch-btn")
                .role("button")
                .label(btn_label.clone())
                .cursor(cursor)
                .h(26.0)
                .max_w(220.0)
                .shrink()
                .min_w(0.0)
                .px(10.0)
                .center_y()
                .radius(13.0)
                .fill(t.content_bg)
                .border(0.5, t.control_border)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.switch_composer_to_quota_sibling(&target_id, &target_name);
                })
                .child(
                    text(btn_label)
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                ),
        ));
    }
    actions = actions
        .child(instant_interactive(
            el().key("composer-quota-open-usage-btn")
                .role("button")
                .label("查看用量")
                .cursor(cursor)
                .h(26.0)
                .px(8.0)
                .radius(6.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    s.open_usage_page();
                })
                .child(
                    text("查看用量 →")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
        ))
        .child(instant_interactive(
            el().key("composer-quota-dismiss-btn")
                .role("button")
                .label("关闭配额提示")
                .cursor(cursor)
                .size(24.0, 24.0)
                .radius(6.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.dismiss_composer_quota_banner(dismiss_key.clone());
                })
                .child(icon(&icons::CLOSE, 12.0).color(t.text_muted)),
        ));

    Some(composer_notice_row(
        "composer-quota-banner",
        state,
        t,
        dot_color,
        msg,
        actions,
    ))
}

fn build_draft_fallback_banner(state: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    let notice = state.active_draft_fallback_notice()?;
    let cursor = t.interactive_cursor();
    let msg = format!(
        "{}「{}」额度已满，已自动回退到 {}",
        notice.from_display_name, notice.window_label, notice.to_display_name
    );
    let actions = row()
        .gap(6.0)
        .center_y()
        .child(instant_interactive(
            el().key("composer-fallback-open-usage-btn")
                .role("button")
                .label("查看用量")
                .cursor(cursor)
                .h(26.0)
                .px(8.0)
                .radius(6.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    s.open_usage_page();
                })
                .child(
                    text("查看用量 →")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
        ))
        .child(instant_interactive(
            el().key("composer-fallback-dismiss-btn")
                .role("button")
                .label("关闭回退提示")
                .cursor(cursor)
                .size(24.0, 24.0)
                .radius(6.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    s.dismiss_draft_fallback_notice();
                })
                .child(icon(&icons::CLOSE, 12.0).color(t.text_muted)),
        ));
    Some(composer_notice_row(
        "composer-fallback-banner",
        state,
        t,
        t.warning,
        msg,
        actions,
    ))
}

fn build_composer_drop_hint(t: &PigcodeTheme) -> El {
    row()
        .key("composer-drop-hint")
        .w_full()
        .px(10.0)
        .py(6.0)
        .gap(6.0)
        .center_y()
        .radius(8.0)
        .fill(t.field_bg)
        .border(0.5, t.hairline)
        .child(icon(&icons::FILE_IMAGE, 13.0).color(t.text_secondary))
        .child(
            text("松开以添加图片附件")
                .font(t.ty_caption)
                .color(t.text_secondary),
        )
}

fn build_composer_skills_strip(state: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    if state.composer.pending_skills.is_empty()
        && state.composer.pending_mcps.is_empty()
        && state.composer.pending_kb_mentions.is_empty()
    {
        return None;
    }
    let cursor = t.interactive_cursor();
    let mut strip = row()
        .key("composer-skills-strip")
        .w_full()
        .gap(6.0)
        .py(2.0)
        .center_y()
        .flex_wrap()
        .instant_changes();

    for skill in &state.composer.pending_skills {
        let skill_id_open = skill.id.clone();
        let skill_id_remove = skill.id.clone();
        let display_body = state.composer.skill_chip_display_body(skill);
        let tooltip = state
            .composer
            .available_skills
            .iter()
            .find(|s| s.id == skill.id)
            .map(|s| s.description.clone())
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| format!("点击查看 Skill「{display_body}」"));

        let remove_btn = el()
            .key(format!("composer-skill-remove-{}", skill.id))
            .role("button")
            .label(format!("移除 Skill {display_body}"))
            .help("移除 Skill")
            .help_above()
            .size(16.0, 16.0)
            .radius(8.0)
            .center()
            .cursor(cursor)
            .transition(Transition::none())
            .hover(t.selected)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| {
                let _ = s.composer.remove_pending_skill(&skill_id_remove);
            })
            .child(icon(&icons::CLOSE, 9.5).color(t.text_muted));

        let chip = row()
            .key(format!("composer-skill-chip-{}", skill.id))
            .role("button")
            .label(format!("skill:{display_body}"))
            .help(tooltip)
            .help_above()
            .h(24.0)
            .pl(8.0)
            .pr(4.0)
            .gap(5.0)
            .center_y()
            .radius(12.0)
            .fill(t.field_bg)
            .border(0.5, t.hairline)
            .cursor(cursor)
            .transition(Transition::none())
            .hover(t.hover)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| {
                s.open_settings(crate::state::SettingsSection::Skills);
                s.open_skill_detail(&skill_id_open);
            })
            .child(icon(&icons::WAND_SPARKLES, 12.0).color(t.skill_mention_fg))
            .child(
                text(display_body)
                    .font(t.ty_caption)
                    .color(t.skill_mention_fg),
            )
            .child(remove_btn);

        strip = strip.child(chip);
    }

    for mcp in &state.composer.pending_mcps {
        let mcp_id_remove = mcp.id.clone();
        let display_label = mcp.display_label.clone();

        let remove_btn = el()
            .key(format!("composer-mcp-remove-{}", mcp.id))
            .role("button")
            .label(format!("移除 MCP {display_label}"))
            .help("移除 MCP")
            .help_above()
            .size(16.0, 16.0)
            .radius(8.0)
            .center()
            .cursor(cursor)
            .transition(Transition::none())
            .hover(t.selected)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| {
                let _ = s.composer.remove_pending_mcp(&mcp_id_remove);
            })
            .child(icon(&icons::CLOSE, 9.5).color(t.text_muted));

        let chip = row()
            .key(format!("composer-mcp-chip-{}", mcp.id))
            .role("button")
            .label(format!("mcp:{display_label}"))
            .help(format!(
                "发送时将提示 Agent 优先调用 MCP「{display_label}」"
            ))
            .help_above()
            .h(24.0)
            .pl(8.0)
            .pr(4.0)
            .gap(5.0)
            .center_y()
            .radius(12.0)
            .fill(t.field_bg)
            .border(0.5, t.hairline)
            .cursor(cursor)
            .transition(Transition::none())
            .hover(t.hover)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(|s: &mut DesktopState| {
                s.open_settings(crate::state::SettingsSection::Mcp);
            })
            .child(icon(&icons::PLUG, 12.0).color(t.mcp_mention_fg))
            .child(
                text(display_label)
                    .font(t.ty_caption)
                    .color(t.mcp_mention_fg),
            )
            .child(remove_btn);

        strip = strip.child(chip);
    }

    for kb_ref in &state.composer.pending_kb_mentions {
        let ref_id_remove = kb_ref.id.clone();
        let display_label = if kb_ref.kind == crate::composer::KbMentionKind::Note {
            let scope = match kb_ref.anchor.as_deref() {
                Some(a) if a.starts_with('#') => "章节 · ",
                Some(_) => "段落 · ",
                None => "",
            };
            format!("{} · {scope}{}", kb_ref.kb_name, kb_ref.display_label)
        } else {
            kb_ref.display_label.clone()
        };
        let prefix = kb_ref.kind.prefix();
        let glyph = match kb_ref.kind {
            crate::composer::KbMentionKind::Kb => &crate::ui::kb::ICON_BOOK_OPEN,
            crate::composer::KbMentionKind::Note => &icons::FILE_TEXT,
            crate::composer::KbMentionKind::Folder => &icons::FOLDER,
            crate::composer::KbMentionKind::Tag => &crate::ui::kb::ICON_TAG,
            crate::composer::KbMentionKind::Type => &crate::ui::kb::ICON_TABLE,
        };
        let reference = kb_ref.clone();

        let remove_btn = el()
            .key(format!("composer-kb-remove-{}", kb_ref.id))
            .role("button")
            .label(format!("移除知识库引用 {prefix}{display_label}"))
            .help("移除引用")
            .help_above()
            .size(16.0, 16.0)
            .radius(8.0)
            .center()
            .cursor(cursor)
            .transition(Transition::none())
            .hover(t.selected)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| {
                let _ = s.composer.remove_pending_kb_mention(&ref_id_remove);
            })
            .child(icon(&icons::CLOSE, 9.5).color(t.text_muted).a11y_hidden());

        let chip = row()
            .key(format!("composer-kb-chip-{}", kb_ref.id))
            .role("button")
            .label(format!("{prefix}{display_label}"))
            .help(kb_ref.description.clone())
            .help_above()
            .h(24.0)
            .pl(8.0)
            .pr(4.0)
            .gap(5.0)
            .center_y()
            .radius(12.0)
            .fill(t.field_bg)
            .border(0.5, t.hairline)
            .cursor(cursor)
            .transition(Transition::none())
            .hover(t.hover)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| {
                s.kb_open_mention(&reference);
            })
            .child(icon(glyph, 11.5).color(t.text_secondary).a11y_hidden())
            .child(
                row()
                    .gap(0.0)
                    .center_y()
                    .child(text(prefix).font(t.ty_caption).color(t.text_muted))
                    .child(
                        text(display_label)
                            .font(t.ty_caption)
                            .color(t.text_primary)
                            .truncate()
                            .max_w(180.0),
                    ),
            )
            .child(remove_btn);

        strip = strip.child(chip);
    }

    Some(strip)
}

fn build_composer_attachments_strip(state: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    if state.composer.pending_images.is_empty() {
        return None;
    }
    let cursor = t.interactive_cursor();
    let mut strip = row()
        .key("composer-attachments-strip")
        .w_full()
        .gap(8.0)
        .py(2.0)
        .center_y()
        .scroll_x()
        .instant_changes();

    for draft in &state.composer.pending_images {
        let local_id = draft.local_id;
        let thumb_content = if let Some(img) = state.composer_image_handles.get(&local_id)
            && img.is_ready()
        {
            el().w_full()
                .h_full()
                .pixels_fit(img.pixels(), SurfaceFit::Fill)
        } else {
            el().w_full()
                .h_full()
                .center()
                .child(icon(&icons::FILE_IMAGE, 18.0).color(t.text_muted))
        };

        let remove_btn = el()
            .key(format!("composer-img-remove-{local_id}"))
            .role("button")
            .label(format!("移除 {}", draft.file_name))
            .help("移除图片")
            .help_above()
            .pin(None, Some(3.0), Some(3.0), None)
            .size(18.0, 18.0)
            .radius(9.0)
            .center()
            .fill(Color::BLACK.alpha(0.65))
            .hover(Color::BLACK.alpha(0.84))
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .cursor(cursor)
            .on_press(move |s: &mut DesktopState| {
                s.remove_composer_image(local_id);
            })
            .child(icon(&icons::CLOSE, 9.5).color(Color::WHITE));

        let tile = el()
            .key(format!("composer-img-tile-{local_id}"))
            .role("button")
            .label(format!("预览 {}", draft.file_name))
            .help(draft.file_name.clone())
            .help_above()
            .size(56.0, 56.0)
            .radius(8.0)
            .fill(t.field_bg)
            .border(0.5, t.hairline)
            .clip_rounded(8.0)
            .cursor(cursor)
            .on_press(move |s: &mut DesktopState| {
                s.open_image_lightbox_for_draft(local_id);
            })
            .child(thumb_content)
            .child(remove_btn);

        strip = strip.child(tile);
    }

    Some(strip)
}

fn build_composer_controls(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    mount_composer_attach_menu(state, t, "new-composer-attach", layer);
    let mut bar = row()
        .w_full()
        .center_y()
        .gap(6.0)
        .child(build_composer_attach_trigger(
            "new-composer-attach",
            state,
            t,
        ));
    if let Some(cua_btn) =
        build_composer_cua_entry_btn("new-composer-cua-entry-btn", false, state, t)
    {
        bar = bar.child(cua_btn);
    }
    bar.child(el().grow(1.0))
        .child(build_agent_and_send_cluster(state, t, layer))
}

/// ZCode-aligned Composer Computer Use quick entry button (`电脑操作`).
///
/// Rendered only on local macOS/Windows workspaces when both `builtin:computer-use` and
/// `settings.show_cua_composer_entry` are enabled. Clicking jumps straight to
/// `Settings → 电脑控制`; disabled while a run is active.
fn build_composer_cua_entry_btn(
    key: &'static str,
    compact: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> Option<El> {
    if !cfg!(any(target_os = "macos", target_os = "windows")) {
        return None;
    }
    if state.is_active_workspace_remote() {
        return None;
    }
    if !state.settings.show_cua_composer_entry {
        return None;
    }
    let target_host = state.active_thread_host_id();
    if !state.is_builtin_mcp_enabled_on_host(&target_host, "builtin:computer-use") {
        return None;
    }

    let busy = state.is_active_thread_running();
    let perms_missing = state
        .workbench
        .computer_use_pane
        .permissions
        .as_ref()
        .is_some_and(|p| {
            !matches!(
                p.accessibility,
                pigcode_computer_use::PermissionState::Granted
                    | pigcode_computer_use::PermissionState::NotApplicable
            ) || !matches!(
                p.screen_capture,
                pigcode_computer_use::PermissionState::Granted
                    | pigcode_computer_use::PermissionState::NotApplicable
            )
        });
    let tooltip = if busy {
        "会话进行中，暂不可修改电脑控制设置"
    } else if perms_missing {
        "缺少系统权限，点击完成授权"
    } else {
        "电脑操作已就绪 · 点击管理电脑控制设置"
    };
    let fg = if busy { t.text_muted } else { t.text_secondary };

    let mut btn = row()
        .key(key)
        .role("button")
        .label("电脑操作")
        .help(tooltip)
        .help_above()
        .center()
        .radius(8.0)
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT);

    if compact || super::transcript::effective_transcript_stage_width(state) < 420.0 {
        btn = btn
            .size(26.0, 26.0)
            .child(icon(&icons::MONITOR_COG, 14.0).color(fg));
    } else {
        btn = btn
            .h(26.0)
            .px(7.0)
            .gap(5.0)
            .child(icon(&icons::MONITOR_COG, 14.0).color(fg))
            .child(text("电脑操作").font(t.ty_caption).color(fg));
    }

    if !busy {
        btn = btn
            .cursor(t.interactive_cursor())
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| {
                s.open_settings(crate::state::SettingsSection::ComputerUse);
            });
    }

    Some(btn)
}

fn build_agent_and_send_cluster(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let agent_selector = build_composer_agent_selector(state, t, layer);
    let context_chip = build_composer_context_indicator(state, t, layer);
    let can_send = state.composer.has_content();

    let action_btn = if state.is_active_thread_running() {
        let stop_btn = el()
            .key("composer-stop-btn")
            .role("button")
            .label("停止运行")
            .help("停止运行")
            .help_above()
            .size(24.0, 24.0)
            .radius(12.0)
            .center()
            .cursor(t.interactive_cursor())
            .fill(t.primary_bg)
            .on_press(|s: &mut DesktopState| s.interrupt_active_run())
            .child(el().size(8.0, 8.0).radius(2.0).fill(t.primary_fg));
        if can_send {
            let (pill_label, pill_help) = match state.settings.running_send_mode {
                RunningSendMode::Queue => ("排队", "加入待发队列（Enter）· ⌘↩ 立即插话"),
                RunningSendMode::Steer => ("插话", "立即插话纠偏（Enter）· ⌘↩ 加入排队"),
            };
            let running_send_btn = instant_interactive(
                row()
                    .key("composer-running-send-btn")
                    .role("button")
                    .label(pill_help)
                    .help(pill_help)
                    .help_above()
                    .h(24.0)
                    .px(9.0)
                    .gap(4.0)
                    .radius(12.0)
                    .center()
                    .cursor(t.interactive_cursor())
                    .fill(t.content_bg)
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press_tx(|s: &mut DesktopState, tx| s.submit_composer_live_tx(tx))
                    .children(
                        (super::transcript::effective_transcript_stage_width(state) >= 460.0)
                            .then(|| icon(&icons::ARROW_UP, 11.0).color(t.text_primary)),
                    )
                    .child(text(pill_label).font(t.ty_caption).color(t.text_primary)),
            );
            row()
                .gap(5.0)
                .center_y()
                .child(running_send_btn)
                .child(stop_btn)
        } else {
            stop_btn
        }
    } else if can_send {
        el().key("composer-send-btn")
            .role("button")
            .label("发送")
            .help("发送")
            .help_above()
            .size(24.0, 24.0)
            .radius(12.0)
            .center()
            .cursor(t.interactive_cursor())
            .fill(t.primary_bg)
            .on_press_tx(|s: &mut DesktopState, tx| s.submit_composer_tx(tx))
            .child(icon(&icons::ARROW_UP, 13.0).color(t.primary_fg))
    } else {
        el().key("composer-send-btn")
            .role("button")
            .label("发送")
            .help("发送")
            .help_above()
            .size(24.0, 24.0)
            .radius(12.0)
            .center()
            .fill(t.selected)
            .on_press_tx(|s: &mut DesktopState, tx| s.submit_composer_tx(tx))
            .child(icon(&icons::ARROW_UP, 13.0).color(t.text_muted))
    };

    let mut cluster = row()
        .shrink()
        .min_w(0.0)
        .gap(5.0)
        .center_y()
        .child(agent_selector);
    if let Some(chip) = context_chip {
        cluster = cluster.child(chip);
    }
    cluster.child(action_btn)
}

fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        let m = tokens as f64 / 1_000_000.0;
        if (m - m.round()).abs() < 0.005 {
            format!("{:.0}M", m.round())
        } else {
            format!("{m:.2}M")
        }
    } else if tokens >= 1_000 {
        let k = tokens as f64 / 1_000.0;
        if k >= 100.0 || (k - k.round()).abs() < 0.05 {
            format!("{:.0}K", k.round())
        } else {
            format!("{k:.1}K")
        }
    } else {
        tokens.to_string()
    }
}

fn format_context_window_cap(window: u64) -> String {
    match window {
        1_047_576 | 1_048_576 | 1_050_000 => "1M".to_owned(),
        262_144 => "256K".to_owned(),
        131_072 => "128K".to_owned(),
        204_800 => "200K".to_owned(),
        w if w >= 1_000_000 && w.is_multiple_of(1_000_000) => format!("{}M", w / 1_000_000),
        w if w >= 1_000 && w.is_multiple_of(1_000) => format!("{}K", w / 1_000),
        other => format_compact_tokens(other),
    }
}

fn format_context_usd(cost: f64) -> String {
    if cost >= 1.0 {
        format!("${cost:.2}")
    } else if cost >= 0.01 {
        format!("${cost:.3}")
    } else {
        format!("${cost:.4}")
    }
}

fn build_context_ring_icon(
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
            let frac = (clamped / 100.0).max(0.04);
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

fn build_composer_context_indicator(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> Option<El> {
    let usage = state.active_thread_context_usage()?;
    let open = state.composer_context_popover_open;
    let reminder = state.idle_compaction_reminder(crate::state::now_unix_ms());

    let used_pct = usage
        .context_window
        .filter(|&w| w > 0)
        .map(|w| ((usage.context_used_tokens as f64 / w as f64) * 100.0).clamp(0.0, 100.0));

    let accent_color = match used_pct {
        Some(p) if p >= 85.0 => t.danger,
        Some(p) if p >= 70.0 => t.warning,
        _ if open => t.text_primary,
        _ => t.text_secondary,
    };
    let track_color = t.text_muted.alpha(if t.dark { 0.28 } else { 0.22 });
    let ring = build_context_ring_icon(used_pct.map(|p| p as f32), accent_color, track_color, 13.0);

    let chip_label = match used_pct {
        _ if reminder.is_some() => "建议压缩".into(),
        Some(p) if p > 0.0 && p < 1.0 => "<1%".to_owned(),
        Some(p) => format!("{:.0}%", p.round()),
        None => format_compact_tokens(usage.context_used_tokens),
    };

    let mut chip = row()
        .key("composer-context-chip")
        .role("button")
        .label("查看当前会话上下文详情")
        .help(if reminder.is_some() {
            "此 Claude 会话已空闲一段时间。可压缩上下文，或保留当前历史。"
        } else {
            "当前会话上下文详情"
        })
        .help_above()
        .h(26.0)
        .px(6.0)
        .gap(4.0)
        .center_y()
        .radius(13.0)
        .cursor(t.interactive_cursor())
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .fill(if open { t.selected } else { Color::TRANSPARENT })
        .on_press(|s: &mut DesktopState| {
            let next = !s.composer_context_popover_open;
            s.composer_context_popover_open = next;
            s.agent_picker_open = false;
            s.model_picker_permission_open = false;
            s.composer_attach_menu_open = false;
            s.project_picker_open = false;
            s.host_picker_open = false;
            s.workdir_picker_open = false;
            s.branch_picker_open = false;
            s.thread_details_popover_open = false;
        })
        .child(ring);
    if super::transcript::effective_transcript_stage_width(state) < 460.0 {
        chip = chip.help(format!("上下文 · {chip_label}"));
    } else {
        chip = chip.child(text(chip_label).font(t.ty_cv_mono_sm).color(accent_color));
    }
    if !open {
        chip = chip.hover(t.hover).press(t.selected);
    }

    if open {
        let active_agent_id = state
            .active_thread_agent_option()
            .map(|opt| opt.agent_id)
            .or_else(|| state.active_thread().map(|th| th.agent_id.clone()));
        let supports_compact_instructions = active_agent_id
            .as_deref()
            .is_some_and(|aid| aid.eq_ignore_ascii_case("claude"));
        mount_composer_context_popover(
            &usage,
            used_pct,
            state.is_active_thread_running(),
            supports_compact_instructions,
            reminder.is_some(),
            t,
            layer,
        );
    }

    Some(chip)
}

fn build_segmented_context_bar(
    usage: &ThreadContextUsage,
    context_window: u64,
    colors: [Color; 4],
    height: f32,
) -> El {
    let [
        cache_read_color,
        cache_write_color,
        fresh_color,
        track_color,
    ] = colors;
    let win = context_window.max(1) as f32;
    let total_frac = (usage.context_used_tokens as f32 / win).clamp(0.0, 1.0);
    let breakdown_sum = usage
        .last_cache_read_tokens
        .saturating_add(usage.last_cache_creation_tokens)
        .saturating_add(usage.last_input_tokens);
    let (cr_share, cw_share, fi_share) = if breakdown_sum > 0 {
        let denom = breakdown_sum as f32;
        (
            usage.last_cache_read_tokens as f32 / denom,
            usage.last_cache_creation_tokens as f32 / denom,
            usage.last_input_tokens as f32 / denom,
        )
    } else {
        (0.0, 0.0, 1.0)
    };
    rune::canvas_with(move |size, _scale| {
        let w = size[0].max(1.0);
        let h = size[1].max(1.0);
        let r = h * 0.5;
        let mut shape = Shape::new().rounded_rect([0.0, 0.0, w, h], r, track_color);
        let fill_w = (w * total_frac).clamp(0.0, w);
        if fill_w <= 0.5 {
            return shape;
        }
        let eff_w = fill_w.max(h.min(w));
        let mut segs: Vec<(f32, Color)> = Vec::with_capacity(3);
        if cr_share > 0.0001 {
            segs.push((cr_share, cache_read_color));
        }
        if cw_share > 0.0001 {
            segs.push((cw_share, cache_write_color));
        }
        if fi_share > 0.0001 || segs.is_empty() {
            segs.push((fi_share.max(0.01), fresh_color));
        }
        let mut x = 0.0_f32;
        let seg_count = segs.len();
        for (idx, (share, color)) in segs.into_iter().enumerate() {
            let remaining = (eff_w - x).max(0.0);
            if remaining <= 0.25 {
                break;
            }
            let seg_w = if idx + 1 == seg_count {
                remaining
            } else {
                (eff_w * share).max(2.0).min(remaining)
            };
            if idx == 0 && seg_count == 1 {
                shape = shape.rounded_rect([0.0, 0.0, seg_w, h], r, color);
            } else if idx == 0 {
                shape = shape.rounded_rect([0.0, 0.0, (seg_w + r).min(eff_w), h], r, color);
                if seg_w < eff_w {
                    shape = shape.rect(
                        [seg_w.max(r), 0.0, r.min((eff_w - seg_w).max(0.0)), h],
                        track_color,
                    );
                }
            } else if idx + 1 == seg_count {
                shape = shape.rounded_rect([x, 0.0, seg_w, h], r, color);
                if x > 0.0 {
                    shape = shape.rect([x, 0.0, r.min(seg_w), h], color);
                }
            } else {
                shape = shape.rect([x, 0.0, seg_w, h], color);
            }
            x += seg_w;
        }
        shape
    })
    .w_full()
    .h(height)
    .a11y_hidden()
}

fn mount_composer_context_popover(
    usage: &ThreadContextUsage,
    used_pct: Option<f64>,
    is_running: bool,
    supports_compact_instructions: bool,
    show_idle_choice: bool,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let status_color = match used_pct {
        Some(p) if p >= 85.0 => t.danger,
        Some(p) if p >= 70.0 => t.warning,
        _ => t.text_primary,
    };
    let fresh_bar_color = match used_pct {
        Some(p) if p >= 85.0 => t.danger,
        Some(p) if p >= 70.0 => t.warning,
        _ => t.code_syntax.info,
    };
    let cache_read_color = t.success.alpha(if t.dark { 0.88 } else { 0.82 });
    let cache_write_color = t.warning.alpha(if t.dark { 0.85 } else { 0.82 });
    let track_color = t.text_muted.alpha(if t.dark { 0.22 } else { 0.16 });

    let pct_str = used_pct.map(|p| {
        if p > 0.0 && p < 1.0 {
            "<1%".to_owned()
        } else if p < 10.0 {
            format!("{p:.1}%")
        } else {
            format!("{:.0}%", p.round())
        }
    });

    // Header row: 「上下文」 + 「已用 X%」 + 「1M 上限」 cap pill (OpenBot-aligned).
    let mut header = row().w_full().min_w(0.0).center_y().gap(6.0).child(
        text("当前上下文")
            .font(t.ty_ui_medium)
            .color(t.text_primary),
    );
    if let Some(ref pct) = pct_str {
        header = header.child(
            el().px(5.5)
                .py(1.5)
                .radius(4.0)
                .fill(status_color.alpha(if t.dark { 0.16 } else { 0.10 }))
                .child(
                    text(format!("已用 {pct}"))
                        .font(t.ty_small)
                        .color(status_color),
                ),
        );
    }
    header = header.child(el().grow(1.0).shrink().min_w(0.0));
    if let Some(win) = usage.context_window.filter(|&w| w > 0) {
        header = header.child(
            el().px(5.0).py(1.5).radius(4.0).fill(t.field_bg).child(
                text(format!("{} 上限", format_context_window_cap(win)))
                    .font(t.ty_small)
                    .color(t.text_muted),
            ),
        );
    }

    let hero_left = match usage.context_window.filter(|&w| w > 0) {
        Some(win) => format!(
            "{} / {}",
            format_compact_tokens(usage.context_used_tokens),
            format_context_window_cap(win)
        ),
        None => format!(
            "{} tokens",
            format_compact_tokens(usage.context_used_tokens)
        ),
    };
    let mut hero_row = row().w_full().min_w(0.0).center_y().gap(8.0).child(
        text(hero_left)
            .font(t.ty_ui_semibold)
            .color(t.text_primary)
            .grow(1.0)
            .shrink()
            .min_w(0.0),
    );
    if let Some(model) = usage
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        hero_row = hero_row.child(text(model).font(t.ty_small).color(t.text_muted).truncate());
    }

    let mut summary_sec = col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(header)
        .child(hero_row);
    if let Some(win) = usage.context_window.filter(|&w| w > 0) {
        summary_sec = summary_sec.child(el().key("composer-context-segmented-bar").w_full().child(
            build_segmented_context_bar(
                usage,
                win,
                [
                    cache_read_color,
                    cache_write_color,
                    fresh_bar_color,
                    track_color,
                ],
                6.0,
            ),
        ));
        let remaining = win.saturating_sub(usage.context_used_tokens);
        summary_sec = summary_sec.child(
            row()
                .w_full()
                .min_w(0.0)
                .center_y()
                .gap(8.0)
                .child(
                    text(format!("剩余 {} 可用", format_compact_tokens(remaining)))
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(text("单次窗口占用").font(t.ty_small).color(t.text_muted)),
        );
    } else {
        summary_sec = summary_sec.child(
            text("当前模型未声明窗口上限")
                .font(t.ty_small)
                .color(t.text_muted)
                .truncate(),
        );
    }

    let kv_row = |dot: Option<Color>, label: &str, value: String, value_color: Color| {
        let mut r = row().w_full().min_w(0.0).center_y().gap(6.0);
        if let Some(c) = dot {
            r = r.child(el().size(6.0, 6.0).radius(3.0).fill(c).a11y_hidden());
        }
        r.child(
            text(label)
                .font(t.ty_caption)
                .color(t.text_secondary)
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(text(value).font(t.ty_cv_mono_sm).color(value_color))
    };

    // Section 1: Current single-request context window composition (OpenBot segmented legend).
    let mut turn_sec = col().w_full().min_w(0.0).gap(5.0).child(
        text("当前窗口构成 · 最近一次请求")
            .font(t.ty_small)
            .color(t.text_muted),
    );
    let has_turn_breakdown = usage.last_input_tokens > 0
        || usage.last_cache_read_tokens > 0
        || usage.last_cache_creation_tokens > 0
        || usage.last_output_tokens > 0;
    if has_turn_breakdown {
        let input_denom = usage
            .last_input_tokens
            .saturating_add(usage.last_cache_read_tokens)
            .saturating_add(usage.last_cache_creation_tokens);
        let cache_read_val = if usage.last_cache_read_tokens > 0 && input_denom > 0 {
            let hit_pct = ((usage.last_cache_read_tokens as f64 / input_denom as f64) * 100.0)
                .clamp(0.0, 100.0)
                .round();
            format!(
                "{} · 命中 {:.0}%",
                format_compact_tokens(usage.last_cache_read_tokens),
                hit_pct
            )
        } else {
            format_compact_tokens(usage.last_cache_read_tokens)
        };
        turn_sec = turn_sec.child(kv_row(
            Some(cache_read_color),
            "缓存命中",
            cache_read_val,
            if usage.last_cache_read_tokens > 0 {
                t.text_primary
            } else {
                t.text_muted
            },
        ));
        if usage.last_cache_creation_tokens > 0 {
            turn_sec = turn_sec.child(kv_row(
                Some(cache_write_color),
                "缓存写入",
                format_compact_tokens(usage.last_cache_creation_tokens),
                t.text_primary,
            ));
        }
        turn_sec = turn_sec.child(kv_row(
            Some(fresh_bar_color),
            "新输入",
            format_compact_tokens(usage.last_input_tokens),
            t.text_primary,
        ));
        if let Some(win) = usage.context_window.filter(|&w| w > 0) {
            let remaining = win.saturating_sub(usage.context_used_tokens);
            turn_sec = turn_sec.child(kv_row(
                Some(track_color),
                "剩余可用",
                format_compact_tokens(remaining),
                t.text_muted,
            ));
        }
        let output_val = if usage.last_reasoning_tokens > 0 {
            format!(
                "{} · 思考 {}",
                format_compact_tokens(usage.last_output_tokens),
                format_compact_tokens(usage.last_reasoning_tokens)
            )
        } else {
            format_compact_tokens(usage.last_output_tokens)
        };
        turn_sec = turn_sec.child(kv_row(None, "最近回复输出", output_val, t.text_primary));
    } else {
        turn_sec = turn_sec.child(kv_row(
            Some(fresh_bar_color),
            "窗口占用",
            format_compact_tokens(usage.context_used_tokens),
            t.text_primary,
        ));
    }

    // Section 2: Cumulative session billing (explicitly separated from live window occupancy).
    let total_tokens = usage
        .total_input_tokens
        .saturating_add(usage.total_output_tokens);
    let total_display = match usage.total_cost_usd.filter(|c| c.is_finite() && *c > 0.0) {
        Some(cost) => format!(
            "{} · {}",
            format_compact_tokens(total_tokens),
            format_context_usd(cost)
        ),
        None => format_compact_tokens(total_tokens),
    };
    let source_label = match usage.source {
        ThreadContextUsageSource::Live => "实时上报",
        ThreadContextUsageSource::RunUsage => "运行记录",
        ThreadContextUsageSource::SessionLog => "会话日志同步",
    };

    let totals_sec = col()
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .child(
            text("本会话累计消耗（含多步工具调用）")
                .font(t.ty_small)
                .color(t.text_muted),
        )
        .child(kv_row(
            None,
            "对话轮次",
            format!("{} 轮", usage.turn_count.max(1)),
            t.text_primary,
        ))
        .child(kv_row(None, "累计消耗", total_display, t.text_primary))
        .child(kv_row(
            None,
            "数据来源",
            source_label.to_owned(),
            t.text_muted,
        ));

    let mut body = col()
        .key("composer-context-popover")
        .w(296.0)
        .px(14.0)
        .py(12.0)
        .gap(10.0)
        .child(summary_sec)
        .child(hairline(t.hairline).w_full())
        .child(turn_sec)
        .child(hairline(t.hairline).w_full())
        .child(totals_sec);

    if let Some(p) = used_pct
        && p >= 80.0
    {
        let hint_color = if p >= 85.0 { t.danger } else { t.warning };
        body = body.child(hairline(t.hairline).w_full()).child(
            text("上下文接近上限，可压缩上下文或开启新会话")
                .font(t.ty_small)
                .color(hint_color),
        );
    }

    if show_idle_choice {
        body = body.child(hairline(t.hairline).w_full()).child(
            row()
                .key("claude-idle-suggestion")
                .center_y()
                .w_full()
                .gap(8.)
                .child(
                    text("空闲会话已超过 20 万 token，压缩会消耗额度。")
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .grow(1.)
                        .min_w(0.)
                        .wrap(),
                )
                .child(instant_interactive(
                    el().key("claude-idle-keep")
                        .role("button")
                        .label("本轮保留上下文")
                        .h(26.)
                        .px(9.)
                        .radius(13.)
                        .center()
                        .cursor(t.interactive_cursor())
                        .hover(t.hover)
                        .press(t.selected)
                        .on_press(|s: &mut DesktopState| {
                            s.dismissed_claude_compaction =
                                s.idle_compaction_reminder(crate::state::now_unix_ms());
                            s.composer_context_popover_open = false;
                        })
                        .child(text("保留").font(t.ty_caption).color(t.text_primary)),
                )),
        );
    }

    let compact_help = if supports_compact_instructions {
        "调用原生 /compact 压缩上下文（也可输入 /compact 附带保留重点）"
    } else {
        "调用 Agent 原生上下文压缩以释放窗口空间（不支持附带保留重点）"
    };
    let compact_hint = if is_running {
        "运行中暂不可压缩"
    } else if supports_compact_instructions {
        "命令 /compact [重点]"
    } else {
        "命令 /compact"
    };

    let compact_btn = if is_running {
        row()
            .key("composer-context-compact-btn")
            .role("button")
            .label("压缩上下文")
            .help("等待当前回合完成后可压缩上下文")
            .h(26.0)
            .px(10.0)
            .gap(5.0)
            .center_y()
            .radius(13.0)
            .border(0.5, t.hairline)
            .opacity(0.5)
            .child(icon(&icons::MINIMIZE_2, 11.5).color(t.text_muted))
            .child(text("压缩上下文").font(t.ty_small).color(t.text_muted))
    } else {
        instant_interactive(
            row()
                .key("composer-context-compact-btn")
                .role("button")
                .label("压缩上下文")
                .help(compact_help)
                .h(26.0)
                .px(10.0)
                .gap(5.0)
                .center_y()
                .radius(13.0)
                .border(0.5, t.control_border)
                .hover(t.hover)
                .press(t.selected)
                .cursor(t.interactive_cursor())
                .on_press(|s: &mut DesktopState| s.compact_active_thread(None))
                .child(icon(&icons::MINIMIZE_2, 11.5).color(t.text_secondary))
                .child(text("压缩上下文").font(t.ty_small).color(t.text_primary)),
        )
    };
    body = body.child(hairline(t.hairline).w_full()).child(
        row()
            .key("composer-context-actions")
            .w_full()
            .min_w(0.0)
            .center_y()
            .gap(8.0)
            .child(
                text(compact_hint)
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            )
            .child(compact_btn),
    );

    layer.push(
        scrim::<DesktopState>("composer-context-scrim", |s| {
            s.composer_context_popover_open = false;
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "composer-context-chip",
        Placement::TopEnd,
        8.0,
    ));
}

fn mount_composer_popup(
    state: &DesktopState,
    t: &PigcodeTheme,
    anchor_key: &'static str,
    layer: &mut Vec<El>,
) {
    let trigger = state.composer.active_trigger();
    let Some(active_trigger) = trigger.as_ref() else {
        return;
    };
    let is_skill_trigger = active_trigger.kind == crate::composer::TriggerKind::Skill;
    let candidates = state.composer.filtered_candidates();
    let kb_status = (active_trigger.kind == crate::composer::TriggerKind::Mention)
        .then(|| state.kb_mention_status(&active_trigger.query))
        .flatten();
    let popup_open = (!candidates.is_empty() || is_skill_trigger || kb_status.is_some())
        && !state.composer.is_composing();
    if !popup_open {
        return;
    }

    let popup_w = if anchor_key == "new-thread-composer-frame" {
        if state.composer.last_new_thread_frame_width > 120.0 {
            state.composer.last_new_thread_frame_width
        } else {
            let avail = (state.main_col_width - 48.0).max(240.0);
            if state.appearance.full_width_page {
                avail
            } else {
                avail.min(680.0)
            }
        }
    } else if state.composer.box_width_measured && state.composer.last_box_width > 120.0 {
        state.composer.last_box_width
    } else {
        let avail = (state.main_col_width - 48.0).max(240.0);
        if state.appearance.full_width_page {
            avail
        } else {
            avail.min(TRANSCRIPT_DOCK_W)
        }
    };

    let cursor = t.interactive_cursor();
    let show_bottom_hint = active_trigger.query.is_empty();
    let (body_el, footer_hint) = if candidates.is_empty() && kb_status.is_some() {
        (el().h(0.), "")
    } else if candidates.is_empty() {
        let empty_msg = if state.composer.available_skills.is_empty()
            && state.composer.available_mcps.is_empty()
        {
            "当前项目与主机暂无可用技能"
        } else {
            "未找到匹配的技能"
        };
        let empty_body = col()
            .key("composer-popup-empty")
            .w_full()
            .padding(6.0)
            .gap(4.0)
            .child(
                row()
                    .w_full()
                    .px(10.0)
                    .py(6.0)
                    .center_y()
                    .child(text(empty_msg).font(t.ty_caption).color(t.text_muted)),
            )
            .child(
                row()
                    .key("composer-popup-open-skills")
                    .role("button")
                    .cursor(cursor)
                    .w_full()
                    .h(32.0)
                    .px(10.0)
                    .gap(8.0)
                    .center_y()
                    .radius(10.0)
                    .transition(Transition::none())
                    .hover(t.hover)
                    .press(t.selected)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .press_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|s: &mut DesktopState| {
                        if let Some(trig) = s.composer.active_trigger() {
                            s.composer.popup_dismissed_at = Some(trig.range.start);
                        }
                        s.open_settings(crate::state::SettingsSection::Skills);
                    })
                    .child(icon(&icons::WAND_SPARKLES, 14.0).color(t.text_secondary))
                    .child(
                        text("前往设置 → Skills")
                            .font(t.ty_ui)
                            .color(t.text_primary)
                            .grow(1.0),
                    )
                    .child(icon(&icons::CHEVRON_RIGHT, 12.5).color(t.text_muted)),
            );
        (empty_body, "前往设置管理或导入技能")
    } else {
        let active_idx = state
            .composer
            .popup_active
            .min(candidates.len().saturating_sub(1));
        let show_sections = candidates
            .first()
            .is_some_and(|first| candidates.iter().any(|c| c.section_id != first.section_id));
        let mut list_col = col()
            .key("composer_popup_list")
            .w_full()
            .max_h(240.0)
            .padding(4.0)
            .gap(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });

        let mut last_section: Option<&'static str> = None;
        for (idx, item) in candidates.iter().enumerate() {
            if show_sections && last_section != Some(item.section_id) {
                last_section = Some(item.section_id);
                let section_row = row()
                    .key(format!("composer-popup-section-{}", item.section_id))
                    .w_full()
                    .h(30.0)
                    .px(10.0)
                    .center_y()
                    .child(
                        text(item.section_title)
                            .font(t.ty_small)
                            .color(t.text_muted),
                    );
                list_col = list_col.child(section_row);
            }

            let is_active = idx == active_idx;
            let cand_id = item.id.clone();
            let row_icon: &'static Icon = match item.section_id {
                "subagents" => &icons::BOT,
                "skills" => &icons::WAND_SPARKLES,
                "commands" => &icons::TERMINAL,
                "mcps" => &icons::PLUG,
                "sessions" => &icons::MESSAGE_SQUARE,
                _ => &icons::FILE_TEXT,
            };
            let row_icon_color = if item.section_id == "subagents" {
                t.cv_subagent_fg
            } else {
                t.text_secondary
            };

            let mut row_el = row()
                .key(format!("composer-popup-row-{idx}"))
                .role("option")
                .label(item.label.clone())
                .cursor(cursor)
                .w_full()
                .h(32.0)
                .my(1.0)
                .px(10.0)
                .gap(8.0)
                .center_y()
                .radius(10.0)
                .fill(if is_active {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .transition(Transition::none())
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .press_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.choose_composer_candidate_tx(&cand_id, tx);
                })
                .child(icon(row_icon, 14.0).color(row_icon_color))
                .child(
                    text(item.display_body.clone())
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .max_w((popup_w * 0.52).max(112.0))
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    text(item.description.clone())
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                );
            if item.section_id == "kb"
                && let Some(label) = &item.badge
            {
                row_el = row_el.child(text(label.clone()).font(t.ty_small).color(t.text_secondary));
            }
            if let Some(disabled_label) = &item.disabled_hint {
                row_el = row_el.child(
                    el().key(format!("composer-popup-disabled-hint-{idx}"))
                        .px(6.0)
                        .h(18.0)
                        .radius(9.0)
                        .center()
                        .fill(t.field_bg)
                        .border(0.5, t.hairline)
                        .child(
                            text(disabled_label.clone())
                                .font(t.ty_small)
                                .color(t.text_muted),
                        ),
                );
            }
            if !is_active {
                row_el = row_el.hover(t.hover).press(t.selected);
            }
            list_col = list_col.child(row_el);
        }

        let hint = match active_trigger.kind {
            crate::composer::TriggerKind::Skill => "输入关键词搜索技能",
            crate::composer::TriggerKind::Command => "输入关键词搜索命令与技能",
            crate::composer::TriggerKind::Mention => "输入关键词搜索文件或会话",
            crate::composer::TriggerKind::Mcp => "输入关键词搜索 MCP",
        };
        (list_col, hint)
    };

    let mut card = col()
        .key("composer_popup")
        .w(popup_w)
        .radius(14.0)
        .fill(t.elevated_bg)
        .border(0.5, t.control_border)
        .box_shadow(t.overlay_shadow_key)
        .clip_rounded(14.0)
        .child(body_el);

    if let Some((label, enabled)) = kb_status {
        let mut footer = row()
            .key("kb-mention-more")
            .w_full()
            .h(32.)
            .px(13.)
            .center_y()
            .child(text(label).font(t.ty_caption).color(t.text_secondary));
        if enabled {
            footer = footer
                .role("button")
                .label(label)
                .cursor(cursor)
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| s.kb_load_mention_page());
        }
        card = card.child(hairline(t.hairline).w_full()).child(footer);
    }
    if show_bottom_hint {
        let footer = row()
            .key("composer-popup-hint")
            .w_full()
            .px(12.0)
            .py(8.0)
            .gap(6.0)
            .center_y()
            .child(icon(&icons::INFO_CIRCLE, 13.5).color(t.text_secondary))
            .child(text(footer_hint).font(t.ty_small).color(t.text_muted));
        card = card.child(hairline(t.hairline).w_full()).child(footer);
    }

    layer.push(popover::anchored(
        &t.kit,
        card,
        anchor_key,
        Placement::TopStart,
        6.0,
    ));
}

/// Custom Project picker popover matching `pigcode/pigcode-electron`'s `composer-project.tsx`:
/// two-line project name + root path, plain remote host tag, bare trailing checkmark (no keycap boxes).
fn mount_project_popover(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    if !state.project_picker_open {
        return;
    }

    let cursor = t.interactive_cursor();
    let mut body = col()
        .key("draft-project-popover")
        .w(284.0)
        .padding(6.0)
        .gap(2.0)
        .child(
            el().px(8.0)
                .pt(4.0)
                .pb(2.0)
                .child(text("项目").font(t.ty_small).color(t.text_muted)),
        );

    let mut list = col()
        .w_full()
        .max_h(260.0)
        .gap(1.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .scroll_edge_fade(10.0);

    if state.projects.is_empty() {
        list = list.child(
            el().w_full().px(8.0).py(10.0).child(
                text("还没有项目，点击下方添加项目文件夹")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    } else {
        for proj in &state.projects {
            let pid = proj.id.clone();
            let selected = state.selected_project_id.as_deref() == Some(proj.id.as_str());
            let remote_host = state
                .host_meta(&proj.host_id)
                .filter(|h| !h.is_local)
                .map(|h| (h.name.as_str(), h.dot));

            let mut text_col = col().grow(1.0).shrink().min_w(0.0).gap(1.0).child(
                text(proj.name.clone())
                    .font(t.ty_ui)
                    .color(t.text_primary)
                    .truncate(),
            );
            if let Some(root) = proj.root_path.as_deref().filter(|p| !p.trim().is_empty()) {
                text_col = text_col.child(
                    text(root.to_owned())
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate(),
                );
            }

            let mut item = row()
                .key(format!("draft-project-opt-{}", proj.id))
                .role("menuitemradio")
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .cursor(cursor)
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.project_picker_open = false;
                    s.select_project(&pid);
                })
                .child(icon(&icons::FOLDER, 13.5).color(if selected {
                    t.text_primary
                } else {
                    t.text_muted
                }))
                .child(text_col);

            if let Some((host_name, dot)) = remote_host {
                item = item.child(
                    row()
                        .gap(4.0)
                        .center_y()
                        .child(el().size(5.0, 5.0).radius(2.5).fill(dot.color(t.dark)))
                        .child(text(host_name).font(t.ty_small).color(t.text_muted)),
                );
            }
            if selected {
                item = item.child(icon(&icons::CHECK, 12.5).color(t.text_primary));
            } else {
                item = item.hover(t.hover).press(t.selected);
            }
            list = list.child(item);
        }
    }

    let add_row = row()
        .key("draft-project-add-btn")
        .role("menuitem")
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .cursor(cursor)
        .hover(t.hover)
        .press(t.selected)
        .on_press(|s: &mut DesktopState| {
            s.project_picker_open = false;
            s.pick_and_add_project();
        })
        .child(icon(&icons::FOLDER_PLUS, 13.5).color(t.text_secondary))
        .child(
            text("添加项目文件夹…")
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.0),
        );

    body = body
        .child(list)
        .child(hairline(t.hairline).w_full().my(3.0))
        .child(add_row);

    layer.push(
        scrim::<DesktopState>("project-popover-scrim", |s| {
            s.project_picker_open = false;
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "trig-project",
        Placement::BottomStart,
        6.0,
    ));
}

/// Custom Host picker popover matching `pigcode/pigcode-electron`'s `HostPickerMenu`
/// (`host-badge.tsx`): laptop/server icon, colored status dot, host name, plain channel/offline
/// meta, bare trailing checkmark, and footer host management actions.
fn mount_host_popover(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    if !state.host_picker_open {
        return;
    }

    let cursor = t.interactive_cursor();
    let mut body = col()
        .key("draft-host-popover")
        .w(284.0)
        .padding(6.0)
        .gap(2.0)
        .child(
            el().px(8.0)
                .pt(4.0)
                .pb(2.0)
                .child(text("运行主机").font(t.ty_small).color(t.text_muted)),
        );

    for host in &state.hosts {
        let hid = host.id.clone();
        let selected = state.selected_host_id == host.id;
        let glyph = if host.is_local {
            &icons::LAPTOP
        } else {
            &icons::HOST_NODE
        };
        let meta = if !host.online {
            "离线"
        } else if host.is_local {
            "本机"
        } else {
            host.channel_label.as_str()
        };

        let mut dot = el().size(6.0, 6.0).radius(3.0).fill(host.dot.color(t.dark));
        if !host.online {
            dot = dot.opacity(0.4);
        }

        let mut item = row()
            .key(format!("draft-host-opt-{}", host.id))
            .role("menuitemradio")
            .w_full()
            .min_w(0.0)
            .h(30.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .child(icon(glyph, 13.5).color(if selected {
                t.text_primary
            } else {
                t.text_muted
            }))
            .child(
                row()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(6.0)
                    .center_y()
                    .child(dot)
                    .child(
                        text(host.name.clone())
                            .font(t.ty_ui)
                            .color(if host.online {
                                t.text_primary
                            } else {
                                t.text_muted
                            })
                            .truncate(),
                    ),
            )
            .child(text(meta).font(t.ty_small).color(t.text_muted))
            .children(selected.then(|| icon(&icons::CHECK, 12.5).color(t.text_primary)));

        if host.online {
            item = item.cursor(cursor).on_press(move |s: &mut DesktopState| {
                s.select_draft_host(&hid);
            });
            if !selected {
                item = item.hover(t.hover).press(t.selected);
            }
        } else {
            item = item.opacity(0.6);
        }
        body = body.child(item);
    }

    let add_host_row = row()
        .key("draft-host-add-btn")
        .role("menuitem")
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .cursor(cursor)
        .hover(t.hover)
        .press(t.selected)
        .on_press(|s: &mut DesktopState| {
            s.host_picker_open = false;
            s.open_add_remote_host_dialog(None);
        })
        .child(icon(&icons::PLUS, 13.0).color(t.text_secondary))
        .child(
            text("添加远程主机…")
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.0),
        );

    let manage_host_row = row()
        .key("draft-host-manage-btn")
        .role("menuitem")
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .cursor(cursor)
        .hover(t.hover)
        .press(t.selected)
        .on_press(|s: &mut DesktopState| {
            s.host_picker_open = false;
            s.open_settings(crate::state::SettingsSection::RemoteHosts);
        })
        .child(icon(&icons::HOST_NODE, 13.0).color(t.text_secondary))
        .child(
            text("管理远程主机与本机共享")
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.0),
        );

    body = body
        .child(hairline(t.hairline).w_full().my(3.0))
        .child(add_host_row)
        .child(manage_host_row);

    layer.push(
        scrim::<DesktopState>("host-popover-scrim", |s| {
            s.host_picker_open = false;
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "trig-host",
        Placement::BottomStart,
        6.0,
    ));
}

fn mount_workdir_popover(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    if !state.workdir_picker_open {
        return;
    }

    let cursor = t.interactive_cursor();
    let mut body = col()
        .key("draft-workdir-popover")
        .w(276.0)
        .padding(6.0)
        .gap(3.0);

    body = body.child(
        el().px(8.0)
            .pt(4.0)
            .pb(2.0)
            .child(text("选择工作区").font(t.ty_small).color(t.text_muted)),
    );

    let root_selected = state.selected_worktree_id.is_none();
    let mut root_row = row()
        .key("workdir-opt-root")
        .role("menuitemradio")
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .cursor(cursor)
        .fill(if root_selected {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| s.select_draft_worktree(None))
        .child(icon(&icons::FOLDER, 13.0).color(t.text_secondary))
        .child(
            text("项目文件夹")
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.0),
        )
        .children(root_selected.then(|| icon(&icons::CHECK, 12.5).color(t.text_primary)));
    if !root_selected {
        root_row = root_row.hover(t.hover).press(t.selected);
    }
    body = body.child(root_row);

    if let Some(pid) = state.selected_project_id.as_deref() {
        let wts = state
            .store
            .worktrees_for_project(&ProjectId(pid.to_owned()));
        if !wts.is_empty() {
            body = body.child(hairline(t.hairline).w_full().my(2.0)).child(
                el().px(8.0)
                    .pt(2.0)
                    .pb(2.0)
                    .child(text("Git Worktrees").font(t.ty_small).color(t.text_muted)),
            );
            let mut list = col()
                .w_full()
                .max_h(168.0)
                .gap(1.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(8.0);
            for wt in wts {
                let wid = wt.id.0.clone();
                let label = wt
                    .branch
                    .clone()
                    .unwrap_or_else(|| wt.path.rsplit('/').next().unwrap_or("worktree").to_owned());
                let selected = state.selected_worktree_id.as_deref() == Some(wt.id.0.as_str());
                let mut wt_row = row()
                    .key(format!("workdir-opt-{}", wt.id.0))
                    .role("menuitemradio")
                    .w_full()
                    .px(8.0)
                    .py(6.0)
                    .gap(8.0)
                    .center_y()
                    .radius(6.0)
                    .cursor(cursor)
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
                            .child(text(label).font(t.ty_ui).color(t.text_primary).truncate())
                            .child(
                                text(wt.path.clone())
                                    .font(t.ty_small)
                                    .color(t.text_muted)
                                    .truncate(),
                            ),
                    )
                    .children(selected.then(|| icon(&icons::CHECK, 12.5).color(t.text_primary)));
                if !selected {
                    wt_row = wt_row.hover(t.hover).press(t.selected);
                }
                list = list.child(wt_row);
            }
            body = body.child(list);
        }
    }

    if state.workspace_is_git {
        body = body
            .child(hairline(t.hairline).w_full().my(2.0))
            .child(
                el().px(8.0).pt(2.0).child(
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
                            .px(6.0)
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
                            .px(10.0)
                            .radius(6.0)
                            .center()
                            .cursor(cursor)
                            .fill(t.primary_bg)
                            .on_press(|s: &mut DesktopState| {
                                let name = s.new_worktree_edit.text.clone();
                                s.create_draft_worktree(&name);
                            })
                            .child(text("创建").font(t.ty_small).color(t.primary_fg)),
                    ),
            );
    }

    layer.push(
        scrim::<DesktopState>("workdir-popover-scrim", |s| {
            s.workdir_picker_open = false;
        })
        .fill(Color::TRANSPARENT),
    );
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

    let cursor = t.interactive_cursor();
    let q = state.branch_search_edit.text.trim().to_lowercase();
    let filtered: Vec<&String> = state
        .workspace_branches
        .iter()
        .filter(|b| q.is_empty() || b.to_lowercase().contains(&q))
        .collect();

    let search_header = row()
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(7.0)
        .center_y()
        .child(icon(&icons::SEARCH, 12.5).color(t.text_muted))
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
        );

    let mut list = col()
        .w_full()
        .max_h(196.0)
        .padding(6.0)
        .gap(1.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .scroll_edge_fade(8.0);
    if filtered.is_empty() {
        list = list.child(
            el().w_full().px(8.0).py(12.0).child(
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
                .role("menuitemradio")
                .w_full()
                .h(28.0)
                .px(8.0)
                .gap(7.0)
                .center_y()
                .radius(6.0)
                .cursor(cursor)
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
                        .children(current.then(|| icon(&icons::CHECK, 11.5).color(t.text_primary))),
                )
                .child(
                    text(branch.clone())
                        .font(t.ty_ui)
                        .color(t.text_primary)
                        .truncate()
                        .grow(1.0),
                )
                .children(current.then(|| text("当前").font(t.ty_small).color(t.text_muted)));
            if !current {
                b_row = b_row.hover(t.hover).press(t.selected);
            }
            list = list.child(b_row);
        }
    }

    let create_footer = col()
        .w_full()
        .padding(6.0)
        .gap(5.0)
        .child(
            el().px(4.0)
                .child(text("新建分支并切换").font(t.ty_small).color(t.text_muted)),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    el().grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .px(6.0)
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
                        .px(10.0)
                        .radius(6.0)
                        .center()
                        .cursor(cursor)
                        .fill(t.primary_bg)
                        .on_press(|s: &mut DesktopState| {
                            let name = s.new_branch_edit.text.clone();
                            s.switch_or_create_draft_branch(&name, true);
                        })
                        .child(text("创建").font(t.ty_small).color(t.primary_fg)),
                ),
        );

    let body = col()
        .key("draft-branch-popover")
        .w(284.0)
        .clip_rounded(10.0)
        .child(search_header)
        .child(hairline(t.hairline).w_full())
        .child(list)
        .child(hairline(t.hairline).w_full())
        .child(create_footer);

    layer.push(
        scrim::<DesktopState>("branch-popover-scrim", |s| {
            s.branch_picker_open = false;
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "trig-branch",
        Placement::BottomStart,
        6.0,
    ));
}

fn quiet_trigger(
    key: &'static str,
    lead: Option<El>,
    label: &str,
    active: bool,
    t: &PigcodeTheme,
) -> El {
    let mut trigger = row()
        .key(key)
        .role("button")
        .h(22.0)
        .px(6.0)
        .gap(5.0)
        .center_y()
        .radius(6.0)
        .cursor(t.interactive_cursor())
        .fill(if active {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .children(lead)
        .child(text(label).font(t.ty_caption).color(if active {
            t.text_primary
        } else {
            t.text_secondary
        }))
        .child(icon(&icons::CHEVRON_DOWN, 10.0).color(t.text_muted));
    if !active {
        trigger = trigger.hover(t.hover).press(t.selected);
    }
    trigger
}

mod start;

#[cfg(test)]
mod approval_layout_tests {
    use super::*;
    use rune::{Env, Runtime};

    fn assert_actions_fit(scene: fn(&mut DesktopState), card_key: &str, buttons: &[&str]) {
        for (width, height) in [(1006.0, 620.0), (1360.0, 860.0)] {
            let mut state = DesktopState::default();
            scene(&mut state);
            state.sidebar_open = true;
            state.workbench.open = true;
            state.workbench.width = 350.0;
            let mut rt = Runtime::new(state, crate::view, (width, height), Env::new(false, 1.0));
            for _ in 0..3 {
                rt.frame(0.1);
            }
            rt.settle_all();
            rt.frame(0.0);
            let (card, _) = rt.presented(card_key).unwrap();
            let (area, _) = rt.presented("thread-conversation-col").unwrap();
            assert!(
                card[1] >= area[1] - 0.5 && card[1] + card[3] <= area[1] + area[3] + 0.5,
                "{card_key} {card:?} outside conversation {area:?}"
            );
            if let Some((preview, _)) = rt.presented("approval-diff-preview") {
                let (line, _) = rt.presented("approval-diff-line-0").unwrap();
                assert!(
                    line[0] + line[2] <= preview[0] + preview[2] - 8.0,
                    "code line {line:?} overflowed {preview:?}"
                );
                rt.wheel(line[0] + 8.0, line[1] + 8.0, -240.0);
                rt.frame(0.1);
                rt.settle_all();
                rt.frame(0.0);
                let (last, _) = rt.presented("approval-diff-line-2").unwrap();
                assert!(
                    last[1] + last[3] <= preview[1] + preview[3] + 0.5,
                    "last line {last:?} unreachable inside {preview:?}"
                );
            }
            for key in buttons {
                let (btn, _) = rt.presented(key).unwrap_or_else(|| panic!("missing {key}"));
                assert!(
                    btn[0] >= card[0] + 8.0
                        && btn[0] + btn[2] <= card[0] + card[2] - 8.0
                        && btn[1] >= 0.0
                        && btn[1] + btn[3] <= height,
                    "{key} {btn:?} overflows {card_key} {card:?} on {width}x{height}"
                );
            }
        }
    }

    #[test]
    fn compact_approval_can_reach_both_ends_with_terminal_and_workbench_open() {
        let mut state = DesktopState::default();
        crate::scene_p0_1_diff_approval_light(&mut state);
        state.sidebar_open = true;
        state.workbench.open = true;
        state.workbench.width = 350.0;
        state.terminal_drawer_open = true;
        let mut rt = Runtime::new(state, crate::view, (1006.0, 620.0), Env::new(false, 1.0));
        for _ in 0..5 {
            rt.frame(0.1);
        }
        rt.settle_all();
        rt.frame(0.0);
        let (area, _) = rt.presented("thread-conversation-col").unwrap();
        let (dock, _) = rt.presented("thread-composer-dock").unwrap();
        assert!(
            dock[1] >= area[1] - 0.5 && dock[1] + dock[3] <= area[1] + area[3] + 0.5,
            "dock {dock:?} outside conversation {area:?}"
        );
        rt.update(|_, tx| tx.scroll_to_instant("thread-composer-dock", 0.0, 0.0));
        rt.frame(0.0);
        let (card, _) = rt.presented("thread-approval-card").unwrap();
        assert!(card[1] >= area[1] - 0.5 && card[1] < area[1] + area[3]);
        rt.update(|_, tx| tx.scroll_to_bottom_instant("thread-composer-dock"));
        rt.frame(0.0);
        for key in [
            "approval-deny-btn",
            "approval-deny-feedback-submit-btn",
            "composer_box",
        ] {
            let (control, _) = rt.presented(key).unwrap();
            assert!(
                control[1] >= area[1] - 0.5 && control[1] + control[3] <= area[1] + area[3] + 0.5,
                "{key} {control:?} outside {area:?}"
            );
        }
    }

    #[test]
    fn compact_approval_keeps_all_decisions_visible_beside_the_workbench() {
        assert_actions_fit(
            crate::scene_p0_1_diff_approval_light,
            "thread-approval-card",
            &[
                "approval-copy-btn",
                "approval-once-btn",
                "approval-session-btn",
                "approval-deny-feedback-toggle-btn",
                "approval-deny-btn",
                "approval-deny-feedback-submit-btn",
            ],
        );
    }

    #[test]
    fn compact_approval_keeps_plan_feedback_visible_beside_the_workbench() {
        assert_actions_fit(
            crate::scene_p0_1_plan_approval_light,
            "thread-plan-approval-card",
            &[
                "approval-once-btn",
                "approval-session-btn",
                "approval-deny-btn",
            ],
        );
    }

    #[test]
    fn compact_approval_keeps_copy_inside_the_command_preview() {
        assert_actions_fit(
            crate::scene_active_thread_dark,
            "thread-approval-card",
            &[
                "approval-copy-btn",
                "approval-once-btn",
                "approval-session-btn",
                "approval-deny-btn",
            ],
        );
    }
}
