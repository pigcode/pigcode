//! Desktop-level multi-session click-through Ghost Cursor overlay pool built on Rune
//! `OverlayPlacement::Rect` (`280×156pt`, `OverlayInput::None`, `KeyPolicy::None`).
//!
//! Architecture:
//! - Pre-registers up to [`MAX_GHOST_CURSOR_SLOTS`] compact native overlays (`prewarm: false`)
//!   whose `window_number`s are added to [`ExcludedWindowRegistry`] inside `on_created` so macOS
//!   `SCContentFilter` never self-captures ghost cursors without setting `NSWindowSharingNone`.
//! - Each slot owns a reusable `120×120` straight-RGBA8 scratch buffer and `rune::Pixels` handle
//!   updated in-place via [`rasterize_cursor_rgba_into`] + `Pixels::update_rects` (zero per-frame
//!   heap allocation).
//! - The `120×120` sprite sits at `(80.0, 0.0)` with raster tip `(60.0, 56.0)`, placing the arrow
//!   tip and click-ripple center at exact overlay local coordinates `(140.0, 56.0)` with zero
//!   negative-offset clipping and generous glow/ripple headroom on all four sides.
//! - The upright CJK action pill badge sits horizontally centered at `y = 101.0`
//!   (`GHOST_TIP_LOCAL_Y + BADGE_OFFSET_Y_PT`) and never rotates with the cursor heading.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pigcode_computer_use::{
    ACTIVITY_LEASE_SECS, BADGE_MAX_WIDTH_PT, BADGE_OFFSET_Y_PT, CuaVisualEvent, CursorColorSet,
    DEFAULT_CURSOR_FILL, GhostCursorSession, PlatformBackend, derive_session_colors,
    normalize_visual_thread_id, rasterize_cursor_rgba_into, sanitize_badge_title,
};
use pigcode_computer_use_native::ExcludedWindowRegistry;
use rune::{
    App, Color, Cx, DisplayTarget, El, KeyPolicy, OverlayHandle, OverlayInput, OverlayLevel,
    OverlayOptions, OverlayPlacement, OverlaySpec, Pixels, Shadow, SurfaceFit, TextStyle,
    Transition, el, row, text,
};

use crate::state::DesktopState;
use crate::ui::theme::hex_rgba;

/// Maximum concurrent OS-level ghost cursor overlay windows.
pub const MAX_GHOST_CURSOR_SLOTS: usize = 4;

/// Compact click-through overlay width in logical points.
pub const GHOST_OVERLAY_W: f32 = 280.0;

/// Compact click-through overlay height in logical points.
pub const GHOST_OVERLAY_H: f32 = 156.0;

/// Horizontal anchor of the cursor tip inside the overlay in logical points.
pub const GHOST_TIP_LOCAL_X: f32 = 140.0;

/// Vertical anchor of the cursor tip inside the overlay in logical points.
pub const GHOST_TIP_LOCAL_Y: f32 = 56.0;

/// Edge length of the square software-rasterized cursor/glow/ripple sprite in pixels/points.
pub const GHOST_SPRITE_SIZE: u32 = 120;

const GHOST_SPRITE_OFFSET_X: f32 = GHOST_TIP_LOCAL_X - (GHOST_SPRITE_SIZE as f32 * 0.5);
const GHOST_SPRITE_OFFSET_Y: f32 = 0.0;
const GHOST_SPRITE_TIP_X: f32 = GHOST_SPRITE_SIZE as f32 * 0.5;
const GHOST_SPRITE_TIP_Y: f32 = GHOST_TIP_LOCAL_Y;
const GHOST_SPRITE_BYTE_LEN: usize =
    (GHOST_SPRITE_SIZE as usize) * (GHOST_SPRITE_SIZE as usize) * 4;

const MIN_VISIBLE_ALPHA: f32 = 0.004;
const MAX_TICK_DT_SECS: f32 = 0.05;
const MAX_ACCUMULATED_TICK_DT_SECS: f32 = 0.5;
const OCCLUSION_PROBE_INTERVAL: Duration = Duration::from_millis(100);
const MAX_CLOSED_SESSION_TOMBSTONES: usize = 256;

const GHOST_OVERLAY_NAMES: [&str; MAX_GHOST_CURSOR_SLOTS] = [
    "Pigcode Ghost Cursor 0",
    "Pigcode Ghost Cursor 1",
    "Pigcode Ghost Cursor 2",
    "Pigcode Ghost Cursor 3",
];

/// Pure UI state rendered inside one click-through Ghost Cursor `Overlay`.
pub struct GhostCursorOverlayState {
    pub pixels: Pixels,
    pub badge_title: Option<String>,
    pub fill_rgb: [u8; 3],
    pub accent_rgb: [u8; 3],
    pub alpha: f32,
}

impl Default for GhostCursorOverlayState {
    fn default() -> Self {
        let colors = derive_session_colors("default", false);
        Self {
            pixels: transparent_sprite_pixels(),
            badge_title: None,
            fill_rgb: colors.fill,
            accent_rgb: colors.accent_dark,
            alpha: 0.0,
        }
    }
}

fn transparent_sprite_pixels() -> Pixels {
    Pixels::from_rgba(
        GHOST_SPRITE_SIZE,
        GHOST_SPRITE_SIZE,
        vec![0u8; GHOST_SPRITE_BYTE_LEN],
    )
}

fn rgb_alpha(rgb: [u8; 3], alpha: f32) -> Color {
    hex_rgba(rgb[0], rgb[1], rgb[2], alpha.clamp(0.0, 1.0))
}

