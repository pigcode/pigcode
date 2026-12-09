//! Standalone OS-level floating Picture-in-Picture (PiP) preview windows for Computer Use.
//!
//! Architecture (aligned with ZCode `cuaPipFocusRouter` + `PipSessionCoordinator v2`):
//! - Computer Use previews render in dedicated, frameless, non-activating OS overlay windows
//!   (`OverlayLevel::Status`, `OverlayInput::Regions`, `KeyPolicy::None`) so users can drag them
//!   anywhere on the desktop outside Pigcode's main window without stealing keyboard focus, while
//!   keeping transparent shadow padding click-through.
//! - Visibility is strictly bound to Pigcode's **focused active chat session**:
//!   `effective_focus_session = (window_focused && nav == PrimaryNav::Home) ? active_thread : None`.
//!   - Switching threads (`A -> B`) immediately snapshots A's user-dragged desktop coordinates,
//!     hides A's standalone OS preview windows, and reveals B's (if any).
//!   - Navigating away (`NewThread`, `Settings`, `Schedules`, `Usage`) or blurring Pigcode's main
//!     window (`window_focused == false`, e.g. switching to another app or double-clicking the PiP
//!     to focus the target app) immediately hides all standalone preview windows; refocusing Pigcode
//!     restores the active session's previews in-place.
//!   - Background sessions running Computer Use mutate their session state silently without ever
//!     popping up OS preview windows over the currently active session.
//! - Every created native window number (`CGWindowID` on macOS) is registered into the shared
//!   [`ExcludedWindowRegistry`] so CUA screenshots and SCStream live captures never capture Pigcode's
//!   own preview windows.

use std::sync::Arc;

use pigcode_computer_use_native::ExcludedWindowRegistry;
use rune::{
    Align, Anim, App, Color, Cursor, Cx, DisplayTarget, El, KeyPolicy, OverlayHandle, OverlayInput,
    OverlayLevel, OverlayOptions, OverlayPlacement, OverlaySpec, Pixels, ScreenEdge, Shadow,
    SurfaceFit, TextStyle, Transition, col, el, hairline, icon, row, text,
};

use crate::computer_use_pane::ComputerUsePaneState;
use crate::state::{AutomationPreviewKind, DesktopState, FloatingPreviewWindow};
use crate::ui::cua_pip_overlay::CuaPipAction;
use crate::ui::icons;
use crate::ui::theme::{AccentPreset, AppearanceConfig, PigcodeTheme, hex_rgba};

/// Maximum simultaneous standalone OS Computer Use preview windows shown for the focused session.
pub const MAX_CUA_PIP_SLOTS: usize = 4;

/// Transparent outer margin inside each OS overlay surface so rounded card shadows never clip.
pub const CUA_PIP_SHADOW_PAD: f32 = 14.0;

/// Visible card width/height in logical points (expanded state).
pub const CUA_PIP_CARD_W: f32 = 340.0;
pub const CUA_PIP_CARD_H: f32 = 248.0;

/// Visible card width/height in logical points (collapsed pill state).
pub const CUA_PIP_MIN_CARD_W: f32 = 240.0;
pub const CUA_PIP_MIN_CARD_H: f32 = 34.0;

/// Default bottom-right margin & diagonal cascade step (points).
const CUA_PIP_EDGE_MARGIN: f32 = 28.0;
const CUA_PIP_CASCADE_STEP_X: f32 = 28.0;
const CUA_PIP_CASCADE_STEP_Y: f32 = 34.0;
const CUA_PIP_CASCADE_COL_STEP_X: f32 = 96.0;
const CUA_PIP_CASCADE_SLOTS_PER_COL: usize = 4;

/// Minimum delta (points) between the slot's baseline origin and live OS origin to recognize a
/// user-initiated native `.window_drag()` move.
const USER_DRAG_DETECT_THRESHOLD_PT: f32 = 2.5;

const CUA_PIP_OVERLAY_NAMES: [&str; MAX_CUA_PIP_SLOTS] = [
    "Pigcode Computer Use Preview 1",
    "Pigcode Computer Use Preview 2",
    "Pigcode Computer Use Preview 3",
    "Pigcode Computer Use Preview 4",
];

fn rgb(r: u8, g: u8, b: u8) -> Color {
    hex_rgba(r, g, b, 1.0)
}

/// Interactive command forwarded from a standalone OS Computer Use preview overlay back to
/// [`DesktopState`].
#[derive(Debug, Clone, PartialEq)]
pub enum CuaPipOverlayCommand {
    Action {
        thread_id: String,
        window_id: String,
        action: CuaPipAction,
    },
    ResetPosition {
        thread_id: String,
        window_id: String,
    },
    /// Emitted once after an Edge-placed standalone overlay presents its first frame so the
    /// manager knows its exact un-dragged desktop origin before any subsequent user drag.
    PresentedOrigin {
        thread_id: String,
        window_id: String,
        placement_epoch: u64,
        origin: [f32; 2],
    },
}

pub type CuaPipCommandSink = Arc<dyn Fn(CuaPipOverlayCommand) + Send + Sync>;

/// Pure UI state rendered inside one standalone OS Computer Use preview overlay window.
#[derive(Default)]
pub struct CuaPipWindowOverlayState {
    pub dark: bool,
    pub accent: AccentPreset,
    pub thread_id: String,
    pub window_id: String,
    pub target_app: String,
    pub action_label: String,
    pub active: bool,
    pub completed: bool,
    pub minimized: bool,
    pub tripped: bool,
    pub is_topmost: bool,
    pub frame_pixels: Option<Pixels>,
    pub frame_size: Option<(u32, u32)>,
    pub frame_count: u64,
    pub action_sink: Option<CuaPipCommandSink>,
}

impl CuaPipWindowOverlayState {
    fn emit_action(&self, action: CuaPipAction) {
        if let Some(sink) = &self.action_sink {
            sink(CuaPipOverlayCommand::Action {
                thread_id: self.thread_id.clone(),
                window_id: self.window_id.clone(),
                action,
            });
        }
    }

    fn emit_reset_position(&self) {
        if let Some(sink) = &self.action_sink {
            sink(CuaPipOverlayCommand::ResetPosition {
                thread_id: self.thread_id.clone(),
                window_id: self.window_id.clone(),
            });
        }
    }
}

