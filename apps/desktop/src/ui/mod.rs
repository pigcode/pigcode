//! Root desktop view assembly:
//! Frosted outer ring (40px topbar + drag-resizable 48px<->176px primary rail + 6px right/bottom)
//! + single unified rounded-12, 0.5px hairline, zero-shadow content container with draggable
//!   splitters (sidebar | main | right workbench) and synchronized panel collapse motion
//! + floating overlays (`Menu`, `Tooltip`, `PopupList`, `⌘K` Command Palette, toast).

pub mod bots;
pub mod command_palette;
pub mod cua_ghost_cursor_overlay;
pub mod cua_pip_overlay;
pub mod cua_pip_window_overlay;
mod divider;
pub mod file_viewer;
pub mod icons;
pub mod kb;
pub mod model_picker;
pub mod onboarding;
pub mod schedules;
pub mod settings;
pub mod settings_agents;
pub mod settings_computer_use;
pub mod settings_mcp;
pub mod settings_skills;
pub mod settings_subagents;
pub mod shell;
pub mod sidebar;
pub mod theme;
pub mod thread;
pub mod transcript;
pub mod usage;
pub mod workbench;

use rune::{
    Color, Cursor, Cx, Drag, El, Key, KeyEvent, Phase, SystemMaterial, TextStyle, Transition, Tx,
    col, el, icon, row, text,
};
use rune_kit::{Preview, TooltipAppearance, TooltipStyle, scrim};

use crate::state::{
    DesktopState, FloatingChatMode, FullViewSurface, PrimaryNav, SIDEBAR_DEFAULT_W,
    SettingsSection, SplitterId,
};
use crate::ui::shell::RING_MARGIN;
use crate::ui::theme::PigcodeTheme;
use crate::ui::thread::PANEL_SPRING;