fn srgb_channel_to_linear(c: u8) -> f32 {
    let s = f32::from(c) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb_u8(lin: f32) -> u8 {
    let lin = lin.clamp(0.0, 1.0);
    let s = if lin <= 0.003_130_8 {
        12.92 * lin
    } else {
        1.055 * lin.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Computes WCAG 2.x relative luminance for an sRGB color triplet.
#[must_use]
pub(crate) fn relative_luminance(rgb: [u8; 3]) -> f32 {
    0.2126 * srgb_channel_to_linear(rgb[0])
        + 0.7152 * srgb_channel_to_linear(rgb[1])
        + 0.0722 * srgb_channel_to_linear(rgb[2])
}

/// Ensures crisp white (`#FFFFFF`) text on the badge pill always meets WCAG AA contrast (>= 4.5:1),
/// even for luminous pastel palette hues such as `#FFE485` (Pineapple Soda).
#[must_use]
pub(crate) fn accessible_badge_fill_rgb(accent_rgb: [u8; 3]) -> [u8; 3] {
    // Contrast with white (L=1.0) is 1.05 / (L_bg + 0.05) >= 4.5 <=> L_bg <= 0.1833.
    const MAX_BADGE_LUMINANCE: f32 = 0.165;
    let lum = relative_luminance(accent_rgb);
    if lum <= MAX_BADGE_LUMINANCE {
        return accent_rgb;
    }
    let scale = MAX_BADGE_LUMINANCE / lum;
    [
        linear_to_srgb_u8(srgb_channel_to_linear(accent_rgb[0]) * scale),
        linear_to_srgb_u8(srgb_channel_to_linear(accent_rgb[1]) * scale),
        linear_to_srgb_u8(srgb_channel_to_linear(accent_rgb[2]) * scale),
    ]
}

/// Registers [`MAX_GHOST_CURSOR_SLOTS`] compact click-through Ghost Cursor overlays on `app` before
/// `App::run()` and inserts each created `window_number` directly into `excluded_windows`.
pub fn register_ghost_cursor_overlays(
    app: &mut App<DesktopState>,
    excluded_windows: ExcludedWindowRegistry,
) -> Vec<OverlayHandle<GhostCursorOverlayState>> {
    let mut handles = Vec::with_capacity(MAX_GHOST_CURSOR_SLOTS);
    for name in GHOST_OVERLAY_NAMES {
        let excluded = excluded_windows.clone();
        let spec = OverlaySpec::new(name, (GHOST_OVERLAY_W, GHOST_OVERLAY_H), view_ghost_cursor)
            .options(OverlayOptions {
                level: OverlayLevel::AboveOverlays,
                input: OverlayInput::None,
                keys: KeyPolicy::None,
                exclude_from_capture: cfg!(not(target_os = "macos")),
                display: DisplayTarget::Primary,
                prewarm: false,
                ..Default::default()
            })
            .on_created(move |created| {
                if let Some(wn) = created.window_number {
                    excluded.add_overlay(u64::from(wn));
                }
            });
        handles.push(app.overlay(spec, GhostCursorOverlayState::default()));
    }
    handles
}

/// Renders one Ghost Cursor overlay: the `120×120` rotated cursor/glow/ripple sprite anchored so
/// the tip lands at `(140.0, 56.0)`, plus an upright horizontally centered CJK pill badge at
/// `y = 101.0` (`GHOST_TIP_LOCAL_Y + BADGE_OFFSET_Y_PT`).
pub fn view_ghost_cursor(
    state: &GhostCursorOverlayState,
    _cx: &mut Cx<GhostCursorOverlayState>,
) -> El {
    let mut root = el()
        .key("ghost-cursor-overlay-root")
        .size(GHOST_OVERLAY_W, GHOST_OVERLAY_H)
        .transition(Transition::none())
        .child(
            el().key("ghost-cursor-sprite")
                .absolute(GHOST_SPRITE_OFFSET_X, GHOST_SPRITE_OFFSET_Y)
                .size(GHOST_SPRITE_SIZE as f32, GHOST_SPRITE_SIZE as f32)
                .pixels_fit(&state.pixels, SurfaceFit::Fit)
                .transition(Transition::none()),
        );

    if state.alpha > MIN_VISIBLE_ALPHA
        && let Some(title) = state.badge_title.as_deref()
        && !title.is_empty()
    {
        let alpha = state.alpha.clamp(0.0, 1.0);
        let bg_rgb = accessible_badge_fill_rgb(state.accent_rgb);
        let fill = rgb_alpha(bg_rgb, alpha * 0.92);
        let border = rgb_alpha(state.fill_rgb, alpha * 0.90);
        let shadow = Shadow::core_animation(0.0, 2.0, 8.0, Color::BLACK.alpha(alpha * 0.28));
        let badge_style = TextStyle::new(11.5, 500.0).lh(15.0);

        let badge = el()
            .key("ghost-cursor-badge")
            .h(24.0)
            .px(10.0)
            .max_w(BADGE_MAX_WIDTH_PT)
            .radius(12.0)
            .center()
            .fill(fill)
            .border(1.0, border)
            .box_shadow(shadow)
            .transition(Transition::none())
            .child(
                text(title.to_owned())
                    .font(badge_style)
                    .color(Color::WHITE.alpha(alpha))
                    .single_line()
                    .truncate(),
            );

        root = root.child(
            row()
                .key("ghost-cursor-badge-wrap")
                .absolute(0.0, GHOST_TIP_LOCAL_Y + BADGE_OFFSET_Y_PT)
                .w(GHOST_OVERLAY_W)
                .justify_center()
                .transition(Transition::none())
                .child(badge),
        );
    }

    root
}

/// Polling cadence returned by [`GhostCursorOverlayManager::tick`] to drive Rune's `Tx::wake_after`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GhostTickStatus {
    /// No visible ghost cursors exist: schedule zero timers (zero idle CPU).
    Idle,
    /// At least one cursor is visible but settled: poll at ~100ms for occlusion & 20s lease.
    VisibleIdle,
    /// Active glide, spring settle, click ripple, or fade-out: animate at ~60Hz (~16ms).
    Animating,
}

/// Read-only inspection snapshot of a tracked ghost cursor session (for diagnostics & tests).
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq)]
pub struct GhostSessionSnapshot {
    pub thread_id: String,
    pub x: f32,
    pub y: f32,
    pub visible: bool,
    pub effective_alpha: f32,
    pub slot: usize,
    pub overlay_shown: bool,
    pub placement_rect: Option<OverlayPlacement>,
    pub badge_title: Option<String>,
    pub colors: CursorColorSet,
    pub has_ripple: bool,
    pub target_pid: Option<u32>,
    pub target_app: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RasterSignature {
    heading_mrad: i32,
    colors: CursorColorSet,
    alpha_u8: u8,
    ripple_milli: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BadgeSignature {
    badge_title: Option<String>,
    fill_rgb: [u8; 3],
    accent_rgb: [u8; 3],
    alpha_u8: u8,
}

struct GhostOverlaySlot {
    handle: Option<OverlayHandle<GhostCursorOverlayState>>,
    pixels: Pixels,
    pixels_bound: bool,
    scratch: Vec<u8>,
    overlay_shown: bool,
    registered_window_number: Option<u32>,
    last_placement: Option<OverlayPlacement>,
    last_raster_sig: Option<RasterSignature>,
    last_badge_sig: Option<BadgeSignature>,
    raster_uploads: u64,
}

impl GhostOverlaySlot {
    fn new() -> Self {
        Self {
            handle: None,
            pixels: transparent_sprite_pixels(),
            pixels_bound: false,
            scratch: vec![0u8; GHOST_SPRITE_BYTE_LEN],
            overlay_shown: false,
            registered_window_number: None,
            last_placement: None,
            last_raster_sig: None,
            last_badge_sig: None,
            raster_uploads: 0,
        }
    }

    fn hide_if_shown(&mut self) {
        if self.overlay_shown {
            if let Some(handle) = &self.handle {
                handle.hide();
            }
            self.overlay_shown = false;
        }
    }
}

struct GhostSlotEntry {
    slot: usize,
    session: GhostCursorSession,
    last_event_seq: u64,
}

/// Manages up to [`MAX_GHOST_CURSOR_SLOTS`] concurrent multi-session ghost cursors across Rune
/// compact click-through overlays, including 11-color multi-session palette upgrades, zero-alloc
/// per-slot rasterization, 100ms point occlusion checks, and immediate hide on `TurnEnded`.
pub struct GhostCursorOverlayManager {
    slots: Vec<GhostOverlaySlot>,
    sessions: HashMap<String, GhostSlotEntry>,
    closed_sessions: HashSet<String>,
    closed_session_order: VecDeque<String>,
    event_seq: u64,
    reduce_motion: bool,
    last_tick_at: Option<Instant>,
    last_occlusion_probe_at: Option<Instant>,
}

impl Default for GhostCursorOverlayManager {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for GhostCursorOverlayManager {
    fn drop(&mut self) {
        self.hide_all();
    }
}

impl GhostCursorOverlayManager {
    /// Creates an overlay manager pre-sized with [`MAX_GHOST_CURSOR_SLOTS`] reusable scratch slots.
    /// Operates deterministically with 0 attached `OverlayHandle`s in headless tests.
    #[must_use]
    pub fn new() -> Self {
        let mut slots = Vec::with_capacity(MAX_GHOST_CURSOR_SLOTS);
        for _ in 0..MAX_GHOST_CURSOR_SLOTS {
            slots.push(GhostOverlaySlot::new());
        }
        Self {
            slots,
            sessions: HashMap::new(),
            closed_sessions: HashSet::new(),
            closed_session_order: VecDeque::new(),
            event_seq: 0,
            reduce_motion: false,
            last_tick_at: None,
            last_occlusion_probe_at: None,
        }
    }

    /// Binds registered Rune `OverlayHandle`s into the slot pool (up to [`MAX_GHOST_CURSOR_SLOTS`]).
    pub fn set_overlays(&mut self, handles: Vec<OverlayHandle<GhostCursorOverlayState>>) {
        for (slot, handle) in self.slots.iter_mut().zip(handles) {
            slot.handle = Some(handle);
            slot.pixels_bound = false;
            slot.overlay_shown = false;
            slot.registered_window_number = None;
            slot.last_placement = None;
            slot.last_raster_sig = None;
            slot.last_badge_sig = None;
        }
    }

    /// Synchronizes the user's Reduce Motion preference across existing and future cursor sessions.
    pub fn set_reduce_motion(&mut self, reduce_motion: bool) {
        if self.reduce_motion == reduce_motion {
            return;
        }
        self.reduce_motion = reduce_motion;
        for entry in self.sessions.values_mut() {
            entry.session.reduce_motion = reduce_motion;
        }
    }

    /// Registers any newly created overlay `window_number`s into `excluded_windows`, caching each
    /// slot's registered ID to avoid 60Hz `RwLock::write()` churn once registered.
    pub fn register_created_window_numbers(&mut self, excluded_windows: &ExcludedWindowRegistry) {
        for slot in &mut self.slots {
            if let Some(handle) = &slot.handle
                && let Some(wn) = handle.window_number()
                && slot.registered_window_number != Some(wn)
            {
                let id = u64::from(wn);
                if !excluded_windows.contains_overlay(id) {
                    excluded_windows.add_overlay(id);
                }
                slot.registered_window_number = Some(wn);
            }
        }
    }

    /// Returns the number of currently visible ghost cursor sessions.
    #[allow(dead_code)]
    #[must_use]
    pub fn visible_session_count(&self) -> usize {
        self.sessions
            .values()
            .filter(|entry| entry.session.visible)
            .count()
    }

    /// Returns `true` if `thread_id` has been tombstoned by `CuaVisualEvent::SessionClosed`.
    #[allow(dead_code)]
    #[must_use]
    pub fn is_session_closed(&self, thread_id: &str) -> bool {
        let tid = normalize_visual_thread_id(thread_id);
        self.closed_sessions.contains(&tid)
    }

    /// Returns a read-only snapshot of a tracked session for tests and diagnostics.
    #[allow(dead_code)]
    #[must_use]
    pub fn session_snapshot(&self, thread_id: &str) -> Option<GhostSessionSnapshot> {
        let tid = normalize_visual_thread_id(thread_id);
        let entry = self.sessions.get(&tid)?;
        let slot = self.slots.get(entry.slot)?;
        Some(GhostSessionSnapshot {
            thread_id: entry.session.thread_id.clone(),
            x: entry.session.x,
            y: entry.session.y,
            visible: entry.session.visible,
            effective_alpha: entry.session.effective_alpha(),
            slot: entry.slot,
            overlay_shown: slot.overlay_shown,
            placement_rect: slot.last_placement,
            badge_title: entry.session.badge_title.clone(),
            colors: entry.session.colors,
            has_ripple: entry.session.ripple.is_some(),
            target_pid: entry.session.target_pid,
            target_app: entry.session.target_app.clone(),
        })
    }

    #[cfg(test)]
    #[must_use]
    pub fn slot_raster_uploads(&self, slot_idx: usize) -> u64 {
        self.slots.get(slot_idx).map_or(0, |s| s.raster_uploads)
    }

    fn next_seq(&mut self) -> u64 {
        self.event_seq = self.event_seq.wrapping_add(1);
        self.event_seq
    }

    fn active_session_count(&self) -> usize {
        self.sessions
            .values()
            .filter(|entry| {
                entry.session.visible
                    || entry.session.target_pid.is_some()
                    || !entry.session.target_app.is_empty()
            })
            .count()
    }

    fn allocate_slot_for_new_session(&mut self) -> usize {
        let mut occupied = [false; MAX_GHOST_CURSOR_SLOTS];
        for entry in self.sessions.values() {
            if entry.slot < MAX_GHOST_CURSOR_SLOTS {
                occupied[entry.slot] = true;
            }
        }
        if let Some(free) = occupied.iter().position(|used| !used) {
            return free;
        }

        // Pool full: evict oldest hidden session first, otherwise oldest active session.
        let evict_key = self
            .sessions
            .iter()
            .filter(|(_, e)| !e.session.visible)
            .min_by_key(|(_, e)| e.last_event_seq)
            .map(|(k, _)| k.clone())
            .or_else(|| {
                self.sessions
                    .iter()
                    .min_by_key(|(_, e)| e.last_event_seq)
                    .map(|(k, _)| k.clone())
            });

        if let Some(key) = evict_key
            && let Some(removed) = self.sessions.remove(&key)
        {
            self.hide_and_reset_slot(removed.slot);
            return removed.slot;
        }
        0
    }

    fn hide_and_reset_slot(&mut self, slot_idx: usize) {
        if let Some(slot) = self.slots.get_mut(slot_idx) {
            slot.hide_if_shown();
            slot.last_placement = None;
            slot.last_raster_sig = None;
            slot.last_badge_sig = None;
        }
    }

    fn ensure_session_mut(&mut self, tid: &str) -> &mut GhostSlotEntry {
        let seq = self.next_seq();
        if !self.sessions.contains_key(tid) {
            let slot = self.allocate_slot_for_new_session();
            let multi = self.active_session_count() >= 1;
            let session = GhostCursorSession::new(tid.to_owned(), multi, self.reduce_motion);
            self.sessions.insert(
                tid.to_owned(),
                GhostSlotEntry {
                    slot,
                    session,
                    last_event_seq: seq,
                },
            );
        }
        let entry = self
            .sessions
            .get_mut(tid)
            .expect("session inserted or pre-existing");
        entry.last_event_seq = seq;
        entry
    }

    fn prepare_session_color_before_activation(&mut self, tid: &str) {
        let active_others = self
            .sessions
            .iter()
            .filter(|(k, e)| {
                k.as_str() != tid
                    && (e.session.visible
                        || e.session.target_pid.is_some()
                        || !e.session.target_app.is_empty())
            })
            .count();
        if active_others == 0
            && let Some(entry) = self.sessions.get_mut(tid)
            && !entry.session.visible
            && entry.session.colors.fill != DEFAULT_CURSOR_FILL
        {
            entry.session.colors = derive_session_colors(tid, false);
        }
    }

    fn upgrade_palette_if_concurrent(&mut self) {
        if self.active_session_count() < 2 {
            return;
        }
        for (tid, entry) in &mut self.sessions {
            let is_active = entry.session.visible
                || entry.session.target_pid.is_some()
                || !entry.session.target_app.is_empty();
            if is_active {
                entry.session.colors = derive_session_colors(tid, true);
            }
        }
    }

    fn tombstone_session(&mut self, tid: String) {
        if self.closed_sessions.insert(tid.clone()) {
            self.closed_session_order.push_back(tid);
            while self.closed_session_order.len() > MAX_CLOSED_SESSION_TOMBSTONES {
                if let Some(oldest) = self.closed_session_order.pop_front() {
                    self.closed_sessions.remove(&oldest);
                }
            }
        }
    }

    /// Consumes a single visual telemetry event from [`pigcode_computer_use::CuaVisualEventBus`].
    pub fn handle_event(&mut self, ev: CuaVisualEvent) {
        let tid = normalize_visual_thread_id(ev.thread_id());

        if let CuaVisualEvent::SessionClosed { .. } = ev {
            if let Some(removed) = self.sessions.remove(&tid) {
                self.hide_and_reset_slot(removed.slot);
            }
            self.tombstone_session(tid);
            return;
        }

        if self.closed_sessions.contains(&tid) {
            return;
        }

        match ev {
            CuaVisualEvent::TargetBound { pid, app_name, .. } => {
                self.prepare_session_color_before_activation(&tid);
                let entry = self.ensure_session_mut(&tid);
                entry.session.target_pid = pid;
                let trimmed = app_name.trim();
                if !trimmed.is_empty() {
                    entry.session.target_app = trimmed.to_owned();
                }
                self.upgrade_palette_if_concurrent();
            }
            CuaVisualEvent::PointerMove {
                x, y, action_title, ..
            } => {
                self.prepare_session_color_before_activation(&tid);
                let entry = self.ensure_session_mut(&tid);
                entry.session.move_to(x, y, action_title.as_deref());
                self.upgrade_palette_if_concurrent();
            }
            CuaVisualEvent::PointerClick {
                x, y, action_title, ..
            } => {
                self.prepare_session_color_before_activation(&tid);
                let entry = self.ensure_session_mut(&tid);
                entry.session.trigger_click(x, y, action_title.as_deref());
                self.upgrade_palette_if_concurrent();
            }
            CuaVisualEvent::PointerDrag {
                from,
                to,
                action_title,
                ..
            } => {
                self.prepare_session_color_before_activation(&tid);
                let entry = self.ensure_session_mut(&tid);
                if from.0.is_finite() && from.1.is_finite() {
                    entry.session.x = from.0;
                    entry.session.y = from.1;
                    entry.session.placed = true;
                }
                if to.0.is_finite() && to.1.is_finite() {
                    entry.session.move_to(to.0, to.1, action_title.as_deref());
                } else if from.0.is_finite() && from.1.is_finite() {
                    entry
                        .session
                        .move_to(from.0, from.1, action_title.as_deref());
                }
                self.upgrade_palette_if_concurrent();
            }
            CuaVisualEvent::PointerScroll {
                x, y, action_title, ..
            } => {
                self.prepare_session_color_before_activation(&tid);
                let entry = self.ensure_session_mut(&tid);
                entry.session.move_to(x, y, action_title.as_deref());
                self.upgrade_palette_if_concurrent();
            }
            CuaVisualEvent::KeyAction {
                x, y, action_title, ..
            } => {
                if let (Some(px), Some(py)) = (x, y)
                    && px.is_finite()
                    && py.is_finite()
                {
                    self.prepare_session_color_before_activation(&tid);
                    let entry = self.ensure_session_mut(&tid);
                    entry.session.move_to(px, py, action_title.as_deref());
                    self.upgrade_palette_if_concurrent();
                } else if self
                    .sessions
                    .get(&tid)
                    .is_some_and(|e| e.session.placed && e.session.visible)
                {
                    let seq = self.next_seq();
                    if let Some(entry) = self.sessions.get_mut(&tid) {
                        entry.last_event_seq = seq;
                        if let Some(title) = action_title.as_deref() {
                            entry.session.badge_title = sanitize_badge_title(title);
                        }
                        entry.session.lease_remaining = ACTIVITY_LEASE_SECS;
                        entry.session.idle_alpha = 1.0;
                    }
                }
            }
            CuaVisualEvent::TurnEnded { .. } => {
                if let Some(entry) = self.sessions.get_mut(&tid) {
                    let slot = entry.slot;
                    entry.session.hide_immediately();
                    if let Some(slot_state) = self.slots.get_mut(slot) {
                        slot_state.hide_if_shown();
                    }
                }
            }
            CuaVisualEvent::SessionClosed { .. } => unreachable!("handled above"),
        }
    }

    /// Immediately hides every active ghost cursor session and overlay window (e.g. kill-switch
    /// or application shutdown).
    pub fn hide_all(&mut self) {
        for entry in self.sessions.values_mut() {
            entry.session.hide_immediately();
        }
        for slot in &mut self.slots {
            slot.hide_if_shown();
        }
        self.last_tick_at = None;
        self.last_occlusion_probe_at = None;
    }

    /// Advances cursor kinematics, runs 100ms point occlusion probes, updates dirty slot pixels &
    /// placement rects, and returns the required polling cadence.
    pub fn tick(&mut self, now: Instant, backend: &Arc<dyn PlatformBackend>) -> GhostTickStatus {
        let has_any_visible_before = self.sessions.values().any(|e| e.session.visible);
        if !has_any_visible_before {
            for slot in &mut self.slots {
                slot.hide_if_shown();
            }
            self.last_tick_at = None;
            self.last_occlusion_probe_at = None;
            return GhostTickStatus::Idle;
        }

        let raw_dt = self
            .last_tick_at
            .map(|prev| {
                now.saturating_duration_since(prev)
                    .as_secs_f32()
                    .clamp(0.0, MAX_ACCUMULATED_TICK_DT_SECS)
            })
            .unwrap_or(0.0);
        self.last_tick_at = Some(now);

        let should_probe_occlusion = self
            .last_occlusion_probe_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= OCCLUSION_PROBE_INTERVAL);
        let mut probed_any = false;

        let mut any_visible = false;
        let mut any_animating = false;

        for entry in self.sessions.values_mut() {
            let was_visible = entry.session.visible;
            if should_probe_occlusion
                && entry.session.visible
                && let Some(pid) = entry.session.target_pid
            {
                let probe = backend.probe_point_occlusion(entry.session.x, entry.session.y, pid);
                entry.session.apply_occlusion_probe(probe);
                probed_any = true;
            }

            if raw_dt > 0.0 {
                let mut remaining = raw_dt;
                while remaining > 0.0 && entry.session.visible {
                    let step = remaining.min(MAX_TICK_DT_SECS);
                    entry.session.tick(step);
                    remaining -= step;
                }
            }
            if was_visible && !entry.session.visible {
                // Idle lease expired: clear target_pid/target_app so this session no longer
                // inflates `active_session_count()` for subsequent single-session color selection.
                entry.session.hide_immediately();
            }

            let Some(slot) = self.slots.get_mut(entry.slot) else {
                continue;
            };

            if !entry.session.visible {
                slot.hide_if_shown();
                continue;
            }

            any_visible = true;
            if entry.session.is_animating() {
                any_animating = true;
            }

            let alpha = entry.session.effective_alpha();
            if alpha <= MIN_VISIBLE_ALPHA {
                // Temporarily occluded or faded out: keep `visible == true` so 100ms occlusion
                // probing can restore the cursor when the target window re-emerges, while hiding
                // the OS overlay window immediately.
                slot.hide_if_shown();
                continue;
            }

            let ripple_progress = entry.session.ripple.map(|r| r.progress());
            let alpha_u8 = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            let raster_sig = RasterSignature {
                heading_mrad: (entry.session.heading_rad * 1000.0).round() as i32,
                colors: entry.session.colors,
                alpha_u8,
                ripple_milli: ripple_progress
                    .map(|p| (p * 1000.0).round().clamp(0.0, 1000.0) as u16),
            };
            if slot.last_raster_sig != Some(raster_sig) {
                rasterize_cursor_rgba_into(
                    &mut slot.scratch,
                    GHOST_SPRITE_SIZE,
                    GHOST_SPRITE_SIZE,
                    GHOST_SPRITE_TIP_X,
                    GHOST_SPRITE_TIP_Y,
                    entry.session.heading_rad,
                    entry.session.colors,
                    alpha,
                    ripple_progress,
                );
                slot.pixels.update_rects(
                    GHOST_SPRITE_SIZE,
                    GHOST_SPRITE_SIZE,
                    &slot.scratch,
                    &[[0, 0, GHOST_SPRITE_SIZE, GHOST_SPRITE_SIZE]],
                );
                slot.last_raster_sig = Some(raster_sig);
                slot.raster_uploads = slot.raster_uploads.saturating_add(1);
            }

            let badge_sig = BadgeSignature {
                badge_title: entry.session.badge_title.clone(),
                fill_rgb: entry.session.colors.fill,
                accent_rgb: entry.session.colors.accent_dark,
                alpha_u8,
            };
            if !slot.pixels_bound || slot.last_badge_sig.as_ref() != Some(&badge_sig) {
                if let Some(handle) = &slot.handle {
                    let bind_pixels = (!slot.pixels_bound).then(|| slot.pixels.clone());
                    let badge_title = entry.session.badge_title.clone();
                    let fill_rgb = entry.session.colors.fill;
                    let accent_rgb = entry.session.colors.accent_dark;
                    handle.update(move |st, _tx| {
                        if let Some(px) = bind_pixels {
                            st.pixels = px;
                        }
                        st.badge_title = badge_title;
                        st.fill_rgb = fill_rgb;
                        st.accent_rgb = accent_rgb;
                        st.alpha = alpha;
                    });
                }
                slot.pixels_bound = true;
                slot.last_badge_sig = Some(badge_sig);
            }

            let placement = OverlayPlacement::Rect {
                x: (entry.session.x - GHOST_TIP_LOCAL_X).round(),
                y: (entry.session.y - GHOST_TIP_LOCAL_Y).round(),
                width: GHOST_OVERLAY_W,
                height: GHOST_OVERLAY_H,
            };
            if slot.last_placement != Some(placement) {
                if let Some(handle) = &slot.handle {
                    handle.set_placement(Some(placement));
                }
                slot.last_placement = Some(placement);
            }

            if !slot.overlay_shown {
                if let Some(handle) = &slot.handle {
                    handle.show();
                }
                slot.overlay_shown = true;
            }
        }

        if probed_any {
            self.last_occlusion_probe_at = Some(now);
        }

        if any_animating {
            GhostTickStatus::Animating
        } else if any_visible {
            GhostTickStatus::VisibleIdle
        } else {
            self.last_tick_at = None;
            self.last_occlusion_probe_at = None;
            GhostTickStatus::Idle
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use pigcode_computer_use::{
        ActionExecution, AxNode, BackendError, ComputerAction, DisplayInfo, ExecutionTier,
        OcclusionProbe, PermissionState, PermissionStatus, SESSION_PALETTE, TargetContext,
        WindowInfo,
        backend::{BoxFuture, RawCaptureFrame},
    };

    struct MockOcclusionBackend {
        probe: Mutex<OcclusionProbe>,
    }

    impl MockOcclusionBackend {
        fn new(probe: OcclusionProbe) -> Arc<Self> {
            Arc::new(Self {
                probe: Mutex::new(probe),
            })
        }

        fn set_probe(&self, probe: OcclusionProbe) {
            *self.probe.lock().unwrap_or_else(|p| p.into_inner()) = probe;
        }
    }

    impl PlatformBackend for MockOcclusionBackend {
        fn execution_tier(&self) -> ExecutionTier {
            ExecutionTier::DirectHost
        }

        fn check_permissions(&self) -> BoxFuture<'_, Result<PermissionStatus, BackendError>> {
            Box::pin(async {
                Ok(PermissionStatus {
                    os: "macos".into(),
                    screen_capture: PermissionState::Granted,
                    accessibility: PermissionState::Granted,
                    input_injection: PermissionState::Granted,
                    input_monitoring: PermissionState::Granted,
                    recommended_tier: ExecutionTier::DirectHost,
                    guidance: Vec::new(),
                })
            })
        }

        fn list_displays(&self) -> BoxFuture<'_, Result<Vec<DisplayInfo>, BackendError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn list_windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, BackendError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn inspect_target<'a>(
            &'a self,
            _action: &'a ComputerAction,
            _window_id: Option<&'a str>,
        ) -> BoxFuture<'a, Result<TargetContext, BackendError>> {
            Box::pin(async { Ok(TargetContext::default()) })
        }

        fn capture_rgba(
            &self,
            _window_id: Option<&str>,
        ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
            Box::pin(async { Err(BackendError::Unsupported("mock".into())) })
        }

        fn ax_snapshot(
            &self,
            _window_id: Option<&str>,
            _max_depth: u8,
        ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
            Box::pin(async { Ok([0, 0]) })
        }

        fn execute_action<'a>(
            &'a self,
            _action: &'a ComputerAction,
            _target: &'a TargetContext,
            _synthetic_event_magic: u64,
        ) -> BoxFuture<'a, Result<ActionExecution, BackendError>> {
            Box::pin(async { Err(BackendError::Unsupported("mock".into())) })
        }

        fn probe_point_occlusion(&self, _x: f32, _y: f32, _target_pid: u32) -> OcclusionProbe {
            *self.probe.lock().unwrap_or_else(|p| p.into_inner())
        }
    }