/// Surface dimensions `(width, height)` in logical points including transparent shadow padding.
#[must_use]
pub fn cua_pip_surface_size(minimized: bool) -> (f32, f32) {
    if minimized {
        (
            CUA_PIP_MIN_CARD_W + CUA_PIP_SHADOW_PAD * 2.0,
            CUA_PIP_MIN_CARD_H + CUA_PIP_SHADOW_PAD * 2.0,
        )
    } else {
        (
            CUA_PIP_CARD_W + CUA_PIP_SHADOW_PAD * 2.0,
            CUA_PIP_CARD_H + CUA_PIP_SHADOW_PAD * 2.0,
        )
    }
}

/// Computes the OS overlay placement for a standalone Computer Use preview window.
#[must_use]
pub fn resolve_cua_pip_overlay_placement(
    screen_pos: Option<[f32; 2]>,
    cascade_slot: usize,
    minimized: bool,
) -> OverlayPlacement {
    let (w, h) = cua_pip_surface_size(minimized);
    if let Some([x, y]) = screen_pos
        && x.is_finite()
        && y.is_finite()
    {
        return OverlayPlacement::Rect {
            x: x.round(),
            y: y.round(),
            width: w,
            height: h,
        };
    }
    let row = (cascade_slot % CUA_PIP_CASCADE_SLOTS_PER_COL) as f32;
    let col = (cascade_slot / CUA_PIP_CASCADE_SLOTS_PER_COL) as f32;
    let margin = (CUA_PIP_EDGE_MARGIN + row * CUA_PIP_CASCADE_STEP_Y - CUA_PIP_SHADOW_PAD).max(8.0);
    let inset =
        (CUA_PIP_EDGE_MARGIN + row * CUA_PIP_CASCADE_STEP_X + col * CUA_PIP_CASCADE_COL_STEP_X
            - CUA_PIP_SHADOW_PAD)
            .max(8.0);
    OverlayPlacement::Edge {
        edge: ScreenEdge::Bottom,
        margin,
        align: Align::End,
        inset,
    }
}

/// Pre-registers [`MAX_CUA_PIP_SLOTS`] standalone interactive non-activating OS overlay windows on
/// `app` before `App::run()`, registering each created native window number into `excluded_windows`.
pub fn register_cua_pip_window_overlays(
    app: &mut App<DesktopState>,
    excluded_windows: ExcludedWindowRegistry,
) -> Vec<OverlayHandle<CuaPipWindowOverlayState>> {
    let app_handle = app.handle();
    let sink: CuaPipCommandSink = Arc::new(move |cmd| {
        app_handle.update(move |s, _tx| {
            s.handle_cua_pip_overlay_command(cmd);
        });
    });

    let mut handles = Vec::with_capacity(MAX_CUA_PIP_SLOTS);
    let initial_size = cua_pip_surface_size(false);
    for (idx, name) in CUA_PIP_OVERLAY_NAMES.into_iter().enumerate() {
        let excluded = excluded_windows.clone();
        let initial_placement = resolve_cua_pip_overlay_placement(None, idx, false);
        let spec = OverlaySpec::new(name, initial_size, view_cua_pip_window)
            .options(OverlayOptions {
                placement: Some(initial_placement),
                display: DisplayTarget::Primary,
                level: OverlayLevel::Status,
                exclude_from_capture: cfg!(not(target_os = "macos")),
                keys: KeyPolicy::None,
                input: OverlayInput::Regions,
                prewarm: false,
                ..Default::default()
            })
            .on_created(move |created| {
                if let Some(wn) = created.window_number {
                    excluded.add_overlay(u64::from(wn));
                }
            });
        let init_state = CuaPipWindowOverlayState {
            action_sink: Some(Arc::clone(&sink)),
            ..Default::default()
        };
        handles.push(app.overlay(spec, init_state));
    }
    handles
}

/// Deterministic element key for a standalone Computer Use OS preview overlay part.
#[must_use]
pub fn standalone_cua_pip_key(part: &str) -> String {
    format!("cua-pip-os-{part}")
}