pub fn view(state: &DesktopState, cx: &mut Cx<DesktopState>) -> El {
    let dark = state.theme_mode.resolve_dark(cx.system_dark());
    let window_glass = state.frosted_chrome
        && (cfg!(target_os = "macos")
            || (cx.window_backdrop().is_active() && state.window_focused));
    let t = PigcodeTheme::build_with_appearance_and_glass(
        dark,
        state.accent,
        &state.appearance,
        window_glass,
    );
    let tip_font = TextStyle::new(11.5, 500.0)
        .family(t.ty_ui.family)
        .lh(16.0)
        .features("'tnum' 1");
    let mut help_look = TooltipStyle::from_kit(&t.kit, TooltipAppearance::Compact)
        .fill(t.tooltip_bg)
        .ink(t.tooltip_fg)
        .border(if dark { 0.5 } else { 0.0 }, t.control_border)
        .radius(6.0)
        .padding(7.0, 4.0)
        .font(tip_font)
        .shadows([t.overlay_shadow_key])
        .help_look()
        .delay(0.35);
    if state.force_tooltip_key.is_some() {
        help_look = help_look.fade(0.0, 0.0, 1.0);
    }
    cx.help_look(help_look);
    let mut layer: Vec<El> = Vec::new();

    let topbar = shell::build_topbar(state, &t, cx, &mut layer);
    let icon_rail = shell::build_icon_rail(state, &t, &mut layer);

    let show_sidebar =
        state.sidebar_open && !matches!(state.nav, PrimaryNav::Usage | PrimaryNav::KnowledgeBase);

    // Animated sidebar container (stays mounted so collapse/expand glides in sync with main pane).
    let sidebar_shell = el()
        .key(if state.nav == PrimaryNav::Usage {
            "usage-sidebar-shell"
        } else {
            "sidebar-shell"
        })
        .w(if show_sidebar {
            state.sidebar_width
        } else {
            0.0
        })
        .min_w(if show_sidebar {
            crate::state::SIDEBAR_MIN_W
        } else {
            0.0
        })
        .h_full()
        .clip_rounded(0.0)
        .opacity(if show_sidebar { 1.0 } else { 0.0 })
        // The knowledge workspace owns its own tree. Keep the shell for
        // window layout while avoiding work on invisible project controls.
        .children(
            (state.nav != PrimaryNav::KnowledgeBase)
                .then(|| sidebar::build_sidebar(state, &t, &mut layer)),
        );

    let sidebar_divider = build_vertical_divider(SplitterId::Sidebar, show_sidebar, state, &t);

    let show_workbench = state.show_workbench();
    let workbench_width = state.workbench_split_width();
    let maximized = show_workbench && state.current_workbench().maximized;
    let compact_workbench = state.workbench_uses_overlay();
    let compact_bot_workbench = compact_workbench && state.nav == PrimaryNav::Bots;
    let show_wb_splitter = show_workbench && !maximized && !compact_workbench;
    let workbench_divider =
        build_vertical_divider(SplitterId::Workbench, show_wb_splitter, state, &t);

    // Only build the split-view `main_pane` when NOT in Side Pane Full View; in Full View,
    // `build_workbench` either hosts `build_home_main` under the pinned `[对话]` tab or mounts
    // the Floating Conversation Host over the 100% preview surface (preserving unique element keys).
    let main_pane = if maximized {
        None
    } else {
        Some(match state.nav {
            PrimaryNav::Home => thread::build_home_main(state, &t, &mut layer),
            PrimaryNav::Bots => bots::build_bots_main(state, &t, &mut layer),
            PrimaryNav::KnowledgeBase => kb::build_kb_workspace(
                state,
                &t,
                &mut layer,
                cx.window_size().0 - state.rail_width - RING_MARGIN,
            ),
            PrimaryNav::Usage => usage::build_usage_main(
                state,
                &t,
                &mut layer,
                cx.window_size().0 - state.rail_width - RING_MARGIN,
            ),
            PrimaryNav::Settings => settings::build_settings_main(state, &t, &mut layer),
        })
    };

    let mut workbench_shell = el()
        .key("workbench-shell")
        .min_w(0.0)
        .h_full()
        .clip_rounded(0.0)
        .opacity(if show_workbench { 1.0 } else { 0.0 });
    if !matches!(state.nav, PrimaryNav::Bots | PrimaryNav::KnowledgeBase) || show_workbench {
        workbench_shell = workbench_shell.child(workbench::build_workbench(state, &t, &mut layer));
    }
    workbench_shell = if maximized || compact_bot_workbench {
        workbench_shell.grow(1.0).shrink()
    } else if show_workbench {
        workbench_shell.w(workbench_width)
    } else {
        workbench_shell.w(0.0)
    };

    let mut panes_row = row()
        .key("content-panes-row")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .child(sidebar_shell)
        .child(sidebar_divider);
    if let Some(pane) = main_pane {
        // Keep the chat mounted for scroll and draft restoration. Its controls are out of the
        // hit-test and accessibility trees while a compact tool occupies the chat column.
        let pane = if compact_bot_workbench {
            el().w(0.0)
                .min_w(0.0)
                .h_full()
                .clip_rounded(0.0)
                .a11y_hidden()
                .child(pane)
        } else {
            pane
        };
        panes_row = panes_row.child(pane).child(workbench_divider);
    }
    let workbench_overlay = if compact_workbench && !compact_bot_workbench {
        Some(
            workbench_shell
                .pin(None, Some(0.0), Some(0.0), Some(0.0))
                .w(state.workbench_full_avail())
                .fill(t.elevated_bg)
                .hit(),
        )
    } else {
        panes_row = panes_row.child(workbench_shell);
        None
    };

    // Paint splitter handles in an unoccluded overlay track AFTER all panes (matching `rune_kit::SplitPane`)
    // so adjacent panes never steal hover or cursor hits from the resize grips.
    // Keep `workbench-splitter-anchor` -> `workbench-splitter-handle` at the same child slot in
    // both split and maximized states so one continuous drag smoothly spans split <-> full <-> split!
    let main_spacer = if maximized {
        el().key("splitter-spacer-main")
            .w(0.0)
            .min_w(0.0)
            .h_full()
            .a11y_hidden()
    } else {
        el().key("splitter-spacer-main")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h_full()
            .a11y_hidden()
    };
    let wb_spacer = if maximized {
        el().key("splitter-spacer-workbench")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h_full()
            .a11y_hidden()
    } else {
        el().key("splitter-spacer-workbench")
            .w(if show_wb_splitter {
                workbench_width
            } else {
                0.0
            })
            .min_w(0.0)
            .h_full()
            .a11y_hidden()
    };
    let splitter_track = row()
        .key(if state.nav == PrimaryNav::Usage {
            "usage-splitter-track"
        } else {
            "content-splitter-track"
        })
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .child(
            el().key("splitter-spacer-sidebar")
                .w(if show_sidebar {
                    state.sidebar_width
                } else {
                    0.0
                })
                .min_w(0.0)
                .h_full()
                .a11y_hidden(),
        )
        .child(build_vertical_splitter_anchor(
            SplitterId::Sidebar,
            show_sidebar,
            false,
            state,
            &t,
        ))
        .child(main_spacer)
        .child(build_vertical_splitter_anchor(
            SplitterId::Workbench,
            show_workbench && !compact_workbench,
            maximized,
            state,
            &t,
        ))
        .child(wb_spacer);

    let in_app_cua_pips = cua_pip_overlay::build_in_app_cua_floating_previews(state, &t);

    // Non-hit top border rim drawn above inner panes so sidebar/main/workbench fills never paint
    // over the 1px rounded container border (works identically in both solid and transparent glass
    // window modes).
    let container_border_rim = el()
        .key("unified-content-container-border")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(12.0)
        .border(1.0, t.container_border)
        .a11y_hidden();

    let mut content_container = el()
        .key("unified-content-container")
        .w_full()
        .h_full()
        .radius(12.0)
        .fill(t.container_bg)
        .clip_rounded(12.0)
        .on_layout(|s: &mut DesktopState, rect| {
            if rect[2] > 320.0 {
                let changed = (s.content_width - rect[2]).abs() > 0.5;
                s.content_width = rect[2];
                if changed
                    || (s.show_workbench() && s.current_workbench().width > s.workbench_split_max())
                {
                    s.clamp_panes_to_content_width();
                }
            }
            if rect[3] > 200.0 {
                s.content_height = rect[3];
            }
        })
        .child(panes_row)
        .children(workbench_overlay)
        .child(splitter_track)
        .child(container_border_rim)
        .children(in_app_cua_pips);
    if !t.reduce_motion {
        content_container = content_container.motion(PANEL_SPRING);
    }

    if matches!(
        state.active_splitter,
        Some(SplitterId::Sidebar | SplitterId::Workbench | SplitterId::FileExplorer)
    ) {
        content_container = content_container.child(
            el().key("content-splitter-drag-shield")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .hit()
                .cursor(Cursor::ResizeEw)
                .fill(Color::TRANSPARENT)
                .a11y_hidden()
                .transition(Transition::none()),
        );
    }

    let content_frame = el()
        .key("content-ring-frame")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .pr(RING_MARGIN)
        .pb(RING_MARGIN)
        .child(content_container);

    let lower = row()
        .key("window-lower-row")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(icon_rail)
        .child(content_frame);

    let frost_surface = col()
        .key("frosted-veil-layer")
        .w_full()
        .h_full()
        .fill(if state.frosted_chrome && cfg!(target_os = "macos") {
            t.frost_veil
        } else {
            Color::TRANSPARENT
        })
        .child(topbar)
        .child(lower);

    let mut window_root = col()
        .key("pigcode-window-root")
        .w_full()
        .h_full()
        .on_layout(|s: &mut DesktopState, rect| {
            if rect[2] > 60.0 && rect[3] > 60.0 {
                s.window_size = [rect[2], rect[3]];
            }
        })
        .child(frost_surface);

    if state.frosted_chrome {
        if cfg!(target_os = "macos") {
            // OpenBot-style full transparent window mode: behind-window vibrancy spans the entire
            // window (`Sidebar` in dark mode, `Popover` in light mode) while `frost_veil` and
            // translucent `container_bg` tint the outer frame and inner workspace card.
            let mac_material = if dark {
                SystemMaterial::Sidebar
            } else {
                SystemMaterial::Popover
            };
            window_root = window_root.system_material(mac_material).fill(t.ring_bg);
        } else if cx.window_backdrop().is_active() && state.window_focused {
            window_root = window_root.fill(Color::TRANSPARENT);
        } else {
            window_root = window_root.fill(t.ring_bg);
        }
    } else {
        window_root = window_root.fill(t.ring_bg);
    }

    if state.nav == PrimaryNav::Bots {
        bots::mount_dialogs(state, &t, &mut layer);
    }
    command_palette::mount_command_palette(state, &t, &mut layer);
    kb::quick_switcher::mount_kb_quick_switcher(state, &t, &mut layer);
    kb::ask::mount(state, &t, &mut layer);
    kb::distill_modal::mount_kb_distill_modal(state, &t, &mut layer);
    kb::review::mount(state, &t, &mut layer);
    kb::setup::mount(state, &t, &mut layer);
    kb::capture::mount(state, &t, &mut layer);
    kb::deadline::mount(state, &t, &mut layer);
    onboarding::mount_onboarding_modal(state, &t, &mut layer);
    mount_image_lightbox(state, &t, &mut layer);
    mount_automation_pip_capsule(state, &t, &mut layer);

    if let Some(msg) = &state.toast_message {
        // Only explicit actions handle clicks so workspace controls stay usable.
        let close = settings::instant_interactive(
            t.kit.focus_ring(
                el().key("desktop-toast-close")
                    .role("button")
                    .label("关闭提示")
                    .focusable(true)
                    .cursor(t.interactive_cursor())
                    .size(22.0, 22.0)
                    .center()
                    .radius(6.0)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(|s: &mut DesktopState| {
                        s.toast_message = None;
                        s.toast_expires_at = None;
                    })
                    .child(icon(&icons::CLOSE, 12.0).color(t.text_muted).a11y_hidden()),
                1.0,
                1.0,
            ),
        );
        let toast = el()
            .key("desktop-toast-wrap")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .pb(18.0)
            .px(18.0)
            .justify_end()
            .items_end()
            .child(
                row()
                    .key("desktop-toast")
                    .role("status")
                    .label(msg.clone())
                    .min_w(0.0)
                    .max_w(364.0)
                    .pl(11.0)
                    .pr(7.0)
                    .py(9.0)
                    .gap(10.0)
                    .center_y()
                    .radius(12.0)
                    .fill(t.elevated_bg)
                    .border(1.0, t.settings_card_border)
                    .box_shadow(t.overlay_shadow_key)
                    .child(
                        el().size(24.0, 24.0)
                            .center()
                            .radius(7.0)
                            .fill(t.settings_badge_bg)
                            .a11y_hidden()
                            .child(icon(&icons::INFO_CIRCLE, 16.0).color(t.text_secondary)),
                    )
                    .child(
                        text(msg.clone())
                            .font(t.ty_ui)
                            .color(t.text_primary)
                            .wrap_anywhere()
                            .max_lines(4)
                            .shrink()
                            .a11y_hidden(),
                    )
                    .children(kb::trash::undo_button(state, &t))
                    .child(close),
            );
        layer.push(toast);
    }

    rune_kit::root(window_root, layer)
        .on_key_preview(handle_global_shortcut)
        .on_any_press(|s: &mut DesktopState, _btn, _ev, tx| {
            s.record_user_interaction(std::time::Instant::now());
            tx.live_only();
        })
        .on_paste_content(|s: &mut DesktopState, content, tx| {
            if s.nav == PrimaryNav::KnowledgeBase {
                if tx.focused() != Some("kb-workspace-root") || !s.kb_paste_images(content, tx) {
                    s.kb_paste_selection(content.text(), tx);
                }
                return;
            }
            if let Some(terminal) = s.focused_terminal_mut() {
                terminal.paste(content.text());
                return;
            }
            let was_expanded = s.composer.is_expanded(false);
            if s.handle_composer_paste(content) && s.composer.is_expanded(false) != was_expanded {
                tx.focus_when_shown("composer_input", false);
            }
        })
}