    #[test]
    fn target_bound_click_allocates_slot_computes_negative_rect_and_upgrades_palette() {
        let backend: Arc<dyn PlatformBackend> = MockOcclusionBackend::new(OcclusionProbe::Visible);
        let mut mgr = GhostCursorOverlayManager::new();
        mgr.set_reduce_motion(true);
        let t0 = Instant::now();

        mgr.handle_event(CuaVisualEvent::TargetBound {
            thread_id: "thread-1".into(),
            pid: Some(101),
            window_id: Some("win-101".into()),
            app_name: "Calculator".into(),
        });
        mgr.handle_event(CuaVisualEvent::PointerClick {
            thread_id: "thread-1".into(),
            x: -360.0,
            y: 120.0,
            double_click: false,
            action_title: Some("点击「7」".into()),
        });

        let status = mgr.tick(t0, &backend);
        assert_eq!(status, GhostTickStatus::Animating);
        assert_eq!(mgr.visible_session_count(), 1);

        let snap1 = mgr.session_snapshot("thread-1").expect("session 1");
        assert_eq!(snap1.slot, 0);
        assert!(snap1.visible);
        assert!(snap1.overlay_shown);
        assert!(snap1.has_ripple);
        assert_eq!(snap1.badge_title.as_deref(), Some("点击「7」"));
        assert_eq!(
            snap1.colors.fill, DEFAULT_CURSOR_FILL,
            "single active session must use default #1F8CFF"
        );
        assert_eq!(
            snap1.placement_rect,
            Some(OverlayPlacement::Rect {
                x: -360.0 - GHOST_TIP_LOCAL_X,
                y: 120.0 - GHOST_TIP_LOCAL_Y,
                width: GHOST_OVERLAY_W,
                height: GHOST_OVERLAY_H,
            }),
            "negative multi-monitor coordinates must map cleanly to x-140, y-56"
        );

        // Second concurrent session upgrades BOTH sessions to deterministic 11-color palette.
        mgr.handle_event(CuaVisualEvent::TargetBound {
            thread_id: "thread-2".into(),
            pid: Some(202),
            window_id: Some("win-202".into()),
            app_name: "Notes".into(),
        });
        mgr.handle_event(CuaVisualEvent::PointerClick {
            thread_id: "thread-2".into(),
            x: 420.0,
            y: 260.0,
            double_click: false,
            action_title: Some("输入笔记".into()),
        });

        let _ = mgr.tick(t0 + Duration::from_millis(16), &backend);
        assert_eq!(mgr.visible_session_count(), 2);

        let snap1_multi = mgr.session_snapshot("thread-1").expect("session 1");
        let snap2_multi = mgr.session_snapshot("thread-2").expect("session 2");
        assert_ne!(snap1_multi.slot, snap2_multi.slot);
        assert_eq!(
            snap1_multi.colors,
            derive_session_colors("thread-1", true),
            "first session must switch to 11-color palette when concurrent session starts"
        );
        assert_eq!(
            snap2_multi.colors,
            derive_session_colors("thread-2", true),
            "second session must use 11-color palette"
        );
        assert_ne!(snap1_multi.colors.fill, snap2_multi.colors.fill);

        // Advance past click ripple duration (420ms) and verify static cursor skips redundant GPU uploads.
        let mut now = t0 + Duration::from_millis(16);
        for _ in 0..12 {
            now += Duration::from_millis(45);
            let _ = mgr.tick(now, &backend);
        }
        assert_eq!(
            mgr.tick(now + Duration::from_millis(16), &backend),
            GhostTickStatus::VisibleIdle
        );
        let uploads_before = mgr.slot_raster_uploads(snap1_multi.slot);
        let _ = mgr.tick(now + Duration::from_millis(32), &backend);
        assert_eq!(
            mgr.slot_raster_uploads(snap1_multi.slot),
            uploads_before,
            "static cursor must skip redundant rasterization & GPU uploads"
        );
    }

