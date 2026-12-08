//! Cascading in-app multi-window floating live previews for **both** Browser Use (per tab) and
//! Computer Use (per target app/window) + lightweight OS-level click-through top-center CUA
//! operation indicator.
//!
//! Architecture:
//! - Each chat session (`thread_id`) owns an independent stack of floating preview windows inside
//!   Pigcode's `unified-content-container` — never force-splitting the screen or spawning extra
//!   external OS preview windows.
//! - Opening multiple browser tabs or multiple desktop apps in the same session cascades each new
//!   floating window diagonally (`-28px` X, `-34px` Y) so every background window's full 32px
//!   titlebar stays readable and clickable.
//! - Each window has its own independent GPU pixel buffer (`BrowserPaneState::tab_pixels_for` for
//!   each browser tab, `ComputerUsePaneState::window_preview` for each desktop app), independent
//!   drag position, double-click header reset, click-to-front z-order promotion, minimize-to-pill,
//!   Workbench expansion (`[◧]`), and dismiss (`[×]`).
//! - When the right Workbench already shows a specific browser `tab_id` (or Computer Use), only
//!   the matching floating preview window yields; sibling preview windows in the same session stay
//!   visible for side-by-side reference.
//! - For Computer Use only, a single global click-through OS-level top-center safety indicator
//!   (`OverlayInput::None`, `KeyPolicy::None`) stays visible while any CUA window is actively
//!   dispatching desktop input so the `Ctrl+Shift+Esc` emergency stop cue remains visible above
//!   external apps.

use pigcode_browser_engine::TabControlState;
use rune::{
    Align, Anim, App, AppHandle, Color, Cursor, Cx, Drag, El, KeyPolicy, OverlayHandle,
    OverlayInput, OverlayLevel, OverlayOptions, OverlayPlacement, OverlaySpec, ScreenEdge, Shadow,
    SurfaceFit, TextStyle, Transition, Tx, col, el, hairline, icon, row, text,
};

use crate::state::{
    AutomationPreviewKind, DesktopState, FloatingChatAnchor, FloatingPreviewWindow,
    FullViewSurface, HomeView, PrimaryNav, WorkbenchTabKind,
};
use crate::ui::icons;
use crate::ui::theme::{PigcodeTheme, hex_rgba};

pub const CUA_INDICATOR_WIDTH: f32 = 440.0;
pub const CUA_INDICATOR_HEIGHT: f32 = 46.0;

fn rgb(r: u8, g: u8, b: u8) -> Color {
    hex_rgba(r, g, b, 1.0)
}

/// Builds deterministic Rune element keys for a given floating preview window (`window_id`) and
/// sub-part (`card`, `header`, `stage`, `pixels`, `status-badge`, `footer`, `workbench-btn`,
/// `minimize-btn`, `close-btn`, `takeover-btn`, `return-btn`, `kill-btn`).
#[must_use]
pub fn floating_preview_key(window_id: &str, part: &str) -> String {
    format!("in-app-pip-{part}:{window_id}")
}

/// Interactive command dispatched from an in-app floating preview window to `DesktopState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CuaPipAction {
    BringToFront,
    FocusTargetApp,
    OpenInWorkbench,
    ToggleKillSwitch,
    TakeOverBrowser,
    ReturnBrowser,
    Dismiss,
}

/// Pure UI state rendered inside the click-through top-center CUA operation indicator `Overlay`.
#[derive(Default)]
pub struct CuaIndicatorOverlayState {
    pub dark: bool,
    pub target_app: String,
    pub action_label: String,
}

/// Registers the lightweight click-through top-center CUA operation indicator on `app` before
/// `App::run()` and excludes its native window number from CUA captures.
pub fn register_cua_indicator_overlay(
    app: &mut App<DesktopState>,
    main_handle: AppHandle<DesktopState>,
) -> OverlayHandle<CuaIndicatorOverlayState> {
    let ind_spec = OverlaySpec::new(
        "Pigcode CUA Indicator",
        (CUA_INDICATOR_WIDTH, CUA_INDICATOR_HEIGHT),
        view_cua_indicator,
    )
    .options(OverlayOptions {
        placement: Some(OverlayPlacement::Edge {
            edge: ScreenEdge::Top,
            margin: 14.0,
            align: Align::Center,
            inset: 0.0,
        }),
        level: OverlayLevel::AboveStatus,
        exclude_from_capture: cfg!(not(target_os = "macos")),
        keys: KeyPolicy::None,
        input: OverlayInput::None,
        prewarm: false,
        ..Default::default()
    })
    .on_created(move |created| {
        if let Some(wn) = created.window_number {
            main_handle.update(move |s, _tx| {
                s.workbench
                    .computer_use_pane
                    .excluded_windows
                    .add(u64::from(wn));
            });
        }
    });

    app.overlay(ind_spec, CuaIndicatorOverlayState::default())
}