/// Mounts a minimal floating PiP status capsule ONLY while Computer Use or Browser Use automation
/// is actively running / awaiting human takeover / tripped (zero clutter when idle).
fn mount_automation_pip_capsule(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    use pigcode_browser_engine::TabControlState;

    // Yield to the OS-level standalone native CUA Auto-PiP overlay when it is visible
    // (unless tripped for urgent visibility).
    let cu = &state.workbench.computer_use_pane;
    let bp = &state.workbench.browser_pane;
    let active_tid = match &state.home_view {
        crate::state::HomeView::Thread(tid) => Some(tid.as_str()),
        _ => None,
    };
    let has_cua_pip = active_tid.is_some_and(|tid| {
        state.cua_pip.has_visible_window_for_thread(
            tid,
            Some(crate::state::AutomationPreviewKind::ComputerUse),
        )
    });
    let has_browser_pip = active_tid.is_some_and(|tid| {
        state
            .cua_pip
            .has_visible_window_for_thread(tid, Some(crate::state::AutomationPreviewKind::Browser))
    });
    let cu_tripped = cu.kill_switch.is_tripped();
    // In-app CUA floating cards already show urgent red `已紧急停止` + `恢复`, so yield the
    // legacy status capsule whenever an in-app CUA preview card is visible.
    let cu_active = cu_tripped && !has_cua_pip;
    let bu_active =
        (bp.recording || !matches!(bp.control_state, TabControlState::Idle)) && !has_browser_pip;
    if !cu_active && !bu_active {
        return;
    }
    // Never duplicate status in a floating PiP capsule when the right Workbench already shows the
    // matching Browser panel (except when CUA emergency stop is active for urgent visibility).
    if !cu_active
        && state.workbench.open
        && let Some(active) = state.workbench.active_tab()
        && active.kind == crate::state::WorkbenchTabKind::Browser
    {
        return;
    }

    let cursor = t.interactive_cursor();
    let (dot_color, status_label) = if cu_active {
        (t.danger, "桌面控制已急停")
    } else if matches!(
        bp.control_state,
        TabControlState::AwaitingHumanTakeover { .. }
    ) {
        (t.warning, "浏览器等待人工接管")
    } else if matches!(bp.control_state, TabControlState::AgentControlled { .. }) {
        (t.primary_bg, "Agent 正在操控内置浏览器")
    } else if matches!(bp.control_state, TabControlState::HumanTakenOver { .. }) {
        (t.success, "已由人工接管浏览器")
    } else {
        (t.danger, "浏览器录制中")
    };

    let pill_btn =
        |key: &'static str, label: &'static str, fg: Color, on_click: fn(&mut DesktopState)| {
            el().key(key)
                .role("button")
                .label(label)
                .cursor(cursor)
                .h(24.0)
                .px(9.0)
                .radius(12.0)
                .center()
                .fill(Color::TRANSPARENT)
                .hover(t.hover)
                .press(t.selected)
                .transition(Transition::none())
                .hover_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
                .press_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
                .on_press(on_click)
                .child(text(label).font(t.ty_small).color(fg))
        };

    let mut capsule = row()
        .key("automation-pip-capsule")
        .role("status")
        .h(34.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .radius(17.0)
        .fill(t.elevated_bg)
        .border(0.5, t.control_border)
        .box_shadow(t.overlay_shadow_key)
        .child(el().size(7.0, 7.0).radius(3.5).fill(dot_color))
        .child(text(status_label).font(t.ty_caption).color(t.text_primary));

    if bu_active {
        capsule = capsule.child(pill_btn(
            "pip-view-browser",
            "查看",
            t.text_secondary,
            |s| {
                let active_tid = match &s.home_view {
                    crate::state::HomeView::Thread(tid) => Some(tid.clone()),
                    _ => None,
                };
                if let Some(tid) = active_tid
                    && let Some(tab_id) = s.cua_pip.active_agent_browser_tab.get(&tid).cloned()
                {
                    let url_hint = s
                        .cua_pip
                        .window(&tid, &format!("browser:{tab_id}"))
                        .and_then(|w| w.browser_url.clone())
                        .filter(|u| u.starts_with("http"));
                    s.open_workbench_browser_tab(&tab_id, Some(&tid), url_hint.as_deref());
                } else {
                    s.open_workbench_browser(None);
                }
            },
        ));
        match bp.control_state {
            TabControlState::AgentControlled { .. } => {
                capsule = capsule.child(pill_btn(
                    "pip-browser-takeover",
                    "人工接管",
                    t.warning,
                    |s| s.workbench.browser_pane.take_over(),
                ));
            }
            TabControlState::AwaitingHumanTakeover { .. }
            | TabControlState::HumanTakenOver { .. } => {
                capsule = capsule.child(pill_btn(
                    "pip-browser-return",
                    "交还 Agent",
                    t.primary_bg,
                    |s| s.workbench.browser_pane.return_control(),
                ));
            }
            TabControlState::Idle => {}
        }
    }
    if cu_active {
        capsule = capsule.child(pill_btn("pip-cu-kill", "恢复操控", t.primary_bg, |s| {
            s.toggle_cua_kill_switch();
        }));
    }

    let wrapper = row()
        .key("automation-pip-wrap")
        .pin(Some(0.0), Some(shell::TOPBAR_H + 8.0), Some(0.0), None)
        .justify_center()
        .child(capsule);
    layer.push(wrapper);
}

/// Mounts the full-window zoomable `rune_kit::Preview` image lightbox over a translucent scrim.
fn mount_image_lightbox(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let Some(lb) = &state.image_lightbox else {
        return;
    };
    let scrim_alpha = if t.dark { 0.78 } else { 0.64 };
    layer.push(
        scrim::<DesktopState>("image-lightbox-scrim", |s| {
            s.close_image_lightbox();
        })
        .fill(Color::BLACK.alpha(scrim_alpha)),
    );

    let natural = lb
        .image
        .intrinsic_size()
        .or_else(|| lb.image.size().map(|[w, h]| [w as f32, h as f32]))
        .unwrap_or(lb.natural_size);
    let image_el = el().key("image-lightbox-picture").pixels(lb.image.pixels());

    let preview = Preview::new(
        |s: &mut DesktopState| &mut s.image_lightbox_zoom,
        natural,
        image_el,
    )
    .icons(&icons::MINUS, &icons::PLUS)
    .labels("缩小", "适应窗口", "放大", "关闭预览")
    .on_close(|s: &mut DesktopState, _tx| {
        s.close_image_lightbox();
    })
    .build(
        &state.image_lightbox_zoom,
        &t.kit,
        state.window_size,
        t.reduce_motion,
    );
    layer.push(preview);

    let dim_label = format!(
        "{} × {}",
        natural[0].round() as u32,
        natural[1].round() as u32
    );
    let title_pill = row()
        .key("image-lightbox-header")
        .pin(Some(0.0), Some(12.0), Some(0.0), None)
        .justify_center()
        .child(
            row()
                .px(12.0)
                .py(5.0)
                .gap(8.0)
                .center_y()
                .radius(14.0)
                .fill(t.elevated_bg.alpha(0.92))
                .border(0.5, t.control_border)
                .box_shadow(t.overlay_shadow_key)
                .child(
                    text(lb.title.clone())
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate()
                        .max_w(360.0),
                )
                .child(text(dim_label).font(t.ty_small).color(t.text_muted)),
        );
    layer.push(title_pill);
}

/// Builds the visible 1px hairline between panes without shifting width on hover (no layout jank).
fn build_vertical_divider(
    id: SplitterId,
    visible: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let active = state.active_splitter == Some(id);
    let wrap_key = match id {
        SplitterId::Sidebar => "sidebar-splitter-wrap",
        SplitterId::Workbench => "workbench-splitter-wrap",
        SplitterId::Terminal => "terminal-splitter-wrap",
        SplitterId::FileExplorer => "wb-files-explorer-splitter-wrap",
    };

    divider::Axis::Columns
        .rule(t, divider::handle_key(id), visible, active)
        .key(wrap_key)
}

/// Builds the unoccluded overlay drag handle anchored on top of a vertical divider.
/// When `maximized_edge` is true (`SplitterId::Workbench` in full-width mode), the handle sits
/// just inside `[5..13px]` of the workbench's left edge (or `[0..9px]` when sidebar is closed)
/// so it NEVER shadows `sidebar-splitter-handle` and dragging right smoothly restores split view.
fn build_vertical_splitter_anchor(
    id: SplitterId,
    visible: bool,
    maximized_edge: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let (anchor_key, label) = match id {
        SplitterId::Sidebar => ("sidebar-splitter-anchor", "调整侧栏宽度"),
        SplitterId::Workbench => ("workbench-splitter-anchor", "调整右侧工作台宽度"),
        SplitterId::Terminal => ("terminal-splitter-anchor", "调整底部终端高度"),
        SplitterId::FileExplorer => ("wb-files-explorer-splitter-anchor", "调整文件树宽度"),
    };

    let anchor_w = if visible && !maximized_edge {
        divider::LINE
    } else {
        0.0
    };
    let mut anchor = el().key(anchor_key).w(anchor_w).min_w(anchor_w).h_full();

    if visible {
        let mut hit = divider::Axis::Columns.handle(divider::handle_key(id), label);
        hit = if maximized_edge {
            let offset_x = if state.sidebar_open { 5.0 } else { 0.0 };
            let active = state.active_splitter == Some(id);
            hit.absolute(offset_x, 0.0).w(divider::GRIP).h_full().child(
                el().absolute(0.0, 0.0)
                    .w(divider::LINE)
                    .h_full()
                    .fill(divider::ink(t, active))
                    .group_opacity(if active { 1. } else { 0. }, 1.)
                    .a11y_hidden()
                    .transition(Transition::none()),
            )
        } else {
            hit.pin(
                Some(-divider::PAD),
                Some(0.0),
                Some(-divider::PAD),
                Some(0.0),
            )
        };
        hit = hit
            .on_key(move |s: &mut DesktopState, event: &KeyEvent, tx: &mut Tx| {
                let Some(delta) = divider::Axis::Columns.step(event) else {
                    return false;
                };
                match id {
                    SplitterId::Sidebar => s.set_sidebar_width(s.sidebar_width + delta),
                    SplitterId::Workbench => {
                        s.drag_workbench_to(s.current_workbench().width - delta)
                    }
                    _ => return false,
                }
                if id == SplitterId::Workbench && s.nav == PrimaryNav::Bots {
                    s.persist_ui_prefs();
                }
                tx.instant();
                true
            })
            .on_drag(
                move |s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| match d.phase {
                    Phase::Down => {
                        s.active_splitter = Some(id);
                        match id {
                            SplitterId::Sidebar => s.sidebar_drag_origin_w = Some(s.sidebar_width),
                            SplitterId::Workbench => {
                                let origin = if s.current_workbench().maximized {
                                    s.workbench_full_avail()
                                } else {
                                    s.current_workbench().width
                                };
                                s.workbench_drag_origin_w = Some(origin);
                            }
                            SplitterId::Terminal | SplitterId::FileExplorer => {}
                        }
                    }
                    Phase::Move => {
                        match id {
                            SplitterId::Sidebar => {
                                let origin = s.sidebar_drag_origin_w.unwrap_or(s.sidebar_width);
                                s.set_sidebar_width(origin + d.dx);
                            }
                            SplitterId::Workbench => {
                                let origin = s.workbench_drag_origin_w.unwrap_or_else(|| {
                                    if s.current_workbench().maximized {
                                        s.workbench_full_avail()
                                    } else {
                                        s.current_workbench().width
                                    }
                                });
                                s.drag_workbench_to(origin - d.dx);
                            }
                            SplitterId::Terminal | SplitterId::FileExplorer => {}
                        }
                        tx.instant();
                    }
                    Phase::Up => {
                        s.active_splitter = None;
                        match id {
                            SplitterId::Sidebar => s.sidebar_drag_origin_w = None,
                            SplitterId::Workbench => {
                                s.workbench_drag_origin_w = None;
                                if s.nav == PrimaryNav::Bots {
                                    s.persist_ui_prefs();
                                }
                            }
                            SplitterId::Terminal | SplitterId::FileExplorer => {}
                        }
                    }
                },
            )
            .on_double_press(move |s: &mut DesktopState| match id {
                SplitterId::Sidebar => s.set_sidebar_width(SIDEBAR_DEFAULT_W),
                SplitterId::Workbench => {
                    s.current_workbench_mut().maximized = false;
                    s.current_workbench_mut().width_user_customized = false;
                    s.current_workbench_mut().preferred_width = None;
                    if s.nav == PrimaryNav::Bots {
                        s.bot_workbench_width = None;
                        s.persist_ui_prefs();
                    }
                    let target = s.workbench_default_expanded_width();
                    s.current_workbench_mut().width = target;
                    s.clamp_panes_to_content_width();
                }
                SplitterId::Terminal | SplitterId::FileExplorer => {}
            });
        anchor = anchor.child(hit);
    }

    anchor
}

/// Home, individual assistants and channels keep independent panels. Only
/// the visible panel may consume Escape, after any modal above it is closed.
fn dismiss_workbench_overlay(state: &mut DesktopState) -> bool {
    if !state.show_workbench() {
        return false;
    }
    let home = state.nav == PrimaryNav::Home;
    let panel = state.current_workbench_mut();
    if panel.files.pending_close_dirty_tab.take().is_some() {
        return true;
    }
    if panel.diff_base_picker_open {
        panel.diff_base_picker_open = false;
        return true;
    }
    if panel.browser_more_menu_open {
        panel.browser_more_menu_open = false;
        return true;
    }
    if panel.browser_pane.responsive_preset_menu_open
        || panel.browser_pane.responsive_zoom_menu_open
    {
        panel.browser_pane.responsive_preset_menu_open = false;
        panel.browser_pane.responsive_zoom_menu_open = false;
        return true;
    }
    if home && panel.full_view_chat.menu_open {
        panel.full_view_chat.menu_open = false;
        return true;
    }
    if home
        && panel.maximized
        && panel.full_view_chat.surface == FullViewSurface::SidePane
        && panel.full_view_chat.floating_mode == FloatingChatMode::Expanded
    {
        state.set_full_view_floating_mode(FloatingChatMode::Collapsed, None);
        return true;
    }
    if panel.files.find_open {
        panel.files.close_find();
        return true;
    }
    if panel.add_menu_open {
        panel.add_menu_open = false;
        return true;
    }
    false
}

pub(crate) fn handle_global_shortcut(state: &mut DesktopState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    state.record_user_interaction(std::time::Instant::now());
    if model_picker::handle_model_picker_key(state, ev, tx) {
        return true;
    }
    if state.nav == PrimaryNav::Home
        && matches!(state.home_view, crate::state::HomeView::Schedules)
        && state.home_schedules.confirm.is_none()
        && state.home_schedules.open_popover
            == Some(crate::state::HomeSchedulePopover::FormAgentModel)
        && model_picker::handle_schedule_model_picker_key(state, ev, tx)
    {
        return true;
    }

    let primary = if cfg!(target_os = "macos") {
        ev.mods.cmd
    } else {
        ev.mods.ctrl
    };

    if state.kb.deadline.is_some() {
        return state.kb_deadline_key(ev, tx);
    }
    if state.kb.capture.open {
        return state.kb_capture_key(ev, primary, tx);
    }
    if state.nav == PrimaryNav::KnowledgeBase
        && state.kb.manage_modal.is_some()
        && ev.key != Key::Escape
    {
        return false;
    }

    if ev.key == Key::Escape {
        if state.image_lightbox.is_some() {
            if state.image_lightbox_zoom.owns_escape() {
                state.image_lightbox_zoom.fit(tx);
            } else {
                state.close_image_lightbox();
            }
            return true;
        }
        if state.palette.open {
            state.close_command_palette();
            return true;
        }
        if state.settings.pending_revoke.take().is_some() {
            return true;
        }
        if state.settings.config_host_menu_open {
            state.settings.config_host_menu_open = false;
            return true;
        }
        if state.app_menu.open {
            state.app_menu.open = false;
            state.app_menu.submenu = None;
            return true;
        }
        if state.nav == PrimaryNav::Bots
            && state
                .bot_topic_rename
                .as_ref()
                .is_some_and(|(_, edit)| edit.focused)
        {
            state.bot_topic_rename = None;
            return true;
        }
        if state.nav == PrimaryNav::Home && dismiss_workbench_overlay(state) {
            return true;
        }
        if state.sidebar_menu_open {
            state.sidebar_menu_open = false;
            return true;
        }
        if state.sidebar_context_menu.is_some() {
            state.sidebar_context_menu = None;
            return true;
        }
        if state.file_tree_context_menu.is_some() {
            state.file_tree_context_menu = None;
            return true;
        }
        if state.settings.browser_default_browser_menu_open {
            state.settings.browser_default_browser_menu_open = false;
            return true;
        }
        if state.settings.browser_clear_all_confirm_open {
            state.settings.browser_clear_all_confirm_open = false;
            return true;
        }
        if state.nav == PrimaryNav::KnowledgeBase && state.kb.tree_context_menu.is_some() {
            state.kb.tree_context_menu = None;
            return true;
        }
        if state.user_message_menu.is_some() {
            state.user_message_menu = None;
            return true;
        }
        if state.workbench_subagent_model_picker_open.is_some() {
            state.workbench_subagent_model_picker_open = None;
            return true;
        }
        if state.thread_details_popover_open {
            state.thread_details_popover_open = false;
            return true;
        }
        if state.composer_context_popover_open {
            state.composer_context_popover_open = false;
            return true;
        }
        if state.composer_subagent_popover_open {
            state.composer_subagent_popover_open = false;
            return true;
        }
        if state.onboarding.open {
            state.skip_onboarding();
            return true;
        }
        if state.settings.remote_host_dialog.is_some() {
            state.close_remote_host_dialog(true);
            return true;
        }
        if state.settings.mcp_modal.is_some() {
            state.close_mcp_modal();
            return true;
        }
        if state.settings.skill_import.open {
            state.close_skill_import_modal();
            return true;
        }
        if state.settings.add_agent_wizard.open {
            state.close_add_agent_wizard();
            return true;
        }
        if state.settings.agent_version_picker_open {
            state.settings.agent_version_picker_open = false;
            return true;
        }
        if state.kb.setup.is_some() {
            state.kb_setup_close();
            return true;
        }
        if state.kb.review.open {
            state.kb_review_back();
            return true;
        }
        if state.kb.ask.open {
            if state.kb.ask.menu.take().is_none() {
                state.kb_close_ask();
            }
            return true;
        }
        if state.kb.distill.open {
            if state.kb.distill.picker.take().is_some() {
                return true;
            }
            if state.kb.distill.reviewing {
                state.kb.distill.reviewing = false;
                return true;
            }
            state.kb_close_distill_modal();
            return true;
        }
        if state.kb.quick_switcher.open {
            state.kb_close_quick_switcher();
            return true;
        }
        if state.kb.manage_modal.is_some() {
            if !state.kb.modal_busy() {
                state.kb.manage_modal = None;
            }
            return true;
        }
        if state.kb.inline_rename.is_some() {
            state.kb.inline_rename = None;
            return true;
        }
        if state.nav == PrimaryNav::KnowledgeBase
            && state
                .kb
                .tabs
                .iter_mut()
                .any(|tab| tab.prop_draft.open_choice.take().is_some())
        {
            return true;
        }
        if state.nav == PrimaryNav::KnowledgeBase && !state.kb.settings_open {
            if state.kb.tab_picker.take().is_some() {
                return true;
            }
            for pane in 0..state.kb.panes.len() {
                let Some(tab) = state.kb.pane_active_tab_mut(pane) else {
                    continue;
                };
                if let Some(dv) = tab.data_view.as_mut()
                    && dv.filter_text.preedit().is_none()
                    && dv.dismiss_menus()
                {
                    return true;
                }
                if let Some(graph) = tab.graph.as_mut()
                    && std::mem::take(&mut graph.filter_popover_open)
                {
                    return true;
                }
            }
        }
        if state.kb.kb_switcher_open
            || state.kb.left_more_menu_open
            || state.kb.pane_more_menu_open.is_some()
            || state.kb.type_menu_for.is_some()
        {
            state.kb.kb_switcher_open = false;
            state.kb.left_more_menu_open = false;
            state.kb.pane_more_menu_open = None;
            state.kb.type_menu_for = None;
            return true;
        }
        if state.nav == PrimaryNav::KnowledgeBase
            && !state.kb.settings_open
            && state.kb_close_find(state.kb.active_pane, tx)
        {
            return true;
        }
        if state.settings.custom_acp.open {
            state.close_custom_acp_editor();
            return true;
        }
        if state.settings.pending_confirm_delete_agent_id.is_some() {
            state.settings.pending_confirm_delete_agent_id = None;
            return true;
        }
        if state.model_picker_permission_open {
            state.model_picker_permission_open = false;
            return true;
        }
        if state.project_picker_open
            || state.host_picker_open
            || state.workdir_picker_open
            || state.branch_picker_open
            || state.agent_picker_open
            || state.composer_attach_menu_open
            || state.composer_context_popover_open
            || state.composer_subagent_popover_open
            || state.settings.appearance_open_menu.is_some()
            || state.settings.add_agent_menu_open
            || state.settings.default_host_menu_open
            || state.settings.mcp_project_menu_open
            || state.settings.skills_project_menu_open
            || state.settings.browser_default_browser_menu_open
            || state.usage.ring_menu_open
            || state.usage.open_dropdown.is_some()
            || state.general_defaults_menu.is_some()
            || state.subagent_editor.open_menu.is_some()
        {
            state.project_picker_open = false;
            state.host_picker_open = false;
            state.workdir_picker_open = false;
            state.branch_picker_open = false;
            state.agent_picker_open = false;
            state.composer_attach_menu_open = false;
            state.composer_context_popover_open = false;
            state.composer_subagent_popover_open = false;
            state.model_picker_permission_open = false;
            state.settings.appearance_open_menu = None;
            state.settings.add_agent_menu_open = false;
            state.settings.default_host_menu_open = false;
            state.settings.mcp_project_menu_open = false;
            state.settings.skills_project_menu_open = false;
            state.settings.browser_default_browser_menu_open = false;
            state.usage.ring_menu_open = false;
            state.usage.open_dropdown = None;
            state.general_defaults_menu = None;
            state.subagent_editor.open_menu = None;
            return true;
        }
        if state.nav == PrimaryNav::Home
            && matches!(state.home_view, crate::state::HomeView::Schedules)
        {
            if state.home_schedules.confirm.is_some() {
                state.home_schedules.confirm = None;
                return true;
            }
            if state.home_schedules.open_popover.is_some() {
                state.home_schedules.open_popover = None;
                return true;
            }
            if state.home_schedules.mode != crate::state::HomeSchedulesViewMode::List {
                state.request_home_schedule_back();
                return true;
            }
        }
        if state.nav == PrimaryNav::Usage && state.usage.selected_log_id.is_some() {
            state.usage.selected_log_id = None;
            return true;
        }
        if bots::handle_bots_escape(state) {
            return true;
        }
        if state.approval_deny_feedback_open {
            state.approval_deny_feedback_open = false;
            return true;
        }
        if let Some(trig) = state.composer.active_trigger() {
            state.composer.popup_dismissed_at = Some(trig.range.start);
            return true;
        }
        return false;
    }

    if !ev.mods.cmd
        && !ev.mods.ctrl
        && !ev.mods.alt
        && matches!(ev.key, Key::Up | Key::Down)
        && state.nav == PrimaryNav::Usage
        && state.usage.top_tab == crate::state::UsageTopTab::Analytics
        && state.usage.detail_tab == crate::state::UsageDetailTab::RecentLogs
        && state.usage.selected_log_id.is_some()
        && state.usage.open_dropdown.is_none()
        && !state.palette.open
    {
        let delta = if ev.key == Key::Up { -1 } else { 1 };
        let _ = state.select_adjacent_usage_log(delta);
        return true;
    }

    if primary
        && ev.key == Key::Enter
        && !ev.mods.shift
        && !ev.mods.alt
        && state.nav == PrimaryNav::Home
        && !state.palette.open
        && !state.approval_deny_feedback_open
        && !state.composer.has_content()
        && state.try_quick_confirm_pending_request()
    {
        return true;
    }

    let cmd_char = match &ev.key {
        Key::Command(ch) => Some(ch.to_ascii_lowercase()),
        Key::Text(s) if primary => s.chars().next().map(|c| c.to_ascii_lowercase()),
        _ => None,
    };

    if let Some(ch) = cmd_char {
        if state.nav == PrimaryNav::KnowledgeBase
            && !state.kb.settings_open
            && !state.palette.open
            && !state.kb.quick_switcher.open
            && !state.kb.ask.open
            && !state.kb.review.open
            && state.kb.setup.is_none()
            && !state.kb.distill.open
            && state.kb.inline_rename.is_none()
            && !state
                .kb
                .focused_tab()
                .is_some_and(|tab| tab.editor.active_edit.preedit().is_some())
            && !ev.mods.alt
        {
            match (ch, ev.mods.shift) {
                ('t', true) => {
                    state.kb_reopen_closed();
                    return true;
                }
                ('[' | ']', false) => {
                    state.kb_navigate_history(state.kb.active_pane, ch == ']', tx);
                    return true;
                }
                _ => {}
            }
        }
        match (ch, ev.mods.shift) {
            ('k', false) => {
                if state.palette.open {
                    state.close_command_palette();
                } else {
                    state.open_command_palette(tx);
                }
                return true;
            }
            ('n', true)
                if state.kb_feature_enabled()
                    && !state.kb.quick_switcher.open
                    && !state.kb.distill.open
                    && !state.palette.open
                    && !ev.mods.alt =>
            {
                state.kb_open_capture(false, tx);
                return true;
            }
            ('n', false) => {
                if state.nav == PrimaryNav::KnowledgeBase {
                    state.kb_create_blank_note(String::new());
                } else {
                    state.open_new_thread(tx);
                }
                return true;
            }
            ('o', true)
                if state.nav == PrimaryNav::KnowledgeBase && state.kb_open_outline_search(tx) =>
            {
                return true;
            }
            ('o', false) => {
                if state.kb_feature_enabled() {
                    if state.kb.quick_switcher.open {
                        state.kb_close_quick_switcher();
                    } else {
                        state.kb_open_quick_switcher(tx);
                    }
                    return true;
                }
            }
            ('w', false)
                if state.nav == PrimaryNav::KnowledgeBase
                    && !state.kb.settings_open
                    && state.kb.manage_modal.is_none()
                    && !state.kb.quick_switcher.open
                    && let Some(id) = state.kb.focused_tab().map(|tab| tab.id.clone()) =>
            {
                state.kb_close_tab(state.kb.active_pane, &id);
                return true;
            }
            ('s', false) => {
                if state.nav == PrimaryNav::KnowledgeBase
                    && let Some(tid) = state.kb.focused_tab().map(|tb| tb.id.clone())
                {
                    state.kb_save_tab_now(&tid);
                    return true;
                }
                if state.show_workbench()
                    && state.active_workbench_file_path().is_some_and(|p| {
                        state.current_workbench().files.is_editing(&p)
                            || state.current_workbench().files.is_dirty(&p)
                    })
                {
                    let _ = state.save_active_file_draft();
                    return true;
                }
            }
            ('l', false)
                if state.nav == PrimaryNav::KnowledgeBase
                    && !ev.mods.alt
                    && state.kb_open_line(state.kb.active_pane, tx) =>
            {
                return true;
            }
            ('g', backwards)
                if state.nav == PrimaryNav::KnowledgeBase
                    && !state.kb.settings_open
                    && !state.kb.quick_switcher.open
                    && state.kb_step_find(state.kb.active_pane, backwards, tx) =>
            {
                return true;
            }
            ('f', false) => {
                if state.nav == PrimaryNav::KnowledgeBase
                    && state.kb_open_find(state.kb.active_pane, tx)
                {
                    return true;
                }
                if state.show_workbench()
                    && state.current_workbench().active_tab().is_some_and(|tab| {
                        matches!(
                            tab.kind,
                            crate::state::WorkbenchTabKind::Files
                                | crate::state::WorkbenchTabKind::FilePreview(_)
                        )
                    })
                {
                    state.current_workbench_mut().files.open_find(tx);
                    return true;
                }
            }
            ('f', true) => {
                state.toggle_workbench_maximize();
                return true;
            }
            ('b', true) => {
                state.toggle_sidebar();
                return true;
            }
            ('r', true) => {
                state.toggle_workbench();
                return true;
            }
            ('j', false) => {
                state.toggle_terminal_drawer();
                return true;
            }
            (',', false) => {
                if state.nav == PrimaryNav::Settings {
                    state.nav = PrimaryNav::Home;
                    state.sync_cua_pip_overlays();
                } else {
                    state.open_settings(SettingsSection::Agents);
                }
                return true;
            }
            _ => {}
        }
    }

    false
}