    #[test]
    fn turn_ended_hides_only_that_session_and_session_closed_tombstones_late_events() {
        let backend: Arc<dyn PlatformBackend> = MockOcclusionBackend::new(OcclusionProbe::Visible);
        let mut mgr = GhostCursorOverlayManager::new();
        mgr.set_reduce_motion(true);
        let t0 = Instant::now();

        mgr.handle_event(CuaVisualEvent::PointerClick {
            thread_id: "t-a".into(),
            x: 100.0,
            y: 100.0,
            double_click: false,
            action_title: Some("点击 A".into()),
        });
        mgr.handle_event(CuaVisualEvent::PointerClick {
            thread_id: "t-b".into(),
            x: 300.0,
            y: 300.0,
            double_click: false,
            action_title: Some("点击 B".into()),
        });
        let _ = mgr.tick(t0, &backend);
        assert_eq!(mgr.visible_session_count(), 2);

        // TurnEnded hides ONLY `t-a` immediately while keeping `t-b` visible.
        mgr.handle_event(CuaVisualEvent::TurnEnded {
            thread_id: "t-a".into(),
        });
        let snap_a = mgr.session_snapshot("t-a").expect("t-a kept hidden");
        let snap_b = mgr.session_snapshot("t-b").expect("t-b still active");
        assert!(!snap_a.visible);
        assert!(!snap_a.overlay_shown);
        assert_eq!(snap_a.effective_alpha, 0.0);
        assert!(snap_b.visible);
        assert!(snap_b.overlay_shown);
        assert_eq!(mgr.visible_session_count(), 1);

        // SessionClosed removes `t-b`, frees its slot, and tombstones late events.
        let freed_slot = snap_b.slot;
        mgr.handle_event(CuaVisualEvent::SessionClosed {
            thread_id: "t-b".into(),
        });
        assert!(mgr.session_snapshot("t-b").is_none());
        assert!(mgr.is_session_closed("t-b"));
        assert_eq!(mgr.visible_session_count(), 0);
        assert_eq!(
            mgr.tick(t0 + Duration::from_millis(16), &backend),
            GhostTickStatus::Idle
        );

        // Late motion/click for closed `t-b` must be silently ignored.
        mgr.handle_event(CuaVisualEvent::PointerClick {
            thread_id: "t-b".into(),
            x: 500.0,
            y: 500.0,
            double_click: false,
            action_title: Some("迟到事件".into()),
        });
        assert!(mgr.session_snapshot("t-b").is_none());
        assert_eq!(mgr.visible_session_count(), 0);

        // Freed slot can be reused by a fresh session.
        mgr.handle_event(CuaVisualEvent::PointerMove {
            thread_id: "t-c".into(),
            x: 220.0,
            y: 180.0,
            action_title: None,
        });
        let snap_c = mgr.session_snapshot("t-c").expect("t-c created");
        assert_eq!(snap_c.slot, freed_slot);
    }