/// Computes the bottom-right clearance reserve so auto-cascaded in-app floating preview windows
/// never collide with the bottom composer dock (when Workbench is closed on narrower windows or in
/// full-width mode) or with a BottomRight Full View Floating Chat Host.
#[must_use]
pub fn in_app_pip_bottom_reserve(state: &DesktopState) -> f32 {
    if !state.workbench.open && (state.appearance.full_width_page || state.main_col_width < 1440.0)
    {
        state.composer_dock_height.max(68.0) + 8.0
    } else if state.workbench.open
        && state.workbench.maximized
        && state.workbench.full_view_chat.surface == FullViewSurface::SidePane
        && state.workbench.full_view_chat.anchor == FloatingChatAnchor::BottomRight
    {
        state.workbench.full_view_chat.estimated_card_size()[1] + 16.0
    } else {
        0.0
    }
}

/// Builds all visible **cascading in-app floating live preview windows** for the currently active
/// chat session (`HomeView::Thread`), ordered back-to-front by z-order so Rune composites later
/// windows smoothly above earlier ones.
pub fn build_in_app_cua_floating_previews(state: &DesktopState, t: &PigcodeTheme) -> Vec<El> {
    if state.nav != PrimaryNav::Home {
        return Vec::new();
    }
    let HomeView::Thread(ref active_tid) = state.home_view else {
        return Vec::new();
    };

    let visible = state.cua_pip.visible_windows_for_thread(active_tid);
    if visible.is_empty() {
        return Vec::new();
    }

    let bp = &state.workbench.browser_pane;
    let cu = &state.workbench.computer_use_pane;
    let showing_full_view_conversation = state.workbench.maximized
        && state.workbench.full_view_chat.surface == FullViewSurface::Conversation;
    let active_wb_tab = (state.workbench.open && !showing_full_view_conversation)
        .then(|| state.workbench.active_tab())
        .flatten();

    let active_thread_prefix = format!("{active_tid}::");
    let active_cu_key = cu
        .active_preview_key
        .as_deref()
        .filter(|k| k.starts_with(&active_thread_prefix));

    // Filter out only the specific window already displayed in the right Workbench so sibling
    // tabs or desktop apps in the same session remain visible.
    let renderable: Vec<&FloatingPreviewWindow> = visible
        .into_iter()
        .filter(|win| {
            let Some(wb_tab) = active_wb_tab else {
                return true;
            };
            match win.kind {
                AutomationPreviewKind::Browser => {
                    if wb_tab.kind != WorkbenchTabKind::Browser {
                        return true;
                    }
                    let Some(tab_id) = win.browser_tab_id.as_deref() else {
                        return false;
                    };
                    let wb_tab_matches = wb_tab.id.strip_prefix("tab:browser:") == Some(tab_id)
                        || (wb_tab.id == "tab:browser" && bp.tab_id == tab_id);
                    !wb_tab_matches
                }
                AutomationPreviewKind::ComputerUse => {
                    if wb_tab.kind != WorkbenchTabKind::ComputerUse {
                        return true;
                    }
                    // When a specific CUA window was expanded into Workbench, yield only that card
                    // so sibling desktop apps in the same session remain visible.
                    if let Some(active_key) = active_cu_key {
                        win.preview_cache_key() != active_key
                    } else {
                        false
                    }
                }
            }
        })
        .collect();

    if renderable.is_empty() {
        return Vec::new();
    }

    let cua_count = state
        .cua_pip
        .windows
        .iter()
        .filter(|w| w.thread_id == *active_tid && w.kind == AutomationPreviewKind::ComputerUse)
        .count();
    let total = renderable.len();

    renderable
        .into_iter()
        .enumerate()
        .map(|(idx, win)| build_single_floating_window(state, t, win, idx + 1 == total, cua_count))
        .collect()
}

