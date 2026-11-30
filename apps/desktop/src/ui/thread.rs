//! Home main column:
//! - New-thread empty state: cube logo, greeting, 2px hairline nested four-rounded-corner
//!   composer card (`r=18` outer gray tray + `r=16` inner white/content card with 2px side/bottom
//!   gap), and 4 quick-action outline capsules.
//! - Active-thread view: flat 36px header, transcript with user bubble, gray process lines,
//!   collapsible tool trace with vertical guide, compact single-line changes card, anchored
//!   approval card above the single-line capsule composer, and bottom collapsible PTY terminal drawer.

use rune::{
    Align, Color, Cursor, Drag, El, Icon, Phase, ScrollSpec, Side, Spring, Transition, Tx, col, el,
    hairline, icon, row, text,
};
use rune_kit::{Placement, PopupItem, PopupList, TextArea, popover, scrim};

use crate::state::{
    ApprovalDecision, DesktopState, HomeView, SplitterId, TERMINAL_DRAWER_DEFAULT_FRAC,
    WorkbenchTabKind,
};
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
        drawer_spacer
            .h_frac(state.terminal_drawer_frac)
            .min_h(96.0)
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
        .motion(PANEL_SPRING)
        .on_layout(|s: &mut DesktopState, rect| {
            if rect[3] > 120.0 {
                s.main_col_height = rect[3];
            }
        })
        .child(panes_col)
        .child(splitter_track);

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

    let greeting = text("晚上好，接下来做什么？")
        .font(t.ty_greeting)
        .color(t.text_primary);

    // Top quiet 28px trigger strip inside the outer gray frame (NO vertical dividers).
    let trigger_strip = row()
        .key("new-thread-triggers")
        .w_full()
        .min_w(0.0)
        .h(28.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .scroll_x()
        .scroll_edge_fade(12.0)
        .child(quiet_trigger(
            "trig-project",
            Some(icon(&icons::FOLDER, 13.0).color(t.text_muted)),
            &state.selected_project_name,
            t,
        ))
        .child(quiet_trigger(
            "trig-host",
            Some(
                row()
                    .gap(5.0)
                    .center_y()
                    .child(
                        el().size(6.0, 6.0)
                            .radius(3.0)
                            .fill(HostDotColor::Blue.color(t.dark)),
                    )
                    .child(icon(&icons::LAPTOP, 13.0).color(t.text_muted)),
            ),
            &state.selected_host_name,
            t,
        ))
        .child(quiet_trigger("trig-workdir", None, "项目文件夹", t))
        .child(quiet_trigger(
            "trig-branch",
            Some(icon(&icons::GIT_BRANCH, 13.0).color(t.text_muted)),
            &state.selected_branch,
            t,
        ));

    mount_composer_popup(state, t, layer);

    let editor = TextArea::new(&state.composer.edit)
        .plain()
        .label("新会话输入框")
        .placeholder("想做什么？@ 文件，$ Skill，/ 命令")
        .auto_grow(2, 6)
        .width(None)
        .on_edit(|s: &mut DesktopState| &mut s.composer.edit)
        .on_key(|s: &mut DesktopState, ev, _tx| {
            let handled = s.composer.handle_key(ev);
            if handled && s.composer.submit_count > 0 && matches!(s.home_view, HomeView::NewThread)
            {
                s.home_view = HomeView::Thread("th_showcase".into());
            }
            handled
        })
        .on_change(|s: &mut DesktopState, _tx| s.composer.sync_after_change())
        .build(&t.kit)
        .key("composer_input");

    let card_footer = build_composer_controls(state, t);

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
    // Uses `w_full().max_w(680.0).min_w(0.0)` so it adapts seamlessly to any center-pane width.
    let outer_frame = col()
        .key("new-thread-composer-frame")
        .w_full()
        .max_w(680.0)
        .min_w(0.0)
        .radius(18.0)
        .fill(t.field_bg)
        .px(2.0)
        .pb(2.0)
        .pt(0.0)
        .child(trigger_strip)
        .child(inner_card);

    let quick_pills = row()
        .key("new-thread-quick-pills")
        .w_full()
        .max_w(680.0)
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

    let top_bar = row()
        .key("new-thread-header")
        .w_full()
        .h(36.0)
        .px(12.0)
        .gap(4.0)
        .center_y()
        .child(el().grow(1.0))
        .child(build_main_layout_controls(state, t));

    let stage = col()
        .key("new-thread-stage")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .px(24.0)
        .justify_center()
        .items_center()
        .gap(16.0)
        .child(logo)
        .child(greeting)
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
    let title = active_thread.map(|th| th.title.as_str()).unwrap_or("showcase");
    let project_item = active_thread.and_then(|th| state.project_by_id(&th.project_id));
    let project_name = project_item
        .map(|p| p.name.as_str())
        .unwrap_or(state.selected_project_name.as_str());
    let project_root = project_item
        .and_then(|p| p.root_path.as_deref())
        .unwrap_or("~/workspace/rust/pigcode");
    let host_name = active_thread
        .and_then(|th| state.host_meta(&th.host_id))
        .map(|h| h.name.as_str())
        .unwrap_or(state.selected_host_name.as_str());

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
            .child(
                col()
                    .w_full()
                    .gap(5.0)
                    .child(text("执行步骤").font(t.ty_small).color(t.text_muted))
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
                    ),
            );
        layer.push(
            scrim::<DesktopState>("thread-details-scrim", |s| {
                s.thread_details_open = false;
            })
            .fill(Color::TRANSPARENT),
        );
        let surface = popover::raised(&t.kit, details_body, 12.0);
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
                s.workbench.open_or_focus(crate::state::WorkbenchTab {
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

    // Anchored approval card above the composer (always fully visible, zero shadow).
    let approval_card = build_approval_card(state, t);

    // Single-line capsule composer pinned right above the bottom terminal drawer.
    mount_composer_popup(state, t, layer);
    let inline_editor = TextArea::new(&state.composer.edit)
        .plain()
        .label("会话输入框")
        .placeholder("接着说…")
        .auto_grow(1, 5)
        .width(None)
        .on_edit(|s: &mut DesktopState| &mut s.composer.edit)
        .on_key(|s: &mut DesktopState, ev, _tx| s.composer.handle_key(ev))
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
                .label("添加附件")
                .size(24.0, 24.0)
                .radius(12.0)
                .center()
                .fill(t.field_bg)
                .hover(t.selected)
                .on_press(|s: &mut DesktopState| s.show_toast("输入 @ 可插入文件引用"))
                .child(icon(&icons::PLUS, 13.0).color(t.text_secondary)),
        )
        .child(el().grow(1.0).shrink().min_w(0.0).child(inline_editor))
        .child(build_agent_and_send_cluster(state, t));

    let bottom_dock = col()
        .key("thread-composer-dock")
        .w_full()
        .px(24.0)
        .pb(12.0)
        .gap(10.0)
        .child(approval_card)
        .child(capsule);

    col()
        .key("active-thread-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .clip_rounded(0.0)
        .child(header)
        .child(transcript)
        .child(bottom_dock)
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
                .children(status_note.map(|(msg, col)| {
                    text(msg).font(t.ty_caption).color(col)
                })),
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
            .on_drag(|s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| match d.phase {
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
            })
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

fn build_composer_controls(state: &DesktopState, t: &PigcodeTheme) -> El {
    row()
        .w_full()
        .center_y()
        .child(
            el().key("new-composer-attach")
                .role("button")
                .label("添加附件")
                .size(24.0, 24.0)
                .radius(12.0)
                .center()
                .fill(t.field_bg)
                .hover(t.selected)
                .on_press(|s: &mut DesktopState| s.show_toast("输入 @ 引用文件，/ 触发快捷命令"))
                .child(icon(&icons::PLUS, 13.0).color(t.text_secondary)),
        )
        .child(el().grow(1.0))
        .child(build_agent_and_send_cluster(state, t))
}

fn build_agent_and_send_cluster(state: &DesktopState, t: &PigcodeTheme) -> El {
    row()
        .gap(8.0)
        .center_y()
        .child(
            row()
                .key("composer-agent-chip")
                .role("button")
                .h(24.0)
                .px(6.0)
                .gap(5.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.selected_agent_label = match s.selected_agent_label.as_str() {
                        "Fake Sage" => "Claude Sonnet".into(),
                        "Claude Sonnet" => "Codex".into(),
                        _ => "Fake Sage".into(),
                    };
                })
                .child(icon(&icons::BOT, 13.0).color(t.text_secondary))
                .child(
                    text(state.selected_agent_label.clone())
                        .font(t.ty_caption)
                        .color(t.text_primary),
                )
                .child(icon(&icons::SHIELD, 13.0).color(t.warning))
                .child(icon(&icons::CHEVRON_DOWN, 11.0).color(t.text_muted)),
        )
        .child(
            el().key("composer-send-btn")
                .role("button")
                .label("发送")
                .size(24.0, 24.0)
                .radius(12.0)
                .center()
                .fill(t.primary_bg)
                .on_press(|s: &mut DesktopState| s.submit_composer())
                .child(icon(&icons::ARROW_UP, 13.0).color(t.primary_fg)),
        )
}

fn mount_composer_popup(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let trigger = state.composer.active_trigger();
    let candidates = state.composer.filtered_candidates();
    let popup_open = trigger.is_some() && !candidates.is_empty() && !state.composer.is_composing();

    let popup_items: Vec<PopupItem> = candidates
        .iter()
        .map(|item| PopupItem::new(item.id, item.label).description(item.description))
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