    #[test]
    fn occlusion_probe_hides_immediately_on_occluded_and_after_three_uncertain_ticks() {
        let mock = MockOcclusionBackend::new(OcclusionProbe::Visible);
        let backend: Arc<dyn PlatformBackend> = mock.clone();
        let mut mgr = GhostCursorOverlayManager::new();
        mgr.set_reduce_motion(true);
        let t0 = Instant::now();

        mgr.handle_event(CuaVisualEvent::TargetBound {
            thread_id: "t-occ".into(),
            pid: Some(777),
            window_id: Some("w-777".into()),
            app_name: "Preview".into(),
        });
        mgr.handle_event(CuaVisualEvent::PointerMove {
            thread_id: "t-occ".into(),
            x: 240.0,
            y: 180.0,
            action_title: Some("移动光标".into()),
        });

        let _ = mgr.tick(t0, &backend);
        assert!(mgr.session_snapshot("t-occ").unwrap().overlay_shown);

        // 2 consecutive Uncertain probes (100ms apart) must keep cursor visible.
        mock.set_probe(OcclusionProbe::Uncertain);
        let _ = mgr.tick(t0 + Duration::from_millis(100), &backend);
        assert!(
            mgr.session_snapshot("t-occ").unwrap().overlay_shown,
            "1st Uncertain tick must keep cursor visible"
        );
        let _ = mgr.tick(t0 + Duration::from_millis(200), &backend);
        assert!(
            mgr.session_snapshot("t-occ").unwrap().overlay_shown,
            "2nd Uncertain tick must keep cursor visible"
        );

        // 3rd consecutive Uncertain probe hides the overlay while keeping session alive for recovery.
        let status = mgr.tick(t0 + Duration::from_millis(300), &backend);
        let snap = mgr.session_snapshot("t-occ").unwrap();
        assert!(!snap.overlay_shown, "3rd Uncertain tick must hide overlay");
        assert_eq!(snap.effective_alpha, 0.0);
        assert_eq!(status, GhostTickStatus::VisibleIdle);

        // Returning Visible restores the overlay immediately.
        mock.set_probe(OcclusionProbe::Visible);
        let _ = mgr.tick(t0 + Duration::from_millis(400), &backend);
        let snap = mgr.session_snapshot("t-occ").unwrap();
        assert!(snap.overlay_shown);
        assert!(snap.effective_alpha > 0.99);

        // Deterministic Occluded hides immediately on the very first probe.
        mock.set_probe(OcclusionProbe::Occluded);
        let _ = mgr.tick(t0 + Duration::from_millis(500), &backend);
        let snap = mgr.session_snapshot("t-occ").unwrap();
        assert!(!snap.overlay_shown, "Occluded must hide immediately");
        assert_eq!(snap.effective_alpha, 0.0);
    }