fn build_single_floating_window(
    state: &DesktopState,
    t: &PigcodeTheme,
    pip: &FloatingPreviewWindow,
    is_topmost: bool,
    cua_window_count: usize,
) -> El {
    let is_browser = pip.kind == AutomationPreviewKind::Browser;
    let bp = &state.workbench.browser_pane;
    let cu = &state.workbench.computer_use_pane;
    let tripped = !is_browser && cu.kill_switch.is_tripped();

    let tab_control_state = if is_browser {
        pip.browser_tab_id
            .as_deref()
            .and_then(|tid| {
                bp.tab_entry(tid)
                    .map(|e| &e.control_state)
                    .or_else(|| (tid == bp.tab_id.as_str()).then_some(&bp.control_state))
            })
            .unwrap_or(&TabControlState::Idle)
    } else {
        &TabControlState::Idle
    };
    let browser_awaiting = is_browser
        && matches!(
            tab_control_state,
            TabControlState::AwaitingHumanTakeover { .. }
        );
    let active = pip.active;
    let completed = pip.completed;
    let cursor = t.interactive_cursor();
    let is_dragging = pip.drag_origin.is_some();

    let container_size = [state.content_width, state.content_height];
    let bottom_reserve = in_app_pip_bottom_reserve(state);
    let [card_w, card_h] = pip.card_size();
    let [x, y] = pip.resolved_position(container_size, bottom_reserve);

    let base_border = if tripped {
        t.danger.alpha(0.75)
    } else if browser_awaiting {
        t.warning.alpha(0.75)
    } else if completed {
        t.success.alpha(0.65)
    } else {
        t.control_border
    };
    let border_col = if is_topmost {
        base_border
    } else {
        base_border.alpha(0.72)
    };
    let status_dot_col = if tripped {
        t.danger
    } else if browser_awaiting {
        t.warning
    } else if completed {
        t.success
    } else if active {
        t.primary_bg
    } else {
        t.text_muted
    };

    let tab_entry = pip
        .browser_tab_id
        .as_deref()
        .and_then(|tid| bp.tab_entry(tid));
    let target_title = if !pip.target_app.trim().is_empty() && pip.target_app != "内置浏览器" {
        pip.target_app.clone()
    } else if is_browser {
        tab_entry
            .map(|e| e.title.trim())
            .filter(|title| !title.is_empty() && *title != "Agent 浏览器")
            .or_else(|| {
                (pip.browser_tab_id.as_deref() == Some(bp.tab_id.as_str()))
                    .then(|| bp.title.trim())
                    .filter(|title| !title.is_empty() && *title != "Agent 浏览器")
            })
            .unwrap_or("内置浏览器")
            .to_owned()
    } else if !pip.target_app.trim().is_empty() {
        pip.target_app.clone()
    } else {
        cu.display_capture_label()
    };

    let action_label = if pip.action_label.trim().is_empty() {
        if completed {
            if is_browser {
                "浏览已完成".to_owned()
            } else {
                "桌面操控已完成".to_owned()
            }
        } else if is_browser {
            "浏览器实时画面".to_owned()
        } else {
            "实时观察中".to_owned()
        }
    } else {
        pip.action_label.clone()
    };

    let tid_drag = pip.thread_id.clone();
    let wid_drag = pip.id.clone();
    let tid_press = pip.thread_id.clone();
    let wid_press = pip.id.clone();
    let tid_reset = pip.thread_id.clone();
    let wid_reset = pip.id.clone();

    let drag_handle = row()
        .key(floating_preview_key(&pip.id, "header"))
        .role("button")
        .label(if is_browser {
            format!("拖动或置顶浏览器预览窗「{target_title}」（双击复位）")
        } else {
            format!("拖动或置顶桌面预览窗「{target_title}」（双击复位）")
        })
        .help("单击置顶 · 拖动移动 · 双击复位")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .pl(10.0)
        .pr(4.0)
        .gap(6.0)
        .center_y()
        .cursor(if is_dragging {
            Cursor::Grabbing
        } else {
            Cursor::Grab
        })
        .on_press(move |s: &mut DesktopState| {
            s.handle_cua_pip_action(&tid_press, &wid_press, CuaPipAction::BringToFront);
        })
        .on_drag(move |s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
            let csize = [s.content_width, s.content_height];
            let reserve = in_app_pip_bottom_reserve(s);
            s.cua_pip
                .handle_drag(&tid_drag, &wid_drag, [d.dx, d.dy], d.phase, csize, reserve);
            if matches!(d.phase, rune::Phase::Move) {
                tx.instant();
            }
        })
        .on_double_press(move |s: &mut DesktopState| {
            s.cua_pip.reset_position(&tid_reset, &wid_reset);
        })
        .child(
            el().size(7.0, 7.0)
                .radius(3.5)
                .fill(status_dot_col)
                .a11y_hidden(),
        )
        .child(
            text(target_title.clone())
                .font(t.ty_caption)
                .color(if is_topmost {
                    t.text_primary
                } else {
                    t.text_secondary
                })
                .truncate()
                .shrink()
                .min_w(0.0),
        )
        .child(
            text(action_label)
                .font(t.ty_small)
                .color(t.text_muted)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        );

    let icon_btn = |key: String,
                    label: &'static str,
                    glyph: &'static rune::Icon,
                    on_press: Box<dyn Fn(&mut DesktopState) + 'static>| {
        el().key(key)
            .role("button")
            .label(label)
            .help(label)
            .size(22.0, 22.0)
            .radius(6.0)
            .center()
            .cursor(cursor)
            .hover(t.hover)
            .press(t.selected)
            .transition(Transition::none())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| on_press(s))
            .child(icon(glyph, 11.5).color(t.text_secondary))
    };

    let context_pill = if is_browser {
        match tab_control_state {
            TabControlState::AgentControlled { .. } => {
                let tid = pip.thread_id.clone();
                let wid = pip.id.clone();
                Some(
                    el().key(floating_preview_key(&pip.id, "takeover-btn"))
                        .role("button")
                        .label("人工接管浏览器")
                        .help("展开工作台并人工接管该标签页")
                        .h(20.0)
                        .px(7.0)
                        .radius(10.0)
                        .center()
                        .cursor(cursor)
                        .fill(t.warning.alpha(0.14))
                        .hover(t.warning.alpha(0.22))
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press(move |s: &mut DesktopState| {
                            s.handle_cua_pip_action(&tid, &wid, CuaPipAction::TakeOverBrowser);
                        })
                        .child(text("接管").font(t.ty_small).color(t.warning).single_line()),
                )
            }
            TabControlState::AwaitingHumanTakeover { .. }
            | TabControlState::HumanTakenOver { .. } => {
                let tid = pip.thread_id.clone();
                let wid = pip.id.clone();
                Some(
                    el().key(floating_preview_key(&pip.id, "return-btn"))
                        .role("button")
                        .label("交还浏览器给 Agent")
                        .help("交还该标签页控制权给 Agent")
                        .h(20.0)
                        .px(7.0)
                        .radius(10.0)
                        .center()
                        .cursor(cursor)
                        .fill(t.primary_bg.alpha(0.14))
                        .hover(t.primary_bg.alpha(0.22))
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press(move |s: &mut DesktopState| {
                            s.handle_cua_pip_action(&tid, &wid, CuaPipAction::ReturnBrowser);
                        })
                        .child(
                            text("交还")
                                .font(t.ty_small)
                                .color(t.primary_bg)
                                .single_line(),
                        ),
                )
            }
            TabControlState::Idle => None,
        }
    } else if !pip.minimized || tripped {
        let tid = pip.thread_id.clone();
        let wid = pip.id.clone();
        Some(
            el().key(floating_preview_key(&pip.id, "kill-btn"))
                .role("button")
                .label(if tripped { "恢复操控" } else { "急停" })
                .help(if tripped {
                    "恢复桌面操控"
                } else {
                    "紧急停止桌面操控"
                })
                .h(20.0)
                .px(7.0)
                .radius(10.0)
                .center()
                .cursor(cursor)
                .fill(if tripped {
                    t.primary_bg.alpha(0.14)
                } else {
                    t.danger.alpha(0.12)
                })
                .hover(if tripped {
                    t.primary_bg.alpha(0.22)
                } else {
                    t.danger.alpha(0.20)
                })
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(move |s: &mut DesktopState| {
                    s.handle_cua_pip_action(&tid, &wid, CuaPipAction::ToggleKillSwitch);
                })
                .child(
                    text(if tripped { "恢复" } else { "急停" })
                        .font(t.ty_small)
                        .color(if tripped { t.primary_bg } else { t.danger })
                        .single_line(),
                ),
        )
    } else {
        None
    };

    let tid_min = pip.thread_id.clone();
    let wid_min = pip.id.clone();
    let min_btn = icon_btn(
        floating_preview_key(&pip.id, "minimize-btn"),
        if pip.minimized {
            "展开预览窗"
        } else {
            "折叠预览窗"
        },
        if pip.minimized {
            &icons::MAXIMIZE_2
        } else {
            &icons::MINUS
        },
        Box::new(move |s| s.cua_pip.toggle_minimized(&tid_min, &wid_min)),
    );

    let tid_wb = pip.thread_id.clone();
    let wid_wb = pip.id.clone();
    let wb_btn = icon_btn(
        floating_preview_key(&pip.id, "workbench-btn"),
        if is_browser {
            "在右侧工作台打开交互浏览器"
        } else {
            "在右侧工作台查看"
        },
        &icons::PANEL_RIGHT,
        Box::new(move |s| s.handle_cua_pip_action(&tid_wb, &wid_wb, CuaPipAction::OpenInWorkbench)),
    );

    let tid_close = pip.thread_id.clone();
    let wid_close = pip.id.clone();
    let close_btn = icon_btn(
        floating_preview_key(&pip.id, "close-btn"),
        "关闭该悬浮预览",
        &icons::CLOSE,
        Box::new(move |s| s.handle_cua_pip_action(&tid_close, &wid_close, CuaPipAction::Dismiss)),
    );

    let header_alpha = if t.dark {
        if is_topmost { 0.62 } else { 0.48 }
    } else if is_topmost {
        0.78
    } else {
        0.64
    };
    let header = row()
        .w_full()
        .h(32.0)
        .pr(6.0)
        .gap(2.0)
        .center_y()
        .fill(t.field_bg.alpha(header_alpha))
        .child(drag_handle)
        .children(context_pill)
        .child(wb_btn)
        .child(min_btn)
        .child(close_btn);

    let card = col()
        .key(floating_preview_key(&pip.id, "card"))
        .absolute(x, y)
        .size(card_w, card_h)
        .radius(12.0)
        .fill(t.elevated_bg)
        .border(1.0, border_col)
        .box_shadow(t.overlay_shadow_key)
        .clip_rounded(12.0)
        .transition(Transition::none())
        .child(header);

    if pip.minimized {
        return card;
    }

    let cache_key = pip.preview_cache_key();
    let frame_pixels: Option<rune::Pixels> = if is_browser {
        pip.browser_tab_id
            .as_deref()
            .filter(|tid| !tid.starts_with("pending:"))
            .and_then(|tid| bp.tab_pixels_for(tid))
    } else if let Some(wp) = cu.window_preview(&cache_key)
        && wp.frame_count > 0
    {
        Some(wp.pixels.clone())
    } else if cua_window_count == 1 && cu.has_rendered_thread(&pip.thread_id) {
        Some(cu.pixels.clone())
    } else {
        None
    };

    let cua_frame_size = cu
        .window_preview(&cache_key)
        .and_then(|wp| wp.last_frame_size)
        .or_else(|| {
            (cua_window_count == 1 && cu.has_rendered_thread(&pip.thread_id))
                .then_some(cu.last_frame_size)
                .flatten()
        });

    let badge = if tripped {
        Some((t.danger, "已紧急停止".to_owned()))
    } else if browser_awaiting {
        Some((t.warning, "等待接管".to_owned()))
    } else if completed {
        Some((t.success, "✓ 已完成".to_owned()))
    } else if active {
        Some((rgb(17, 24, 39).alpha(0.78), "● 实时".to_owned()))
    } else {
        None
    };

    let tid_stage_click = pip.thread_id.clone();
    let wid_stage_click = pip.id.clone();
    let tid_stage_dbl = pip.thread_id.clone();
    let wid_stage_dbl = pip.id.clone();

    let mut stage = el()
        .key(floating_preview_key(&pip.id, "stage"))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .fill(t.field_bg)
        .cursor(cursor)
        .on_press(move |s: &mut DesktopState| {
            s.handle_cua_pip_action(
                &tid_stage_click,
                &wid_stage_click,
                CuaPipAction::BringToFront,
            );
        })
        .on_double_press(move |s: &mut DesktopState| {
            s.handle_cua_pip_action(&tid_stage_dbl, &wid_stage_dbl, CuaPipAction::FocusTargetApp);
        });

    if let Some(ref px_handle) = frame_pixels {
        stage = stage.child(
            el().key(floating_preview_key(&pip.id, "pixels"))
                .w_full()
                .h_full()
                .pixels_fit(px_handle, SurfaceFit::Fit),
        );
    } else {
        let empty_icon = if is_browser {
            &icons::GLOBE
        } else {
            &icons::LAPTOP
        };
        stage = stage.center().child(
            col()
                .center()
                .gap(5.0)
                .px(14.0)
                .child(icon(empty_icon, 18.0).color(t.text_muted))
                .child(
                    text(if is_browser {
                        "正在连接内置浏览器实时画面…".to_owned()
                    } else {
                        format!("正在同步「{target_title}」画面…")
                    })
                    .font(t.ty_small)
                    .color(t.text_muted),
                ),
        );
    }

    if let Some((bg, label)) = badge {
        stage = stage.child(
            el().key(floating_preview_key(&pip.id, "status-badge"))
                .pin(None, None, Some(8.0), Some(8.0))
                .h(20.0)
                .px(8.0)
                .radius(10.0)
                .center()
                .fill(bg)
                .child(
                    text(label)
                        .font(t.ty_small)
                        .color(Color::WHITE)
                        .single_line(),
                ),
        );
    }

    let footer_text = if is_browser {
        let url_str = pip
            .browser_url
            .as_deref()
            .filter(|u| !u.trim().is_empty() && *u != "about:blank")
            .or_else(|| {
                tab_entry
                    .map(|e| e.url.trim())
                    .filter(|u| !u.is_empty() && *u != "about:blank")
            })
            .or_else(|| {
                (pip.browser_tab_id.as_deref() == Some(bp.tab_id.as_str()))
                    .then(|| bp.url.trim())
                    .filter(|u| !u.is_empty() && *u != "about:blank")
            });
        if let Some(u) = url_str {
            format!("{u} · 双击在工作台交互")
        } else {
            format!("{} × {} · 双击在工作台交互", bp.viewport_w, bp.viewport_h)
        }
    } else if let Some((fw, fh)) = cua_frame_size {
        format!("{fw} × {fh} · 双击聚焦目标窗口")
    } else {
        "双击聚焦目标窗口 · 拖动顶栏移动".to_owned()
    };

    let tid_footer = pip.thread_id.clone();
    let wid_footer = pip.id.clone();
    let footer = row()
        .key(floating_preview_key(&pip.id, "footer"))
        .w_full()
        .h(22.0)
        .px(10.0)
        .center_y()
        .cursor(cursor)
        .on_press(move |s: &mut DesktopState| {
            s.handle_cua_pip_action(&tid_footer, &wid_footer, CuaPipAction::BringToFront);
        })
        .child(
            text(footer_text)
                .font(t.ty_small)
                .color(t.text_muted)
                .truncate(),
        );

    card.child(hairline(t.hairline).w_full())
        .child(stage)
        .child(hairline(t.hairline).w_full())
        .child(footer)
}