/// Renders one standalone OS Computer Use floating preview window.
pub fn view_cua_pip_window(
    state: &CuaPipWindowOverlayState,
    _cx: &mut Cx<CuaPipWindowOverlayState>,
) -> El {
    let t =
        PigcodeTheme::build_with_appearance(state.dark, state.accent, &AppearanceConfig::default());
    let cursor = Cursor::Pointer;

    let base_border = if state.tripped {
        t.danger.alpha(0.80)
    } else if state.completed {
        t.success.alpha(0.72)
    } else if state.dark {
        Color::WHITE.alpha(0.14)
    } else {
        t.control_border
    };
    let border_col = if state.is_topmost {
        base_border
    } else {
        base_border.alpha(0.74)
    };
    let status_dot_col = if state.tripped {
        t.danger
    } else if state.completed {
        t.success
    } else if state.active {
        t.primary_bg
    } else {
        t.text_muted
    };

    let target_title = if state.target_app.trim().is_empty() {
        "桌面控制".to_owned()
    } else {
        state.target_app.clone()
    };
    let action_label = if state.action_label.trim().is_empty() {
        if state.completed {
            "桌面操控已完成".to_owned()
        } else {
            "实时观察中".to_owned()
        }
    } else {
        state.action_label.clone()
    };

    // Keep the drag handle a 100% bare `.hit().window_drag()` region (no press/double-press/help
    // handlers) so Rune's `bare_drag_region()` initiates native OS window drag on macOS, Windows,
    // and X11 without interference.
    let drag_handle = row()
        .key(standalone_cua_pip_key("header"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .pl(10.0)
        .pr(4.0)
        .gap(6.0)
        .center_y()
        .cursor(Cursor::Grab)
        .hit()
        .window_drag()
        .child(
            el().size(7.0, 7.0)
                .radius(3.5)
                .fill(status_dot_col)
                .a11y_hidden(),
        )
        .child(
            text(target_title.clone())
                .font(t.ty_caption)
                .color(if state.is_topmost {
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

    let icon_btn =
        |key: String, label: &'static str, glyph: &'static rune::Icon, action: CuaPipAction| {
            el().key(key)
                .role("button")
                .label(label)
                .help(label)
                .size(22.0, 22.0)
                .radius(6.0)
                .center()
                .cursor(cursor)
                .hit()
                .no_window_drag()
                .hover(t.hover)
                .press(t.selected)
                .transition(Transition::none())
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .press_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(move |s: &mut CuaPipWindowOverlayState| {
                    s.emit_action(action);
                })
                .child(icon(glyph, 11.5).color(t.text_secondary))
        };

    let kill_pill = ((state.active && !state.minimized) || state.tripped).then(|| {
        el().key(standalone_cua_pip_key("kill-btn"))
            .role("button")
            .label(if state.tripped {
                "恢复操控"
            } else {
                "急停"
            })
            .help(if state.tripped {
                "恢复桌面操控"
            } else {
                "紧急停止桌面操控"
            })
            .h(20.0)
            .px(7.0)
            .radius(10.0)
            .center()
            .cursor(cursor)
            .hit()
            .no_window_drag()
            .fill(if state.tripped {
                t.primary_bg.alpha(0.16)
            } else {
                t.danger.alpha(0.14)
            })
            .hover(if state.tripped {
                t.primary_bg.alpha(0.24)
            } else {
                t.danger.alpha(0.22)
            })
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(|s: &mut CuaPipWindowOverlayState| {
                s.emit_action(CuaPipAction::ToggleKillSwitch);
            })
            .child(
                text(if state.tripped { "恢复" } else { "急停" })
                    .font(t.ty_small)
                    .color(if state.tripped {
                        t.primary_bg
                    } else {
                        t.danger
                    })
                    .single_line(),
            )
    });

    let min_btn = icon_btn(
        standalone_cua_pip_key("minimize-btn"),
        if state.minimized {
            "展开预览窗"
        } else {
            "折叠预览窗"
        },
        if state.minimized {
            &icons::MAXIMIZE_2
        } else {
            &icons::MINUS
        },
        CuaPipAction::ToggleMinimized,
    );

    let close_btn = icon_btn(
        standalone_cua_pip_key("close-btn"),
        "关闭该预览窗",
        &icons::CLOSE,
        CuaPipAction::Dismiss,
    );

    let header_alpha = if state.dark {
        if state.is_topmost { 0.86 } else { 0.72 }
    } else if state.is_topmost {
        0.92
    } else {
        0.82
    };
    let header = row()
        .key(standalone_cua_pip_key("header-bar"))
        .w_full()
        .h(32.0)
        .pr(6.0)
        .gap(2.0)
        .center_y()
        .fill(t.field_bg.alpha(header_alpha))
        .child(drag_handle)
        .children(kill_pill)
        .child(min_btn)
        .child(close_btn);

    let card_w = if state.minimized {
        CUA_PIP_MIN_CARD_W
    } else {
        CUA_PIP_CARD_W
    };
    let card_h = if state.minimized {
        CUA_PIP_MIN_CARD_H
    } else {
        CUA_PIP_CARD_H
    };
    let shadow = Shadow::core_animation(
        0.0,
        6.0,
        16.0,
        if state.dark {
            Color::BLACK.alpha(0.45)
        } else {
            Color::BLACK.alpha(0.22)
        },
    );

    let mut card_inner = col()
        .key(standalone_cua_pip_key("card-inner"))
        .w_full()
        .h_full()
        .radius(11.0)
        .fill(t.elevated_bg)
        .clip_rounded(11.0)
        .transition(Transition::none())
        .child(header);

    if !state.minimized {
        let badge = if state.tripped {
            Some((t.danger, "已紧急停止".to_owned()))
        } else if state.completed {
            Some((t.success, "✓ 已完成".to_owned()))
        } else if state.active {
            Some((rgb(17, 24, 39).alpha(0.80), "● 实时".to_owned()))
        } else {
            None
        };

        let mut stage = el()
            .key(standalone_cua_pip_key("stage"))
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .fill(t.field_bg)
            .cursor(cursor)
            .hit()
            .no_window_drag()
            .on_press(|s: &mut CuaPipWindowOverlayState| {
                s.emit_action(CuaPipAction::BringToFront);
            })
            .on_double_press(|s: &mut CuaPipWindowOverlayState| {
                s.emit_action(CuaPipAction::FocusTargetApp);
            });

        if let Some(ref px_handle) = state.frame_pixels {
            stage = stage.child(
                el().key(standalone_cua_pip_key("pixels"))
                    .w_full()
                    .h_full()
                    .pixels_fit(px_handle, SurfaceFit::Fit),
            );
        } else {
            stage = stage.center().child(
                col()
                    .center()
                    .gap(5.0)
                    .px(14.0)
                    .child(icon(&icons::LAPTOP, 18.0).color(t.text_muted))
                    .child(
                        text(format!("正在同步「{target_title}」画面…"))
                            .font(t.ty_small)
                            .color(t.text_muted),
                    ),
            );
        }

        if let Some((bg, label)) = badge {
            let badge_font = TextStyle::new(10.5, 600.0).lh(14.0);
            stage = stage.child(
                el().key(standalone_cua_pip_key("status-badge"))
                    .pin(None, None, Some(8.0), Some(8.0))
                    .h(20.0)
                    .px(8.0)
                    .radius(10.0)
                    .center()
                    .fill(bg)
                    .child(
                        text(label)
                            .font(badge_font)
                            .color(Color::WHITE)
                            .single_line(),
                    ),
            );
        }

        let footer_text = if let Some((fw, fh)) = state.frame_size {
            format!("{fw} × {fh} · 双击聚焦目标窗口")
        } else {
            "双击聚焦目标窗口 · 拖动顶栏移至桌面任意位置".to_owned()
        };

        let footer = row()
            .key(standalone_cua_pip_key("footer"))
            .w_full()
            .h(22.0)
            .px(10.0)
            .center_y()
            .cursor(cursor)
            .hit()
            .no_window_drag()
            .on_press(|s: &mut CuaPipWindowOverlayState| {
                s.emit_action(CuaPipAction::BringToFront);
            })
            .on_double_press(|s: &mut CuaPipWindowOverlayState| {
                s.emit_reset_position();
            })
            .child(
                text(footer_text)
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .truncate(),
            );

        card_inner = card_inner
            .child(
                hairline(t.hairline)
                    .key(standalone_cua_pip_key("sep-top"))
                    .w_full(),
            )
            .child(stage)
            .child(
                hairline(t.hairline)
                    .key(standalone_cua_pip_key("sep-bottom"))
                    .w_full(),
            )
            .child(footer);
    }

    // Wrap the rounded content in a dedicated 1pt border frame so opaque inner fills (`header`,
    // `stage`) never paint over the left/right edges of the outer border.
    let card = el()
        .key(standalone_cua_pip_key("card"))
        .size(card_w, card_h)
        .px(1.0)
        .py(1.0)
        .radius(12.0)
        .fill(border_col)
        .box_shadow(shadow)
        .hit()
        .transition(Transition::none())
        .child(card_inner);

    el().key(standalone_cua_pip_key("root"))
        .w_full()
        .h_full()
        .center()
        .child(card)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SlotRenderSig {
    dark: bool,
    accent: AccentPreset,
    thread_id: String,
    window_id: String,
    target_app: String,
    action_label: String,
    active: bool,
    completed: bool,
    minimized: bool,
    tripped: bool,
    is_topmost: bool,
    has_pixels: bool,
    frame_size: Option<(u32, u32)>,
    frame_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CuaPipSlotBinding {
    pub thread_id: String,
    pub window_id: String,
}

/// Snapshot of one managed standalone OS preview slot (used for deterministic assertions in tests).
#[cfg(test)]
#[derive(Debug, Clone, PartialEq)]
pub struct CuaPipSlotSnapshot {
    pub slot: usize,
    pub shown: bool,
    pub binding: Option<CuaPipSlotBinding>,
    pub minimized: bool,
    pub placement: Option<OverlayPlacement>,
    pub frame_count: u64,
    pub completed: bool,
}

#[derive(Default)]
struct CuaPipOverlaySlot {
    handle: Option<OverlayHandle<CuaPipWindowOverlayState>>,
    shown: bool,
    binding: Option<CuaPipSlotBinding>,
    excluded_window_number: Option<u32>,
    last_render_sig: Option<SlotRenderSig>,
    last_placement: Option<OverlayPlacement>,
    last_size: Option<(f32, f32)>,
    /// Baseline logical top-left origin observed when first placed/revealed; deviations exceeding
    /// [`USER_DRAG_DETECT_THRESHOLD_PT`] indicate native `.window_drag()` user movement.
    baseline_origin: Option<[f32; 2]>,
    /// Monotonic epoch incremented on each placement change or unbind to ignore stale
    /// `after_presented` origin callbacks.
    placement_epoch: u64,
    /// Whether an `after_presented` origin probe is already queued for `placement_epoch`.
    baseline_probe_pending: bool,
    /// Last `position_reset_epoch` applied for the bound window.
    applied_reset_epoch: u64,
    /// Last `z_order_epoch` applied for the bound window so explicit click-to-front promotes it.
    applied_promote_epoch: u64,
}

impl CuaPipOverlaySlot {
    fn live_origin(&self) -> Option<[f32; 2]> {
        let handle = self.handle.as_ref()?;
        // Gate on `screen_to_local((0, 0))` first: Rune publishes `screen_transform` only while
        // the overlay is placed and live on screen (`None` while hidden/fading/uncreated).
        let (lx, ly) = handle.screen_to_local((0, 0))?;
        // On macOS, query WindowServer's live `kCGWindowBounds` directly by `CGWindowID` so
        // AppKit's asynchronous `performWindowDragWithEvent:` moves are always observed even if
        // Rune's cached `screen_transform` has not been refreshed yet.
        if let Some(wn) = handle.window_number()
            && let Some(origin) = pigcode_computer_use_native::native_window_origin(wn)
        {
            return Some(origin);
        }
        let origin = [-lx, -ly];
        (origin[0].is_finite() && origin[1].is_finite()).then_some(origin)
    }

    fn hide_and_unbind(&mut self) {
        if self.shown {
            if let Some(handle) = &self.handle {
                handle.hide();
            }
            self.shown = false;
        }
        self.binding = None;
        self.last_render_sig = None;
        self.baseline_origin = None;
        self.baseline_probe_pending = false;
        self.placement_epoch = self.placement_epoch.wrapping_add(1);
    }
}

/// Inputs required to reconcile the standalone OS Computer Use preview overlay pool on each sync.
pub struct CuaPipSyncContext<'a> {
    /// Focused active thread ID (`None` when Pigcode main window is blurred, on Settings/Usage/
    /// NewThread/Schedules, or no thread is selected).
    pub focused_thread_id: Option<&'a str>,
    pub dark: bool,
    pub accent: AccentPreset,
    pub tripped: bool,
    pub cu_pane: &'a ComputerUsePaneState,
}

/// Coordinator owning the bounded pool of standalone OS Computer Use preview overlay windows.
pub struct CuaPipWindowOverlayManager {
    slots: Vec<CuaPipOverlaySlot>,
    /// Monotonic counter incremented on explicit `BringToFront` for a CUA window.
    promote_epoch: u64,
    promoted_target: Option<CuaPipSlotBinding>,
}

impl Default for CuaPipWindowOverlayManager {
    fn default() -> Self {
        Self::new()
    }
}

impl CuaPipWindowOverlayManager {
    #[must_use]
    pub fn new() -> Self {
        Self {
            slots: (0..MAX_CUA_PIP_SLOTS)
                .map(|_| CuaPipOverlaySlot::default())
                .collect(),
            promote_epoch: 0,
            promoted_target: None,
        }
    }

    /// Attaches the pre-registered OS overlay handles created before `App::run()`.
    pub fn set_overlays(&mut self, handles: Vec<OverlayHandle<CuaPipWindowOverlayState>>) {
        self.hide_all();
        self.slots.clear();
        for handle in handles.into_iter().take(MAX_CUA_PIP_SLOTS) {
            self.slots.push(CuaPipOverlaySlot {
                handle: Some(handle),
                ..Default::default()
            });
        }
        while self.slots.len() < MAX_CUA_PIP_SLOTS {
            self.slots.push(CuaPipOverlaySlot::default());
        }
    }

    /// Registers every already-created overlay's native window number into `excluded_windows`.
    pub fn register_created_window_numbers(&mut self, excluded_windows: &ExcludedWindowRegistry) {
        for slot in &mut self.slots {
            if let Some(handle) = &slot.handle
                && let Some(wn) = handle.window_number()
                && slot.excluded_window_number != Some(wn)
            {
                let id = u64::from(wn);
                if !excluded_windows.contains_overlay(id) {
                    excluded_windows.add_overlay(id);
                }
                slot.excluded_window_number = Some(wn);
            }
        }
    }

    /// Requests OS-level front promotion for `(thread_id, window_id)` on the next sync.
    pub fn request_promote(&mut self, thread_id: &str, window_id: &str) {
        self.promote_epoch = self.promote_epoch.saturating_add(1);
        self.promoted_target = Some(CuaPipSlotBinding {
            thread_id: thread_id.to_owned(),
            window_id: window_id.to_owned(),
        });
    }

    /// Immediately hides every standalone OS preview overlay (e.g. on shutdown or reset).
    pub fn hide_all(&mut self) {
        for slot in &mut self.slots {
            slot.hide_and_unbind();
        }
    }

    /// Records the exact un-dragged logical top-left origin reported by `after_presented` right
    /// after an Edge-placed standalone overlay renders on screen.
    pub fn record_presented_origin(
        &mut self,
        thread_id: &str,
        window_id: &str,
        placement_epoch: u64,
        origin: [f32; 2],
    ) {
        if !origin[0].is_finite() || !origin[1].is_finite() {
            return;
        }
        for slot in &mut self.slots {
            let matches_binding = slot
                .binding
                .as_ref()
                .is_some_and(|b| b.thread_id == thread_id && b.window_id == window_id);
            if matches_binding && slot.shown && slot.placement_epoch == placement_epoch {
                slot.baseline_probe_pending = false;
                if slot.baseline_origin.is_none() {
                    slot.baseline_origin = Some(origin);
                }
            }
        }
    }

    /// Captures live user-dragged desktop coordinates from currently shown OS overlays into the
    /// matching [`FloatingPreviewWindow::screen_pos`] entries before hiding or re-binding.
    pub fn capture_dragged_positions(&mut self, windows: &mut [FloatingPreviewWindow]) {
        for slot in &mut self.slots {
            if !slot.shown || slot.baseline_probe_pending {
                continue;
            }
            let Some(ref binding) = slot.binding else {
                continue;
            };
            let Some(live_origin) = slot.live_origin() else {
                continue;
            };
            let Some(win) = windows.iter_mut().find(|w| {
                w.kind == AutomationPreviewKind::ComputerUse
                    && w.thread_id == binding.thread_id
                    && w.id == binding.window_id
            }) else {
                continue;
            };
            if win.position_reset_epoch != slot.applied_reset_epoch {
                // Pending explicit ResetPosition — never re-capture the pre-reset dragged coordinate.
                continue;
            }
            match slot.baseline_origin {
                None => {
                    slot.baseline_origin = Some(win.screen_pos.unwrap_or(live_origin));
                }
                Some(base) => {
                    let dx = (live_origin[0] - base[0]).abs();
                    let dy = (live_origin[1] - base[1]).abs();
                    if dx > USER_DRAG_DETECT_THRESHOLD_PT || dy > USER_DRAG_DETECT_THRESHOLD_PT {
                        win.screen_pos = Some(live_origin);
                        slot.baseline_origin = Some(live_origin);
                    }
                }
            }
        }
    }

    /// Reconciles the standalone OS overlay pool with the focused active session's visible
    /// Computer Use preview windows.
    pub fn sync(&mut self, ctx: &CuaPipSyncContext<'_>, windows: &mut [FloatingPreviewWindow]) {
        self.register_created_window_numbers(&ctx.cu_pane.excluded_windows);
        self.capture_dragged_positions(windows);

        let focused_tid = ctx.focused_thread_id;

        let Some(active_tid) = focused_tid else {
            for slot in &mut self.slots {
                slot.hide_and_unbind();
            }
            return;
        };

        // Gather visible non-dismissed Computer Use windows for the focused active session only,
        // ordered back-to-front by z-order (keeping up to MAX_CUA_PIP_SLOTS topmost windows).
        let mut target_indices: Vec<usize> = windows
            .iter()
            .enumerate()
            .filter(|(_, w)| {
                w.kind == AutomationPreviewKind::ComputerUse
                    && w.thread_id == active_tid
                    && w.should_show()
            })
            .map(|(idx, _)| idx)
            .collect();
        if target_indices.len() > MAX_CUA_PIP_SLOTS {
            let skip = target_indices.len() - MAX_CUA_PIP_SLOTS;
            target_indices.drain(0..skip);
        }

        let target_bindings: Vec<CuaPipSlotBinding> = target_indices
            .iter()
            .map(|&idx| CuaPipSlotBinding {
                thread_id: windows[idx].thread_id.clone(),
                window_id: windows[idx].id.clone(),
            })
            .collect();

        // 1. Hide and free any slot no longer in the focused session's visible target set.
        for slot in &mut self.slots {
            let keep = slot
                .binding
                .as_ref()
                .is_some_and(|b| target_bindings.contains(b));
            if !keep {
                slot.hide_and_unbind();
            }
        }

        let total_cua_in_thread = windows
            .iter()
            .filter(|w| w.kind == AutomationPreviewKind::ComputerUse && w.thread_id == active_tid)
            .count();
        let topmost_idx = target_indices.last().copied();

        // 2. Bind, update, place, and reveal each target window in z-order (back-to-front).
        for (idx, binding) in target_indices.into_iter().zip(target_bindings) {
            let slot_idx = self
                .slots
                .iter()
                .position(|s| s.binding.as_ref() == Some(&binding))
                .or_else(|| self.slots.iter().position(|s| s.binding.is_none()));
            let Some(slot_idx) = slot_idx else {
                continue;
            };

            let win = &windows[idx];
            let cache_key = win.preview_cache_key();
            let wp = ctx.cu_pane.window_preview(&cache_key);
            let target_app = if !win.target_app.trim().is_empty() {
                win.target_app.clone()
            } else {
                wp.map(|p| p.label.trim())
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| ctx.cu_pane.display_capture_label())
            };

            let (frame_pixels, frame_size, frame_count) = if let Some(wp) = wp
                && wp.frame_count > 0
            {
                (Some(wp.pixels.clone()), wp.last_frame_size, wp.frame_count)
            } else if total_cua_in_thread == 1 && ctx.cu_pane.has_rendered_thread(&win.thread_id) {
                (
                    Some(ctx.cu_pane.pixels.clone()),
                    ctx.cu_pane.last_frame_size,
                    ctx.cu_pane.frame_count,
                )
            } else {
                (None, None, 0)
            };

            let is_topmost = topmost_idx == Some(idx);
            let render_sig = SlotRenderSig {
                dark: ctx.dark,
                accent: ctx.accent,
                thread_id: win.thread_id.clone(),
                window_id: win.id.clone(),
                target_app: target_app.clone(),
                action_label: win.action_label.clone(),
                active: win.active,
                completed: win.completed,
                minimized: win.minimized,
                tripped: ctx.tripped,
                is_topmost,
                has_pixels: frame_pixels.is_some(),
                frame_size,
                frame_count,
            };

            let desired_size = cua_pip_surface_size(win.minimized);
            let desired_placement =
                resolve_cua_pip_overlay_placement(win.screen_pos, win.cascade_slot, win.minimized);

            let slot = &mut self.slots[slot_idx];
            let newly_bound = slot.binding.as_ref() != Some(&binding);
            let size_changed = slot.last_size != Some(desired_size);
            let reset_requested = win.position_reset_epoch != slot.applied_reset_epoch;
            let promote_requested = self.promoted_target.as_ref() == Some(&binding)
                && slot.applied_promote_epoch != self.promote_epoch;

            // Only re-apply placement when binding a fresh window, toggling minimize/expand,
            // resetting position explicitly, or when the window has NOT been manually dragged and
            // its cascade slot changed. Never overwrite an active user-dragged position on frame ticks!
            let auto_cascade_changed =
                win.screen_pos.is_none() && slot.last_placement != Some(desired_placement);
            let need_placement =
                newly_bound || size_changed || reset_requested || auto_cascade_changed;

            if newly_bound {
                slot.binding = Some(binding.clone());
                slot.baseline_origin = win.screen_pos;
                slot.applied_reset_epoch = win.position_reset_epoch;
            }
            if reset_requested {
                slot.applied_reset_epoch = win.position_reset_epoch;
                slot.baseline_origin = win.screen_pos;
            }

            if slot.last_render_sig.as_ref() != Some(&render_sig) {
                if let Some(handle) = &slot.handle {
                    let dark = ctx.dark;
                    let accent = ctx.accent;
                    let tid = win.thread_id.clone();
                    let wid = win.id.clone();
                    let app = target_app;
                    let act = win.action_label.clone();
                    let active = win.active;
                    let completed = win.completed;
                    let minimized = win.minimized;
                    let tripped = ctx.tripped;
                    handle.update(move |st, _tx| {
                        st.dark = dark;
                        st.accent = accent;
                        st.thread_id = tid;
                        st.window_id = wid;
                        st.target_app = app;
                        st.action_label = act;
                        st.active = active;
                        st.completed = completed;
                        st.minimized = minimized;
                        st.tripped = tripped;
                        st.is_topmost = is_topmost;
                        st.frame_pixels = frame_pixels;
                        st.frame_size = frame_size;
                        st.frame_count = frame_count;
                    });
                }
                slot.last_render_sig = Some(render_sig);
            }

            if size_changed {
                if let Some(handle) = &slot.handle {
                    handle.resize(desired_size);
                }
                slot.last_size = Some(desired_size);
            }

            if need_placement {
                if let Some(handle) = &slot.handle {
                    handle.set_placement(Some(desired_placement));
                }
                slot.last_placement = Some(desired_placement);
                slot.placement_epoch = slot.placement_epoch.wrapping_add(1);
                slot.baseline_probe_pending = false;
                if win.screen_pos.is_some() {
                    slot.baseline_origin = win.screen_pos;
                } else {
                    slot.baseline_origin = None;
                }
            }

            if !slot.shown || promote_requested {
                if let Some(handle) = &slot.handle {
                    handle.show();
                }
                slot.shown = true;
                if promote_requested {
                    slot.applied_promote_epoch = self.promote_epoch;
                }
            }

            // Capture the true un-dragged desktop origin right after an Edge-placed overlay
            // presents its first frame, so a drag while Pigcode is otherwise idle is always
            // detected and preserved across thread switches and window blurs.
            if slot.shown
                && slot.baseline_origin.is_none()
                && !slot.baseline_probe_pending
                && let Some(handle) = &slot.handle
            {
                let probe_handle = handle.clone();
                let probe_tid = binding.thread_id.clone();
                let probe_wid = binding.window_id.clone();
                let probe_epoch = slot.placement_epoch;
                slot.baseline_probe_pending = true;
                handle.after_presented(move |st, outcome, _tx| {
                    if !outcome.is_presented() {
                        return;
                    }
                    let origin = probe_handle
                        .window_number()
                        .and_then(pigcode_computer_use_native::native_window_origin)
                        .or_else(|| {
                            let (lx, ly) = probe_handle.screen_to_local((0, 0))?;
                            Some([-lx, -ly])
                        });
                    let Some(origin) = origin else {
                        return;
                    };
                    if !origin[0].is_finite() || !origin[1].is_finite() {
                        return;
                    }
                    if let Some(sink) = &st.action_sink {
                        sink(CuaPipOverlayCommand::PresentedOrigin {
                            thread_id: probe_tid,
                            window_id: probe_wid,
                            placement_epoch: probe_epoch,
                            origin,
                        });
                    }
                });
            }
        }
    }

    /// Number of currently visible standalone OS preview overlays.
    #[cfg(test)]
    #[must_use]
    pub fn shown_slot_count(&self) -> usize {
        self.slots.iter().filter(|s| s.shown).count()
    }

    /// Returns the snapshot for `(thread_id, window_id)` if currently bound to a slot.
    #[cfg(test)]
    #[must_use]
    pub fn slot_for(&self, thread_id: &str, window_id: &str) -> Option<CuaPipSlotSnapshot> {
        self.slots.iter().enumerate().find_map(|(idx, s)| {
            let b = s.binding.as_ref()?;
            (b.thread_id == thread_id && b.window_id == window_id).then(|| CuaPipSlotSnapshot {
                slot: idx,
                shown: s.shown,
                binding: Some(b.clone()),
                minimized: s.last_render_sig.as_ref().is_some_and(|r| r.minimized),
                placement: s.last_placement,
                frame_count: s.last_render_sig.as_ref().map_or(0, |r| r.frame_count),
                completed: s.last_render_sig.as_ref().is_some_and(|r| r.completed),
            })
        })
    }
}

impl Drop for CuaPipWindowOverlayManager {
    fn drop(&mut self) {
        self.hide_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use crate::state::CuaPipSessionState;
    use rune::{Env, Runtime};

    fn make_sync_ctx<'a>(
        focused_thread_id: Option<&'a str>,
        cu_pane: &'a ComputerUsePaneState,
    ) -> CuaPipSyncContext<'a> {
        CuaPipSyncContext {
            focused_thread_id,
            dark: false,
            accent: AccentPreset::default(),
            tripped: false,
            cu_pane,
        }
    }

    #[test]
    fn standalone_overlay_view_dispatches_all_interactive_commands() {
        let log: Arc<Mutex<Vec<CuaPipOverlayCommand>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_log = Arc::clone(&log);
        let init = CuaPipWindowOverlayState {
            dark: false,
            accent: AccentPreset::default(),
            thread_id: "th_a".into(),
            window_id: "cua:calculator".into(),
            target_app: "Calculator".into(),
            action_label: "正在操控「Calculator」".into(),
            active: true,
            completed: false,
            minimized: false,
            tripped: false,
            is_topmost: true,
            frame_pixels: None,
            frame_size: Some((400, 600)),
            frame_count: 1,
            action_sink: Some(Arc::new(move |cmd| {
                sink_log.lock().unwrap().push(cmd);
            })),
        };
        let size = cua_pip_surface_size(false);
        let mut rt = Runtime::new(init, view_cua_pip_window, size, Env::new(false, 1.0));
        rt.frame(0.0);

        assert!(rt.find(&standalone_cua_pip_key("card")).is_some());
        assert!(rt.find(&standalone_cua_pip_key("stage")).is_some());
        assert!(rt.find(&standalone_cua_pip_key("status-badge")).is_some());

        // Single-click stage -> BringToFront; double-click stage -> FocusTargetApp.
        let (sx, sy) = rt.find(&standalone_cua_pip_key("stage")).expect("stage");
        for _ in 0..2 {
            rt.pointer_move(sx, sy);
            rt.pointer_down(sx, sy);
            rt.frame(1.0 / 120.0);
            rt.pointer_up(sx, sy);
            rt.frame(1.0 / 120.0);
        }
        // Header must remain a bare `.window_drag()` region so native OS dragging starts cleanly;
        // double-clicking footer resets dragged desktop position back to bottom-right anchor.
        let (fx, fy) = rt.find(&standalone_cua_pip_key("footer")).expect("footer");
        for _ in 0..2 {
            rt.pointer_move(fx, fy);
            rt.pointer_down(fx, fy);
            rt.frame(1.0 / 120.0);
            rt.pointer_up(fx, fy);
            rt.frame(1.0 / 120.0);
        }
        rt.click(&standalone_cua_pip_key("kill-btn"));
        rt.click(&standalone_cua_pip_key("minimize-btn"));
        rt.click(&standalone_cua_pip_key("close-btn"));
        rt.frame(0.0);

        let cmds = log.lock().unwrap().clone();
        assert!(cmds.contains(&CuaPipOverlayCommand::Action {
            thread_id: "th_a".into(),
            window_id: "cua:calculator".into(),
            action: CuaPipAction::BringToFront,
        }));
        assert!(cmds.contains(&CuaPipOverlayCommand::Action {
            thread_id: "th_a".into(),
            window_id: "cua:calculator".into(),
            action: CuaPipAction::FocusTargetApp,
        }));
        assert!(cmds.contains(&CuaPipOverlayCommand::ResetPosition {
            thread_id: "th_a".into(),
            window_id: "cua:calculator".into(),
        }));
        assert!(cmds.contains(&CuaPipOverlayCommand::Action {
            thread_id: "th_a".into(),
            window_id: "cua:calculator".into(),
            action: CuaPipAction::ToggleKillSwitch,
        }));
        assert!(cmds.contains(&CuaPipOverlayCommand::Action {
            thread_id: "th_a".into(),
            window_id: "cua:calculator".into(),
            action: CuaPipAction::ToggleMinimized,
        }));
        assert!(cmds.contains(&CuaPipOverlayCommand::Action {
            thread_id: "th_a".into(),
            window_id: "cua:calculator".into(),
            action: CuaPipAction::Dismiss,
        }));
    }

    #[test]
    fn manager_strictly_binds_visibility_to_focused_session_and_hides_on_switch_or_blur() {
        let mut mgr = CuaPipWindowOverlayManager::new();
        let mut pip = CuaPipSessionState::default();
        let cu = ComputerUsePaneState::default();

        // Session A starts Calculator CUA preview while A is focused.
        let _ = pip.upsert_cua_window(
            "th_a",
            Some("run_a1".into()),
            Some("call_a1"),
            Some("Calculator"),
            Some("win-calc"),
            "桌面控制",
            "点击 7".into(),
            true,
        );
        // Browser preview in Session A must NEVER take a standalone OS CUA slot.
        let _ = pip.upsert_browser_window(
            "th_a",
            "tab-1",
            Some("run_a1".into()),
            Some("call_b1"),
            "Example".into(),
            Some("https://example.com".into()),
            "打开网页".into(),
            true,
        );
        mgr.sync(&make_sync_ctx(Some("th_a"), &cu), &mut pip.windows);
        assert_eq!(mgr.shown_slot_count(), 1);
        assert!(mgr.slot_for("th_a", "cua:calculator").unwrap().shown);

        // User drags A's preview window to custom desktop coordinate `(320, 180)`.
        pip.window_mut("th_a", "cua:calculator").unwrap().screen_pos = Some([320.0, 180.0]);
        mgr.sync(&make_sync_ctx(Some("th_a"), &cu), &mut pip.windows);

        // Switch to Session B (which has NO CUA windows) -> Session A's OS preview hides immediately!
        mgr.sync(&make_sync_ctx(Some("th_b"), &cu), &mut pip.windows);
        assert_eq!(mgr.shown_slot_count(), 0);
        assert!(mgr.slot_for("th_a", "cua:calculator").is_none());

        // Background Session A opens Notes while Session B is still focused -> MUST stay hidden!
        let _ = pip.upsert_cua_window(
            "th_a",
            Some("run_a1".into()),
            Some("call_a2"),
            Some("Notes"),
            Some("win-notes"),
            "桌面控制",
            "输入笔记".into(),
            true,
        );
        mgr.sync(&make_sync_ctx(Some("th_b"), &cu), &mut pip.windows);
        assert_eq!(
            mgr.shown_slot_count(),
            0,
            "background session CUA activity must never pop up over another selected session"
        );

        // Switch back to Session A -> BOTH Calculator (at restored custom `[320, 180]`) and Notes appear!
        mgr.sync(&make_sync_ctx(Some("th_a"), &cu), &mut pip.windows);
        assert_eq!(mgr.shown_slot_count(), 2);
        let calc_snap = mgr.slot_for("th_a", "cua:calculator").unwrap();
        assert_eq!(
            calc_snap.placement,
            Some(OverlayPlacement::Rect {
                x: 320.0,
                y: 180.0,
                width: cua_pip_surface_size(false).0,
                height: cua_pip_surface_size(false).1,
            })
        );
        assert!(mgr.slot_for("th_a", "cua:notes").unwrap().shown);

        // Main window blurs (focused_thread_id = None) -> ALL OS previews hide immediately!
        mgr.sync(&make_sync_ctx(None, &cu), &mut pip.windows);
        assert_eq!(mgr.shown_slot_count(), 0);

        // Main window regains focus on Session A -> previews immediately reappear!
        mgr.sync(&make_sync_ctx(Some("th_a"), &cu), &mut pip.windows);
        assert_eq!(mgr.shown_slot_count(), 2);

        // ResetPosition restores default bottom-right Edge placement cleanly.
        pip.reset_position("th_a", "cua:calculator");
        mgr.sync(&make_sync_ctx(Some("th_a"), &cu), &mut pip.windows);
        assert!(matches!(
            mgr.slot_for("th_a", "cua:calculator").unwrap().placement,
            Some(OverlayPlacement::Edge { .. })
        ));
    }

    #[test]
    fn completed_overlay_hides_kill_pill_while_tripped_retains_recovery() {
        let size = cua_pip_surface_size(false);

        // Completed, inactive, non-tripped window must NOT display the red emergency-stop pill.
        let completed_state = CuaPipWindowOverlayState {
            thread_id: "th_a".into(),
            window_id: "cua:calculator".into(),
            target_app: "Calculator".into(),
            active: false,
            completed: true,
            minimized: false,
            tripped: false,
            is_topmost: true,
            ..Default::default()
        };
        let mut rt = Runtime::new(
            completed_state,
            view_cua_pip_window,
            size,
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.find(&standalone_cua_pip_key("card")).is_some());
        assert!(rt.find(&standalone_cua_pip_key("card-inner")).is_some());
        assert!(rt.find(&standalone_cua_pip_key("status-badge")).is_some());
        assert!(
            rt.find(&standalone_cua_pip_key("kill-btn")).is_none(),
            "completed non-active overlay must hide emergency-stop pill"
        );

        // Tripped window keeps the recovery button even when minimized.
        let tripped_min = CuaPipWindowOverlayState {
            thread_id: "th_a".into(),
            window_id: "cua:calculator".into(),
            target_app: "Calculator".into(),
            active: false,
            completed: false,
            minimized: true,
            tripped: true,
            is_topmost: true,
            ..Default::default()
        };
        let mut rt_min = Runtime::new(
            tripped_min,
            view_cua_pip_window,
            cua_pip_surface_size(true),
            Env::new(false, 1.0),
        );
        rt_min.frame(0.0);
        assert!(
            rt_min.find(&standalone_cua_pip_key("kill-btn")).is_some(),
            "tripped overlay must still expose recovery button when minimized"
        );
    }

    #[test]
    fn presented_origin_records_baseline_for_matching_epoch_only() {
        let mut mgr = CuaPipWindowOverlayManager::new();
        let mut pip = CuaPipSessionState::default();
        let cu = ComputerUsePaneState::default();
        let _ = pip.upsert_cua_window(
            "th_a",
            Some("run_a1".into()),
            Some("call_a1"),
            Some("Calculator"),
            Some("win-calc"),
            "桌面控制",
            "完成".into(),
            true,
        );
        mgr.sync(&make_sync_ctx(Some("th_a"), &cu), &mut pip.windows);
        let epoch = mgr.slots[0].placement_epoch;
        assert!(mgr.slots[0].baseline_origin.is_none());

        // Stale epoch callback is ignored.
        mgr.record_presented_origin(
            "th_a",
            "cua:calculator",
            epoch.wrapping_sub(1),
            [100.0, 100.0],
        );
        assert!(mgr.slots[0].baseline_origin.is_none());

        // Matching epoch populates baseline_origin immediately.
        mgr.record_presented_origin("th_a", "cua:calculator", epoch, [2180.0, 1130.0]);
        assert_eq!(mgr.slots[0].baseline_origin, Some([2180.0, 1130.0]));

        // Duplicate callback does not clobber already-captured baseline.
        mgr.record_presented_origin("th_a", "cua:calculator", epoch, [1500.0, 400.0]);
        assert_eq!(mgr.slots[0].baseline_origin, Some([2180.0, 1130.0]));
    }
}