    #[test]
    fn key_action_without_coords_updates_badge_and_refreshes_lease_without_moving() {
        let backend: Arc<dyn PlatformBackend> = MockOcclusionBackend::new(OcclusionProbe::Visible);
        let mut mgr = GhostCursorOverlayManager::new();
        mgr.set_reduce_motion(true);
        let t0 = Instant::now();

        mgr.handle_event(CuaVisualEvent::PointerMove {
            thread_id: "t-key".into(),
            x: 310.0,
            y: 220.0,
            action_title: Some("聚焦输入框".into()),
        });
        let _ = mgr.tick(t0, &backend);

        mgr.handle_event(CuaVisualEvent::KeyAction {
            thread_id: "t-key".into(),
            x: None,
            y: None,
            action_title: Some("输入「123」".into()),
        });
        let snap = mgr.session_snapshot("t-key").unwrap();
        assert_eq!(snap.x, 310.0);
        assert_eq!(snap.y, 220.0);
        assert_eq!(snap.badge_title.as_deref(), Some("输入「123」"));
    }

    #[test]
    fn all_palette_colors_meet_wcag_aa_contrast_on_pill_badge() {
        let mut all_fills = vec![DEFAULT_CURSOR_FILL];
        all_fills.extend_from_slice(&SESSION_PALETTE);
        for fill in all_fills {
            let accent = pigcode_computer_use::darken_hsl(fill, 0.55);
            let bg = accessible_badge_fill_rgb(accent);
            let lum = relative_luminance(bg);
            let contrast = (1.0 + 0.05) / (lum + 0.05);
            assert!(
                contrast >= 4.5,
                "fill {fill:?} -> badge bg {bg:?} contrast {contrast:.2} < 4.5"
            );
        }
    }