pub fn view_cua_indicator(
    state: &CuaIndicatorOverlayState,
    _cx: &mut Cx<CuaIndicatorOverlayState>,
) -> El {
    let bg = if state.dark {
        rgb(24, 27, 34).alpha(0.92)
    } else {
        rgb(20, 23, 28).alpha(0.88)
    };
    let border = Color::WHITE.alpha(0.14);
    let ty_caption = TextStyle::new(12.0, 500.0).lh(16.0);
    let ty_small = TextStyle::new(10.5, 500.0).lh(14.0);
    let shadow = Shadow::core_animation(0.0, 4.0, 14.0, Color::BLACK.alpha(0.28));

    let app = if state.target_app.trim().is_empty() {
        "桌面".to_owned()
    } else {
        state.target_app.clone()
    };
    let label = if state.action_label.trim().is_empty() {
        format!("Pigcode 正在操作「{app}」")
    } else {
        format!("Pigcode 正在操作「{app}」· {}", state.action_label)
    };

    let capsule = row()
        .key("cua-indicator-capsule")
        .h(32.0)
        .px(14.0)
        .gap(8.0)
        .center_y()
        .radius(16.0)
        .fill(bg)
        .border(0.5, border)
        .box_shadow(shadow)
        .child(
            el().size(7.0, 7.0)
                .radius(3.5)
                .fill(rgb(59, 130, 246))
                .a11y_hidden(),
        )
        .child(
            text(label)
                .font(ty_caption)
                .color(Color::WHITE)
                .truncate()
                .shrink()
                .min_w(0.0),
        )
        .child(
            el().h(18.0)
                .px(6.0)
                .radius(9.0)
                .center()
                .fill(Color::WHITE.alpha(0.12))
                .child(
                    text("Ctrl+Shift+Esc 急停")
                        .font(ty_small)
                        .color(Color::WHITE.alpha(0.85))
                        .single_line(),
                ),
        );

    row()
        .key("cua-indicator-overlay-root")
        .w_full()
        .h_full()
        .center()
        .child(capsule)
}