    #[test]
    fn view_ghost_cursor_mounts_sprite_and_upright_cjk_badge_headlessly() {
        let colors = derive_session_colors("thread-1", true);
        let state = GhostCursorOverlayState {
            pixels: transparent_sprite_pixels(),
            badge_title: Some("点击「7」计算器按钮".into()),
            fill_rgb: colors.fill,
            accent_rgb: colors.accent_dark,
            alpha: 1.0,
        };
        let mut rt = rune::Runtime::new(
            state,
            view_ghost_cursor,
            (GHOST_OVERLAY_W, GHOST_OVERLAY_H),
            rune::Env::new(true, 2.0),
        );
        rt.frame(0.0);
        assert!(rt.find("ghost-cursor-overlay-root").is_some());
        assert!(rt.find("ghost-cursor-sprite").is_some());
        assert!(rt.find("ghost-cursor-badge").is_some());
    }

    #[test]
    fn pointer_drag_and_slot_pool_eviction_handle_more_than_four_sessions() {
        let backend: Arc<dyn PlatformBackend> = MockOcclusionBackend::new(OcclusionProbe::Visible);
        let mut mgr = GhostCursorOverlayManager::new();
        let t0 = Instant::now();

        mgr.handle_event(CuaVisualEvent::PointerDrag {
            thread_id: "s-0".into(),
            from: (50.0, 60.0),
            to: (250.0, 260.0),
            action_title: Some("拖拽滑块".into()),
        });
        let status = mgr.tick(t0, &backend);
        assert_eq!(status, GhostTickStatus::Animating);
        let drag_snap = mgr.session_snapshot("s-0").unwrap();
        assert_eq!(drag_snap.badge_title.as_deref(), Some("拖拽滑块"));
        assert!(drag_snap.overlay_shown);

        // Fill remaining 3 slots (s-1, s-2, s-3).
        for idx in 1..MAX_GHOST_CURSOR_SLOTS {
            mgr.handle_event(CuaVisualEvent::PointerMove {
                thread_id: format!("s-{idx}"),
                x: (idx as f32) * 100.0,
                y: 120.0,
                action_title: None,
            });
        }
        let _ = mgr.tick(t0 + Duration::from_millis(16), &backend);
        assert_eq!(mgr.visible_session_count(), MAX_GHOST_CURSOR_SLOTS);

        // Hide s-1 via TurnEnded; 5th session s-4 must prefer evicting hidden s-1's slot.
        let hidden_slot = mgr.session_snapshot("s-1").unwrap().slot;
        mgr.handle_event(CuaVisualEvent::TurnEnded {
            thread_id: "s-1".into(),
        });
        mgr.handle_event(CuaVisualEvent::PointerMove {
            thread_id: "s-4".into(),
            x: 500.0,
            y: 300.0,
            action_title: Some("第五会话".into()),
        });
        assert!(mgr.session_snapshot("s-1").is_none());
        let snap4 = mgr.session_snapshot("s-4").unwrap();
        assert_eq!(snap4.slot, hidden_slot);
        assert_eq!(snap4.badge_title.as_deref(), Some("第五会话"));

        // Verify coordinate-less KeyAction bumps `last_event_seq` so an actively typing session is
        // NOT evicted ahead of an older idle session when a 5th visible session arrives.
        let mut mgr2 = GhostCursorOverlayManager::new();
        mgr2.set_reduce_motion(true);
        for idx in 0..MAX_GHOST_CURSOR_SLOTS {
            mgr2.handle_event(CuaVisualEvent::PointerMove {
                thread_id: format!("k-{idx}"),
                x: (idx as f32) * 80.0,
                y: 80.0,
                action_title: None,
            });
        }
        // k-0 was oldest; sending a coordinate-less KeyAction refreshes k-0's recency so k-1 becomes oldest.
        mgr2.handle_event(CuaVisualEvent::KeyAction {
            thread_id: "k-0".into(),
            x: None,
            y: None,
            action_title: Some("键盘输入".into()),
        });
        mgr2.handle_event(CuaVisualEvent::PointerMove {
            thread_id: "k-4".into(),
            x: 400.0,
            y: 200.0,
            action_title: None,
        });
        assert!(
            mgr2.session_snapshot("k-0").is_some(),
            "keyboard-active session k-0 must not be evicted before older k-1"
        );
        assert!(
            mgr2.session_snapshot("k-1").is_none(),
            "oldest untouched session k-1 should be evicted first"
        );
    }

    #[test]
    fn visible_idle_100ms_ticks_expire_lease_in_20s_and_reset_next_single_session_to_default_blue()
    {
        let backend: Arc<dyn PlatformBackend> = MockOcclusionBackend::new(OcclusionProbe::Visible);
        let mut mgr = GhostCursorOverlayManager::new();
        mgr.set_reduce_motion(true);
        let t0 = Instant::now();

        mgr.handle_event(CuaVisualEvent::TargetBound {
            thread_id: "lease-a".into(),
            pid: Some(901),
            window_id: Some("w-901".into()),
            app_name: "Calculator".into(),
        });
        mgr.handle_event(CuaVisualEvent::PointerMove {
            thread_id: "lease-a".into(),
            x: 200.0,
            y: 200.0,
            action_title: Some("等待操作".into()),
        });

        let mut now = t0;
        assert_eq!(mgr.tick(now, &backend), GhostTickStatus::VisibleIdle);
        assert!(mgr.session_snapshot("lease-a").unwrap().overlay_shown);

        // Advance 19.5s in 100ms VisibleIdle steps: cursor must still be visible.
        for _ in 0..195 {
            now += Duration::from_millis(100);
            let _ = mgr.tick(now, &backend);
        }
        assert!(
            mgr.session_snapshot("lease-a").unwrap().visible,
            "cursor must remain visible at 19.5s"
        );

        // Advance another 1.0s (total 20.5s > 20.0s lease + 0.18s fade): cursor must expire cleanly
        // in ~20s wall-clock time (NOT ~40s!) and clear target_pid/target_app.
        let mut final_status = GhostTickStatus::VisibleIdle;
        for _ in 0..10 {
            now += Duration::from_millis(100);
            final_status = mgr.tick(now, &backend);
        }
        assert_eq!(final_status, GhostTickStatus::Idle);
        let expired = mgr.session_snapshot("lease-a").unwrap();
        assert!(!expired.visible);
        assert!(!expired.overlay_shown);
        assert_eq!(expired.target_pid, None);
        assert!(expired.target_app.is_empty());

        // A brand-new single session arriving after lease expiry must use default #1F8CFF.
        mgr.handle_event(CuaVisualEvent::TargetBound {
            thread_id: "lease-b".into(),
            pid: Some(902),
            window_id: Some("w-902".into()),
            app_name: "Notes".into(),
        });
        mgr.handle_event(CuaVisualEvent::PointerMove {
            thread_id: "lease-b".into(),
            x: 320.0,
            y: 240.0,
            action_title: None,
        });
        let snap_b = mgr.session_snapshot("lease-b").unwrap();
        assert_eq!(
            snap_b.colors.fill, DEFAULT_CURSOR_FILL,
            "lease-expired session must not poison single-session #1F8CFF color selection"
        );
    }
}
