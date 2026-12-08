//! Pure-Rust ghost cursor kinematics, session color palette, badge sanitization, occlusion
//! state machine, and software RGBA rasterizer aligned with multi-session CUA overlay semantics.

use std::f32::consts::{FRAC_PI_4, PI};

/// Default single-session cursor fill (`#1F8CFF`).
pub const DEFAULT_CURSOR_FILL: [u8; 3] = [0x1F, 0x8C, 0xFF];

/// Eleven-color multi-session cursor palette.
pub const SESSION_PALETTE: [[u8; 3]; 11] = [
    [0xFF, 0xE4, 0x85],
    [0xF6, 0x98, 0xDB],
    [0xE1, 0xEE, 0xAF],
    [0xFF, 0xD3, 0xE4],
    [0x92, 0xD1, 0xFF],
    [0xFF, 0xD0, 0x58],
    [0xAF, 0xDF, 0xEE],
    [0xFF, 0xBD, 0xB4],
    [0xF7, 0x29, 0x67],
    [0x46, 0xC6, 0xD7],
    [0xBC, 0xAC, 0xDD],
];

/// Display footprint (including outline and glow halo) in logical points.
pub const CURSOR_DISPLAY_FOOTPRINT_PT: f32 = 42.0;

/// Vertical offset of the action badge beneath the cursor tip in logical points.
pub const BADGE_OFFSET_Y_PT: f32 = 45.0;

/// Maximum width of the action badge pill in logical points.
pub const BADGE_MAX_WIDTH_PT: f32 = 188.0;

/// Maximum character count rendered in a sanitized action badge title.
pub const BADGE_MAX_CHARS: usize = 28;

/// Initial diagonal approach distance on first placement in logical points.
pub const SEED_OFFSET_PT: f32 = 140.0;

/// Maximum duration of the Bezier glide phase regardless of screen span.
pub const MAX_GLIDE_SECS: f32 = 0.8;

/// Duration a cursor remains fully opaque after its last activity before fading out.
pub const ACTIVITY_LEASE_SECS: f32 = 20.0;

/// Fade-out duration after the activity lease expires.
pub const IDLE_FADE_SECS: f32 = 0.18;

/// Total duration of a concentric click ripple animation.
pub const CLICK_RIPPLE_DURATION_SECS: f32 = 0.42;

/// Number of consecutive `Uncertain` occlusion probes tolerated before hiding.
pub const UNCERTAIN_OCCLUSION_GRACE_TICKS: u32 = 3;

/// Default resting cursor heading (pointing up-left in screen coordinates where +Y is down).
pub const BASE_HEADING_RAD: f32 = -3.0 * FRAC_PI_4;

const START_HANDLE: f32 = 0.3;
const END_HANDLE: f32 = 0.3;
const ARC_SIZE: f32 = 0.25;
const SPEED_PEAK_PT_PER_SEC: f32 = 900.0;
const SPEED_START_PT_PER_SEC: f32 = 300.0;
const SPEED_END_PT_PER_SEC: f32 = 200.0;
const SPEED_PEAK_FRAC: f32 = 0.35;

const SPRING_K: f32 = 0.72 * 400.0;
const SPRING_C: f32 = 0.72 * 20.0;
const SPRING_SUBSTEPS: usize = 4;
const SPRING_SETTLE_ERR_PT: f32 = 0.3;
const SPRING_SETTLE_VEL_PT_PER_SEC: f32 = 2.0;

const MIN_VISIBLE_ALPHA: f32 = 0.004;
const MAX_TICK_DT_SECS: f32 = 0.05;
const BEZIER_LUT_SEGMENTS: usize = 64;
const GLIDE_SUBSTEPS: usize = 4;
const SEED_DIAG_FACTOR: f32 = 0.707;
const MIN_GLIDE_DISTANCE_PT: f32 = 0.5;
const DARKEN_ACCENT_FACTOR: f32 = 0.55;
const CURSOR_STROKE_RGB: [u8; 3] = [0xFF, 0xFF, 0xFF];

/// Derived RGB color triplet for a ghost cursor session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorColorSet {
    pub fill: [u8; 3],
    pub accent_dark: [u8; 3],
    pub stroke: [u8; 3],
}

/// Derives deterministic cursor colors for a session key.
///
/// Empty keys, `"default"`, or `multi_session_palette == false` resolve to [`DEFAULT_CURSOR_FILL`].
#[must_use]
pub fn derive_session_colors(session_key: &str, multi_session_palette: bool) -> CursorColorSet {
    let trimmed = session_key.trim();
    let fill = if !multi_session_palette
        || trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("default")
    {
        DEFAULT_CURSOR_FILL
    } else {
        SESSION_PALETTE[session_palette_index(trimmed)]
    };

    CursorColorSet {
        fill,
        accent_dark: darken_hsl(fill, DARKEN_ACCENT_FACTOR),
        stroke: CURSOR_STROKE_RGB,
    }
}

/// Maps a non-empty session key to an index in [`SESSION_PALETTE`].
///
/// Precedence:
/// 1. Bare numeric key or trailing numeric segment after `-`, `_`, or `.`: `(n.saturating_sub(1)) % 11`.
/// 2. Single ASCII letter: `(lower - b'a') % 11`.
/// 3. 32-bit FNV-1a hash `% 11`.
#[must_use]
pub fn session_palette_index(key: &str) -> usize {
    let key = key.trim();
    if let Some(suffix) = key.rsplit(['-', '_', '.']).next()
        && !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_digit())
        && let Ok(n) = suffix.parse::<u128>()
    {
        return (n.saturating_sub(1) % (SESSION_PALETTE.len() as u128)) as usize;
    }

    if key.len() == 1 && key.as_bytes()[0].is_ascii_alphabetic() {
        let lower = key.as_bytes()[0].to_ascii_lowercase();
        return usize::from(lower - b'a') % SESSION_PALETTE.len();
    }

    let mut hash: u32 = 0x811c_9dc5;
    for &byte in key.as_bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    (hash as usize) % SESSION_PALETTE.len()
}

/// Scales the HSL lightness component of an RGB color by `factor` (clamped to `0.0..=1.0`).
#[must_use]
pub fn darken_hsl(rgb: [u8; 3], factor: f32) -> [u8; 3] {
    let r = f32::from(rgb[0]) / 255.0;
    let g = f32::from(rgb[1]) / 255.0;
    let b = f32::from(rgb[2]) / 255.0;

    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = 0.5 * (max + min);
    let d = max - min;

    let (h, s) = if d <= 1e-6 {
        (0.0, 0.0)
    } else {
        let s = if l > 0.5 {
            d / (2.0 - max - min)
        } else {
            d / (max + min)
        };
        let mut h = if (max - r).abs() <= 1e-6 {
            (g - b) / d + if g < b { 6.0 } else { 0.0 }
        } else if (max - g).abs() <= 1e-6 {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        h /= 6.0;
        (h, s)
    };

    let factor = if factor.is_finite() {
        factor.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let l2 = (l * factor).clamp(0.0, 1.0);

    let (r2, g2, b2) = if s <= 1e-6 {
        (l2, l2, l2)
    } else {
        let q = if l2 < 0.5 {
            l2 * (1.0 + s)
        } else {
            l2 + s - l2 * s
        };
        let p = 2.0 * l2 - q;
        (
            hue_to_rgb(p, q, h + 1.0 / 3.0),
            hue_to_rgb(p, q, h),
            hue_to_rgb(p, q, h - 1.0 / 3.0),
        )
    };

    [
        (r2 * 255.0).round().clamp(0.0, 255.0) as u8,
        (g2 * 255.0).round().clamp(0.0, 255.0) as u8,
        (b2 * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

fn hue_to_rgb(p: f32, q: f32, mut t: f32) -> f32 {
    if t < 0.0 {
        t += 1.0;
    }
    if t > 1.0 {
        t -= 1.0;
    }
    if t < 1.0 / 6.0 {
        return p + (q - p) * 6.0 * t;
    }
    if t < 0.5 {
        return q;
    }
    if t < 2.0 / 3.0 {
        return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
    }
    p
}

/// Sanitizes an action title for display in the floating cursor badge.
///
/// Collapses whitespace into single ASCII spaces, strips non-whitespace control characters,
/// returns `None` when empty, and truncates strings exceeding [`BADGE_MAX_CHARS`] to
/// `BADGE_MAX_CHARS - 1` scalar characters followed by `'…'`.
#[must_use]
pub fn sanitize_badge_title(raw: &str) -> Option<String> {
    let mut cleaned = String::with_capacity(raw.len());
    let mut pending_space = false;

    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !cleaned.is_empty() {
                pending_space = true;
            }
        } else if !ch.is_control() {
            if pending_space {
                cleaned.push(' ');
                pending_space = false;
            }
            cleaned.push(ch);
        }
    }

    if cleaned.is_empty() {
        return None;
    }

    if cleaned.chars().count() <= BADGE_MAX_CHARS {
        return Some(cleaned);
    }

    let mut truncated: String = cleaned.chars().take(BADGE_MAX_CHARS - 1).collect();
    truncated.push('…');
    Some(truncated)
}

/// Result of probing whether the target window beneath the ghost cursor is visible to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcclusionProbe {
    Visible,
    Occluded,
    Uncertain,
}

/// Active concentric click ripple anchored to a screen coordinate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClickRipple {
    pub x: f32,
    pub y: f32,
    pub elapsed: f32,
}

impl ClickRipple {
    /// Returns normalized animation progress in `0.0..=1.0`.
    #[must_use]
    pub fn progress(&self) -> f32 {
        (self.elapsed / CLICK_RIPPLE_DURATION_SECS).clamp(0.0, 1.0)
    }
}

#[derive(Debug, Clone)]
enum MotionPhase {
    Idle,
    Glide(Box<GlideState>),
    Spring(SpringState),
}

#[derive(Debug, Clone)]
struct GlideState {
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    cum_len: [f32; BEZIER_LUT_SEGMENTS + 1],
    total_len: f32,
    arc_traveled: f32,
    time_scale: f32,
    terminal_speed: f32,
}

#[derive(Debug, Clone, Copy)]
struct SpringState {
    target_x: f32,
    target_y: f32,
    vx: f32,
    vy: f32,
}

/// Stateful per-session ghost cursor controller (kinematics, ripple, occlusion, and lease).
#[derive(Debug, Clone)]
pub struct GhostCursorSession {
    pub thread_id: String,
    pub colors: CursorColorSet,
    pub placed: bool,
    pub x: f32,
    pub y: f32,
    pub heading_rad: f32,
    pub visible: bool,
    pub idle_alpha: f32,
    pub occlusion_alpha: f32,
    pub target_pid: Option<u32>,
    pub target_app: String,
    pub badge_title: Option<String>,
    pub lease_remaining: f32,
    pub ripple: Option<ClickRipple>,
    pub reduce_motion: bool,
    phase: MotionPhase,
    pending_ripple: Option<(f32, f32)>,
    uncertain_occlusion_streak: u32,
}

impl GhostCursorSession {
    /// Creates a new hidden ghost cursor session with deterministic palette colors.
    #[must_use]
    pub fn new(thread_id: String, multi_session_palette: bool, reduce_motion: bool) -> Self {
        let colors = derive_session_colors(&thread_id, multi_session_palette);
        Self {
            thread_id,
            colors,
            placed: false,
            x: 0.0,
            y: 0.0,
            heading_rad: BASE_HEADING_RAD,
            visible: false,
            idle_alpha: 0.0,
            occlusion_alpha: 1.0,
            target_pid: None,
            target_app: String::new(),
            badge_title: None,
            lease_remaining: 0.0,
            ripple: None,
            reduce_motion,
            phase: MotionPhase::Idle,
            pending_ripple: None,
            uncertain_occlusion_streak: 0,
        }
    }

    /// Returns the effective opacity combining visibility, idle fade, and occlusion state.
    #[must_use]
    pub fn effective_alpha(&self) -> f32 {
        if !self.visible {
            return 0.0;
        }
        (self.idle_alpha * self.occlusion_alpha).clamp(0.0, 1.0)
    }

    /// Returns `true` while visible and active kinematics, click ripples, or idle fade-out require ticking.
    #[must_use]
    pub fn is_animating(&self) -> bool {
        if !self.visible {
            return false;
        }
        !matches!(self.phase, MotionPhase::Idle)
            || self.ripple.is_some()
            || (self.lease_remaining <= 0.0 && self.idle_alpha > MIN_VISIBLE_ALPHA)
    }

    /// Moves the ghost cursor toward `(tx, ty)`, refreshing visibility and activity lease.
    ///
    /// Uses `placed` rather than negative-coordinate sentinels so multi-monitor displays with
    /// negative coordinates behave identically to primary monitors.
    pub fn move_to(&mut self, tx: f32, ty: f32, action_title: Option<&str>) {
        if !tx.is_finite() || !ty.is_finite() {
            return;
        }

        if let Some(title) = action_title {
            self.badge_title = sanitize_badge_title(title);
        }

        self.lease_remaining = ACTIVITY_LEASE_SECS;
        self.visible = true;
        self.idle_alpha = 1.0;

        if self.reduce_motion {
            self.x = tx;
            self.y = ty;
            self.heading_rad = BASE_HEADING_RAD;
            self.placed = true;
            self.phase = MotionPhase::Idle;
            return;
        }

        let (start_x, start_y) = if !self.placed {
            let sx = tx - SEED_OFFSET_PT * SEED_DIAG_FACTOR;
            let sy = ty - SEED_OFFSET_PT * SEED_DIAG_FACTOR;
            self.x = sx;
            self.y = sy;
            self.placed = true;
            (sx, sy)
        } else {
            (self.x, self.y)
        };

        let dx = tx - start_x;
        let dy = ty - start_y;
        let chord = dx.hypot(dy);
        if chord < MIN_GLIDE_DISTANCE_PT {
            self.x = tx;
            self.y = ty;
            self.heading_rad = BASE_HEADING_RAD;
            self.phase = MotionPhase::Idle;
            return;
        }

        let glide = GlideState::new((start_x, start_y), (tx, ty), chord);
        let (tan_x, tan_y) = glide.derivative(0.0);
        if tan_x * tan_x + tan_y * tan_y > 1e-6 {
            self.heading_rad = tan_y.atan2(tan_x);
        }
        self.phase = MotionPhase::Glide(Box::new(glide));
    }

    /// Moves toward `(tx, ty)` and emits (or defers, while occluded) a concentric click ripple.
    pub fn trigger_click(&mut self, tx: f32, ty: f32, action_title: Option<&str>) {
        self.move_to(tx, ty, action_title);
        if !tx.is_finite() || !ty.is_finite() {
            return;
        }

        if self.occlusion_alpha > MIN_VISIBLE_ALPHA {
            self.ripple = Some(ClickRipple {
                x: tx,
                y: ty,
                elapsed: 0.0,
            });
            self.pending_ripple = None;
        } else {
            self.pending_ripple = Some((tx, ty));
        }
    }

    /// Immediately hides the cursor on turn end, cancelling active animations and ripples.
    pub fn hide_immediately(&mut self) {
        self.visible = false;
        self.idle_alpha = 0.0;
        self.occlusion_alpha = 1.0;
        self.heading_rad = BASE_HEADING_RAD;
        self.ripple = None;
        self.pending_ripple = None;
        self.target_pid = None;
        self.badge_title = None;
        self.lease_remaining = 0.0;
        self.uncertain_occlusion_streak = 0;
        self.phase = MotionPhase::Idle;
    }

    /// Applies an occlusion probe result from the host window-stack check.
    pub fn apply_occlusion_probe(&mut self, probe: OcclusionProbe) {
        match probe {
            OcclusionProbe::Visible => {
                self.uncertain_occlusion_streak = 0;
                self.occlusion_alpha = 1.0;
                if let Some((rx, ry)) = self.pending_ripple.take() {
                    self.ripple = Some(ClickRipple {
                        x: rx,
                        y: ry,
                        elapsed: 0.0,
                    });
                }
            }
            OcclusionProbe::Occluded => {
                self.uncertain_occlusion_streak = 0;
                self.occlusion_alpha = 0.0;
                self.ripple = None;
                self.pending_ripple = None;
            }
            OcclusionProbe::Uncertain => {
                self.uncertain_occlusion_streak = self.uncertain_occlusion_streak.saturating_add(1);
                if self.uncertain_occlusion_streak >= UNCERTAIN_OCCLUSION_GRACE_TICKS {
                    self.occlusion_alpha = 0.0;
                }
            }
        }
    }

    /// Advances kinematics, click ripple progress, and lease/idle fade-out by `dt_secs`.
    pub fn tick(&mut self, dt_secs: f32) {
        if !self.visible {
            return;
        }
        let dt = if dt_secs.is_finite() {
            dt_secs.clamp(0.0, MAX_TICK_DT_SECS)
        } else {
            0.0
        };
        if dt <= 0.0 {
            return;
        }

        self.advance_motion(dt);

        if let Some(ripple) = &mut self.ripple {
            ripple.elapsed += dt;
            if ripple.elapsed >= CLICK_RIPPLE_DURATION_SECS {
                self.ripple = None;
            }
        }

        if self.lease_remaining > 0.0 {
            if dt <= self.lease_remaining {
                self.lease_remaining -= dt;
            } else {
                let overflow = dt - self.lease_remaining;
                self.lease_remaining = 0.0;
                self.idle_alpha = (self.idle_alpha - overflow / IDLE_FADE_SECS).max(0.0);
            }
        } else {
            self.idle_alpha = (self.idle_alpha - dt / IDLE_FADE_SECS).max(0.0);
        }

        if self.lease_remaining <= 0.0 && self.idle_alpha <= MIN_VISIBLE_ALPHA {
            self.idle_alpha = 0.0;
            self.visible = false;
            self.heading_rad = BASE_HEADING_RAD;
            self.phase = MotionPhase::Idle;
            self.ripple = None;
            self.pending_ripple = None;
        }
    }

    fn advance_motion(&mut self, dt: f32) {
        let mut remaining_dt = dt;

        if let MotionPhase::Glide(glide) = &mut self.phase {
            let sub_dt = remaining_dt / (GLIDE_SUBSTEPS as f32);
            let mut arrived_substep: Option<usize> = None;

            for step in 0..GLIDE_SUBSTEPS {
                let u = (glide.arc_traveled / glide.total_len).clamp(0.0, 1.0);
                let v0 = speed_envelope(u) * glide.time_scale;
                let s_mid = (glide.arc_traveled + 0.5 * v0 * sub_dt).min(glide.total_len);
                let u_mid = (s_mid / glide.total_len).clamp(0.0, 1.0);
                let v_mid = speed_envelope(u_mid) * glide.time_scale;
                let ds = v_mid * sub_dt;

                if glide.arc_traveled + ds >= glide.total_len {
                    let needed = (glide.total_len - glide.arc_traveled).max(0.0);
                    let used_dt = if v_mid > 1e-6 {
                        (needed / v_mid).min(sub_dt)
                    } else {
                        0.0
                    };
                    glide.arc_traveled = glide.total_len;
                    let completed_dt = (step as f32) * sub_dt + used_dt;
                    remaining_dt = (remaining_dt - completed_dt).max(0.0);
                    arrived_substep = Some(step);
                    break;
                }
                glide.arc_traveled += ds;
            }

            if arrived_substep.is_some() {
                let target = glide.p3;
                let (end_dx, end_dy) = glide.derivative(1.0);
                let end_norm = end_dx.hypot(end_dy);
                let (ux, uy) = if end_norm > 1e-6 {
                    (end_dx / end_norm, end_dy / end_norm)
                } else {
                    let cdx = glide.p3.0 - glide.p0.0;
                    let cdy = glide.p3.1 - glide.p0.1;
                    let cn = cdx.hypot(cdy).max(1e-6);
                    (cdx / cn, cdy / cn)
                };

                self.x = target.0;
                self.y = target.1;
                self.heading_rad = BASE_HEADING_RAD;

                let spring = SpringState {
                    target_x: target.0,
                    target_y: target.1,
                    vx: ux * glide.terminal_speed,
                    vy: uy * glide.terminal_speed,
                };
                self.phase = MotionPhase::Spring(spring);
            } else {
                let t = glide.t_for_arc_len(glide.arc_traveled);
                let (px, py) = glide.position(t);
                let (dx, dy) = glide.derivative(t);
                self.x = px;
                self.y = py;
                if dx * dx + dy * dy > 1e-6 {
                    self.heading_rad = dy.atan2(dx);
                }
                return;
            }
        }

        if let MotionPhase::Spring(spring) = &mut self.phase
            && remaining_dt > 0.0
        {
            let sub_dt = remaining_dt / (SPRING_SUBSTEPS as f32);
            for _ in 0..SPRING_SUBSTEPS {
                let ex = self.x - spring.target_x;
                let ey = self.y - spring.target_y;
                let ax = -SPRING_K * ex - SPRING_C * spring.vx;
                let ay = -SPRING_K * ey - SPRING_C * spring.vy;
                spring.vx += ax * sub_dt;
                spring.vy += ay * sub_dt;
                self.x += spring.vx * sub_dt;
                self.y += spring.vy * sub_dt;
            }

            let err = (self.x - spring.target_x).hypot(self.y - spring.target_y);
            let vel = spring.vx.hypot(spring.vy);
            if err < SPRING_SETTLE_ERR_PT && vel < SPRING_SETTLE_VEL_PT_PER_SEC {
                self.x = spring.target_x;
                self.y = spring.target_y;
                self.heading_rad = BASE_HEADING_RAD;
                self.phase = MotionPhase::Idle;
            }
        }
    }
}

impl GlideState {
    fn new(p0: (f32, f32), p3: (f32, f32), chord: f32) -> Self {
        let dx = p3.0 - p0.0;
        let dy = p3.1 - p0.1;
        let ux = dx / chord;
        let uy = dy / chord;
        // Normal perpendicular to chord; orient gently upward in screen coordinates (+Y down).
        let nx = -uy;
        let ny = ux;
        let arc_sign = if dx >= 0.0 { -1.0 } else { 1.0 };
        let arc = arc_sign * ARC_SIZE * chord;

        let p1 = (
            p0.0 + START_HANDLE * dx + arc * nx,
            p0.1 + START_HANDLE * dy + arc * ny,
        );
        let p2 = (
            p3.0 - END_HANDLE * dx + arc * nx,
            p3.1 - END_HANDLE * dy + arc * ny,
        );

        let mut cum_len = [0.0_f32; BEZIER_LUT_SEGMENTS + 1];
        let mut running = 0.0_f32;
        let mut prev_pt = p0;
        for (i, slot) in cum_len.iter_mut().enumerate().skip(1) {
            let t = (i as f32) / (BEZIER_LUT_SEGMENTS as f32);
            let pt = eval_cubic(p0, p1, p2, p3, t);
            running += (pt.0 - prev_pt.0).hypot(pt.1 - prev_pt.1);
            *slot = running;
            prev_pt = pt;
        }

        let total_len = running.max(1e-3);
        let mut natural_s = 0.0_f32;
        for i in 0..BEZIER_LUT_SEGMENTS {
            let s0 = cum_len[i];
            let s1 = cum_len[i + 1];
            let ds = s1 - s0;
            if ds > 0.0 {
                let u_mid = (0.5 * (s0 + s1) / total_len).clamp(0.0, 1.0);
                natural_s += ds / speed_envelope(u_mid);
            }
        }

        let time_scale = (natural_s / MAX_GLIDE_SECS).max(1.0);
        let terminal_speed = SPEED_END_PT_PER_SEC * (chord / 40.0).min(1.0);

        Self {
            p0,
            p1,
            p2,
            p3,
            cum_len,
            total_len,
            arc_traveled: 0.0,
            time_scale,
            terminal_speed,
        }
    }

    fn position(&self, t: f32) -> (f32, f32) {
        eval_cubic(self.p0, self.p1, self.p2, self.p3, t)
    }

    fn derivative(&self, t: f32) -> (f32, f32) {
        let u = 1.0 - t;
        let a = 3.0 * u * u;
        let b = 6.0 * u * t;
        let c = 3.0 * t * t;
        let dx =
            a * (self.p1.0 - self.p0.0) + b * (self.p2.0 - self.p1.0) + c * (self.p3.0 - self.p2.0);
        let dy =
            a * (self.p1.1 - self.p0.1) + b * (self.p2.1 - self.p1.1) + c * (self.p3.1 - self.p2.1);
        (dx, dy)
    }

    fn t_for_arc_len(&self, target_s: f32) -> f32 {
        let clamped = target_s.clamp(0.0, self.total_len);
        let mut lo = 0usize;
        let mut hi = BEZIER_LUT_SEGMENTS;
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            if self.cum_len[mid] <= clamped {
                lo = mid;
            } else {
                hi = mid;
            }
        }

        let seg_start = self.cum_len[lo];
        let seg_end = self.cum_len[hi];
        let seg_len = seg_end - seg_start;
        let frac = if seg_len > 1e-6 {
            ((clamped - seg_start) / seg_len).clamp(0.0, 1.0)
        } else {
            0.0
        };
        ((lo as f32) + frac) / (BEZIER_LUT_SEGMENTS as f32)
    }
}

fn eval_cubic(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    t: f32,
) -> (f32, f32) {
    let u = 1.0 - t;
    let uu = u * u;
    let tt = t * t;
    let uuu = uu * u;
    let ttt = tt * t;
    let x = uuu * p0.0 + 3.0 * uu * t * p1.0 + 3.0 * u * tt * p2.0 + ttt * p3.0;
    let y = uuu * p0.1 + 3.0 * uu * t * p1.1 + 3.0 * u * tt * p2.1 + ttt * p3.1;
    (x, y)
}

/// Smooth speed envelope ramping from `300 pt/s` up to `900 pt/s` peak and down to `200 pt/s`.
fn speed_envelope(u: f32) -> f32 {
    let u = u.clamp(0.0, 1.0);
    if u <= SPEED_PEAK_FRAC {
        let w = u / SPEED_PEAK_FRAC;
        let ease = 0.5 - 0.5 * (PI * w).cos();
        SPEED_START_PT_PER_SEC + (SPEED_PEAK_PT_PER_SEC - SPEED_START_PT_PER_SEC) * ease
    } else {
        let w = (u - SPEED_PEAK_FRAC) / (1.0 - SPEED_PEAK_FRAC);
        let ease = 0.5 - 0.5 * (PI * w).cos();
        SPEED_PEAK_PT_PER_SEC + (SPEED_END_PT_PER_SEC - SPEED_PEAK_PT_PER_SEC) * ease
    }
}

/// Rasterizes the 42pt-scaled ghost cursor silhouette, 8 concentric session-colored glow layers,
/// crisp white outline, session-colored fill, and optional concentric click ripple into a
/// straight RGBA8 pixel buffer of size `width * height * 4`.
///
/// The pointer tip is anchored strictly at `(tip_x, tip_y)` and rotated by
/// `heading_rad - BASE_HEADING_RAD`; any active click ripple is centered strictly on `(tip_x, tip_y)`.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn rasterize_cursor_rgba(
    width: u32,
    height: u32,
    tip_x: f32,
    tip_y: f32,
    heading_rad: f32,
    colors: CursorColorSet,
    alpha: f32,
    ripple_progress: Option<f32>,
) -> Vec<u8> {
    let buf_len = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    let mut out = vec![0u8; buf_len];

    if width == 0
        || height == 0
        || !tip_x.is_finite()
        || !tip_y.is_finite()
        || !heading_rad.is_finite()
        || !alpha.is_finite()
        || alpha <= MIN_VISIBLE_ALPHA
    {
        return out;
    }

    let master_alpha = alpha.clamp(0.0, 1.0);
    let scale = CURSOR_DISPLAY_FOOTPRINT_PT / 42.0;

    // 4-vertex sleek concave dart in local coordinates with tip strictly at (0, 0) and tail
    // trailing along +45 deg (opposite BASE_HEADING_RAD = -135 deg).
    let dart_len = 24.36 * scale;
    let notch_len = 17.64 * scale;
    let wing_half = 9.66 * scale;
    let diag = std::f32::consts::FRAC_1_SQRT_2;
    let local_verts = [
        (0.0_f32, 0.0_f32),
        (
            dart_len * diag + wing_half * diag,
            dart_len * diag - wing_half * diag,
        ),
        (notch_len * diag, notch_len * diag),
        (
            dart_len * diag - wing_half * diag,
            dart_len * diag + wing_half * diag,
        ),
    ];

    let rot = heading_rad - BASE_HEADING_RAD;
    let (sin_r, cos_r) = rot.sin_cos();
    let mut world_verts = [(0.0_f32, 0.0_f32); 4];
    let mut min_x = tip_x;
    let mut max_x = tip_x;
    let mut min_y = tip_y;
    let mut max_y = tip_y;
    for (dst, (lx, ly)) in world_verts.iter_mut().zip(local_verts) {
        let wx = tip_x + lx * cos_r - ly * sin_r;
        let wy = tip_y + lx * sin_r + ly * cos_r;
        *dst = (wx, wy);
        min_x = min_x.min(wx);
        max_x = max_x.max(wx);
        min_y = min_y.min(wy);
        max_y = max_y.max(wy);
    }

    let stroke_w = 1.8 * scale;
    let max_glow_spread = 9.0 * scale;
    let glow_pad = stroke_w + max_glow_spread + 2.0;
    min_x -= glow_pad;
    max_x += glow_pad;
    min_y -= glow_pad;
    max_y += glow_pad;

    let ripple = ripple_progress.and_then(|p| {
        if p.is_finite() && (0.0..1.0).contains(&p) {
            let ease = 1.0 - (1.0 - p).powi(3);
            let fade = (1.0 - p).powf(1.4);
            let outer_radius = (4.0 + ease * 24.0) * scale;
            let outer_half_w = (2.2 - 0.8 * p) * scale;
            let inner_radius = (2.0 + ease * 15.0) * scale;
            let inner_half_w = 1.1 * scale;
            let max_r = outer_radius + outer_half_w + 2.0;
            min_x = min_x.min(tip_x - max_r);
            max_x = max_x.max(tip_x + max_r);
            min_y = min_y.min(tip_y - max_r);
            max_y = max_y.max(tip_y + max_r);
            Some((outer_radius, outer_half_w, inner_radius, inner_half_w, fade))
        } else {
            None
        }
    });

    let x0 = min_x.floor().clamp(0.0, width as f32) as u32;
    let x1 = max_x.ceil().clamp(0.0, width as f32) as u32;
    let y0 = min_y.floor().clamp(0.0, height as f32) as u32;
    let y1 = max_y.ceil().clamp(0.0, height as f32) as u32;
    if x0 >= x1 || y0 >= y1 {
        return out;
    }

    let fill_rgb = rgb_to_f32(colors.fill);
    let accent_dark_rgb = rgb_to_f32(colors.accent_dark);
    let stroke_rgb = rgb_to_f32(colors.stroke);

    // Precompute the 8 concentric glow layer radii and opacity weights.
    let mut glow_layers = [(0.0_f32, 0.0_f32); 8];
    for (idx, layer) in glow_layers.iter_mut().enumerate() {
        let frac = ((idx as f32) + 1.0) / 8.0;
        let radius = stroke_w + frac * max_glow_spread;
        let layer_alpha = 0.085 * (1.0 - frac * 0.85).powi(2);
        *layer = (radius, layer_alpha);
    }

    let w_usize = width as usize;
    for py in y0..y1 {
        let cy = (py as f32) + 0.5;
        let row_offset = (py as usize) * w_usize * 4;
        for px in x0..x1 {
            let cx = (px as f32) + 0.5;
            let mut acc_r = 0.0_f32;
            let mut acc_g = 0.0_f32;
            let mut acc_b = 0.0_f32;
            let mut acc_a = 0.0_f32;

            // 1. Concentric click ripple centered strictly on (tip_x, tip_y) using accent_dark
            // so pastel session fills remain clearly legible on light backgrounds.
            if let Some((outer_r, outer_hw, inner_r, inner_hw, fade)) = ripple {
                let dist_tip = (cx - tip_x).hypot(cy - tip_y);
                let outer_cov =
                    smoothstep(outer_hw + 0.75, outer_hw - 0.75, (dist_tip - outer_r).abs());
                let outer_a = 0.78 * fade * outer_cov;
                if outer_a > 1e-5 {
                    blend_over(
                        &mut acc_r,
                        &mut acc_g,
                        &mut acc_b,
                        &mut acc_a,
                        accent_dark_rgb,
                        outer_a,
                    );
                }

                let inner_cov =
                    smoothstep(inner_hw + 0.75, inner_hw - 0.75, (dist_tip - inner_r).abs());
                let inner_a = 0.42 * fade * inner_cov;
                if inner_a > 1e-5 {
                    blend_over(
                        &mut acc_r,
                        &mut acc_g,
                        &mut acc_b,
                        &mut acc_a,
                        accent_dark_rgb,
                        inner_a,
                    );
                }
            }

            // 2. Signed distance to rotated pointer dart silhouette.
            let d = sd_polygon(cx, cy, &world_verts);

            // 3. Eight concentric soft session-colored glow layers (outermost to innermost).
            if d <= stroke_w + max_glow_spread + 1.0 {
                for &(radius, layer_alpha) in glow_layers.iter().rev() {
                    let cov = smoothstep(radius + 0.75, radius - 0.75, d);
                    let a = layer_alpha * cov;
                    if a > 1e-5 {
                        blend_over(&mut acc_r, &mut acc_g, &mut acc_b, &mut acc_a, fill_rgb, a);
                    }
                }
            }

            // 4. Crisp white outline.
            if d <= stroke_w + 0.75 {
                let stroke_cov = smoothstep(stroke_w + 0.5, stroke_w - 0.5, d);
                if stroke_cov > 1e-5 {
                    blend_over(
                        &mut acc_r, &mut acc_g, &mut acc_b, &mut acc_a, stroke_rgb, stroke_cov,
                    );
                }
            }

            // 5. Session-colored fill.
            if d <= 0.75 {
                let fill_cov = smoothstep(0.5, -0.5, d);
                if fill_cov > 1e-5 {
                    blend_over(
                        &mut acc_r, &mut acc_g, &mut acc_b, &mut acc_a, fill_rgb, fill_cov,
                    );
                }
            }

            let final_a = (acc_a * master_alpha).clamp(0.0, 1.0);
            if acc_a > 1e-6 && final_a > 1e-5 {
                let off = row_offset + (px as usize) * 4;
                out[off] = to_u8(acc_r / acc_a);
                out[off + 1] = to_u8(acc_g / acc_a);
                out[off + 2] = to_u8(acc_b / acc_a);
                out[off + 3] = to_u8(final_a);
            }
        }
    }

    out
}

fn rgb_to_f32(rgb: [u8; 3]) -> [f32; 3] {
    [
        f32::from(rgb[0]) / 255.0,
        f32::from(rgb[1]) / 255.0,
        f32::from(rgb[2]) / 255.0,
    ]
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Premultiplied Porter-Duff source-over composite.
fn blend_over(
    dst_r: &mut f32,
    dst_g: &mut f32,
    dst_b: &mut f32,
    dst_a: &mut f32,
    src_rgb: [f32; 3],
    src_a: f32,
) {
    let inv = 1.0 - src_a;
    *dst_r = src_rgb[0] * src_a + *dst_r * inv;
    *dst_g = src_rgb[1] * src_a + *dst_g * inv;
    *dst_b = src_rgb[2] * src_a + *dst_b * inv;
    *dst_a = src_a + *dst_a * inv;
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Exact signed distance to a simple 2D polygon (negative inside, positive outside).
fn sd_polygon(px: f32, py: f32, verts: &[(f32, f32)]) -> f32 {
    let n = verts.len();
    let mut min_d2 = f32::INFINITY;
    let mut inside = false;

    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = verts[i];
        let (xj, yj) = verts[j];

        let ex = xi - xj;
        let ey = yi - yj;
        let wx = px - xj;
        let wy = py - yj;
        let denom = ex * ex + ey * ey;
        let t = if denom > 1e-12 {
            ((wx * ex + wy * ey) / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bx = wx - ex * t;
        let by = wy - ey * t;
        let d2 = bx * bx + by * by;
        if d2 < min_d2 {
            min_d2 = d2;
        }

        if (yi > py) != (yj > py) {
            let x_intersect = xj + (py - yj) * (xi - xj) / (yi - yj);
            if px < x_intersect {
                inside = !inside;
            }
        }

        j = i;
    }

    let dist = min_d2.sqrt();
    if inside { -dist } else { dist }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_derivation_handles_default_numeric_alpha_hash_and_darken() {
        // Default / disabled multi-session palette
        assert_eq!(derive_session_colors("", true).fill, DEFAULT_CURSOR_FILL);
        assert_eq!(
            derive_session_colors("default", true).fill,
            DEFAULT_CURSOR_FILL
        );
        assert_eq!(
            derive_session_colors("session-2", false).fill,
            DEFAULT_CURSOR_FILL
        );
        assert_eq!(
            derive_session_colors("session-2", true).stroke,
            [0xFF, 0xFF, 0xFF]
        );

        // Bare numeric keys and trailing numeric segment after '-', '_', '.'
        assert_eq!(session_palette_index("1"), 0);
        assert_eq!(session_palette_index("2"), 1);
        assert_eq!(session_palette_index("11"), 10);
        assert_eq!(session_palette_index("0"), 0);
        assert_eq!(session_palette_index("session-1"), 0);
        assert_eq!(session_palette_index("worker_2"), 1);
        assert_eq!(session_palette_index("agent.11"), 10);
        assert_eq!(session_palette_index("agent-12"), 0);
        assert_eq!(session_palette_index("agent-0"), 0);

        // Single ASCII letter (case-insensitive)
        assert_eq!(session_palette_index("a"), 0);
        assert_eq!(session_palette_index("B"), 1);
        assert_eq!(session_palette_index("k"), 10);
        assert_eq!(session_palette_index("l"), 0);

        // Deterministic FNV-1a hash fallback
        let h1 = session_palette_index("workspace-alpha");
        let h2 = session_palette_index("workspace-alpha");
        assert_eq!(h1, h2);
        assert!(h1 < SESSION_PALETTE.len());

        // All 11 palette colors are reachable and darken_hsl lowers luminance cleanly.
        for (idx, expected) in SESSION_PALETTE.iter().enumerate() {
            let key = format!("session-{}", idx + 1);
            let set = derive_session_colors(&key, true);
            assert_eq!(set.fill, *expected);
            assert_eq!(set.accent_dark, darken_hsl(*expected, 0.55));
            let orig_luma =
                u32::from(set.fill[0]) + u32::from(set.fill[1]) + u32::from(set.fill[2]);
            let dark_luma = u32::from(set.accent_dark[0])
                + u32::from(set.accent_dark[1])
                + u32::from(set.accent_dark[2]);
            assert!(
                dark_luma < orig_luma,
                "accent_dark {:?} should be darker than fill {:?}",
                set.accent_dark,
                set.fill
            );
        }

        // Neutral / roundtrip checks for darken_hsl
        assert_eq!(darken_hsl([0, 0, 0], 0.55), [0, 0, 0]);
        assert_eq!(darken_hsl([255, 255, 255], 0.55), [140, 140, 140]);
        assert_eq!(darken_hsl(DEFAULT_CURSOR_FILL, 1.0), DEFAULT_CURSOR_FILL);
    }

    #[test]
    fn long_cross_screen_glide_from_negative_coords_completes_within_1_6s() {
        let mut session = GhostCursorSession::new("session-1".into(), true, false);
        assert!(!session.placed);

        // First placement on a secondary monitor with negative coordinates must seed diagonally
        // rather than treating negative coordinates as an uninitialized sentinel.
        session.move_to(-1440.0, -300.0, Some("Focus left display"));
        assert!(session.placed);
        assert!(session.visible);
        assert!((session.x - (-1440.0 - SEED_OFFSET_PT * SEED_DIAG_FACTOR)).abs() < 1e-3);
        assert!((session.y - (-300.0 - SEED_OFFSET_PT * SEED_DIAG_FACTOR)).abs() < 1e-3);

        // Settle at negative coordinate first.
        let mut elapsed = 0.0_f32;
        while session.is_animating() && elapsed < 2.0 {
            session.tick(1.0 / 60.0);
            elapsed += 1.0 / 60.0;
        }
        assert!(!session.is_animating());
        assert!((session.x - (-1440.0)).abs() < 1e-2);
        assert!((session.y - (-300.0)).abs() < 1e-2);

        // Now perform a massive ~4362pt cross-screen glide from (-1440, -300) to (2560, 1440).
        session.move_to(2560.0, 1440.0, Some("Click far right"));
        assert!(session.is_animating());

        let mut glide_elapsed = 0.0_f32;
        let dt = 1.0 / 60.0;
        while session.is_animating() && glide_elapsed < 2.5 {
            session.tick(dt);
            glide_elapsed += dt;
        }

        assert!(
            !session.is_animating(),
            "cursor should settle completely within 1.6s, elapsed={glide_elapsed:.3}s"
        );
        assert!(
            glide_elapsed <= 1.6,
            "cross-screen glide + spring settle took {glide_elapsed:.3}s (> 1.6s)"
        );
        assert!((session.x - 2560.0).abs() < 1e-2);
        assert!((session.y - 1440.0).abs() < 1e-2);
        assert_eq!(session.heading_rad, BASE_HEADING_RAD);
    }

    #[test]
    fn heading_resets_to_base_on_settle_reduce_motion_short_move_and_hide() {
        // 1. Glide tilts heading along path tangent in flight, then resets to BASE_HEADING_RAD on settle.
        let mut session = GhostCursorSession::new("session-1".into(), true, false);
        session.move_to(100.0, 100.0, None);
        session.tick(0.016);
        assert_ne!(
            session.heading_rad, BASE_HEADING_RAD,
            "heading should follow Bezier tangent while gliding"
        );
        for _ in 0..120 {
            if !session.is_animating() {
                break;
            }
            session.tick(1.0 / 60.0);
        }
        assert!(!session.is_animating());
        assert_eq!(session.heading_rad, BASE_HEADING_RAD);

        // 2. Sub-threshold short move resets a non-default heading to BASE_HEADING_RAD.
        session.heading_rad = 0.25;
        session.move_to(100.1, 100.1, None);
        assert_eq!(session.heading_rad, BASE_HEADING_RAD);
        assert!(!session.is_animating());

        // 3. hide_immediately resets mid-glide heading back to BASE_HEADING_RAD.
        session.move_to(800.0, 100.0, None);
        session.tick(0.016);
        assert_ne!(session.heading_rad, BASE_HEADING_RAD);
        session.hide_immediately();
        assert_eq!(session.heading_rad, BASE_HEADING_RAD);
        assert!(!session.is_animating());

        // 4. reduce_motion instant move always rests at BASE_HEADING_RAD.
        let mut reduced = GhostCursorSession::new("session-2".into(), true, true);
        reduced.heading_rad = 0.75;
        reduced.move_to(500.0, 300.0, None);
        assert_eq!(reduced.heading_rad, BASE_HEADING_RAD);
        assert!(!reduced.is_animating());
    }

    #[test]
    fn hidden_cursor_does_not_animate_and_lease_expiry_clears_motion_phase() {
        let mut session = GhostCursorSession::new("session-7".into(), true, false);
        session.move_to(600.0, 400.0, Some("Glide"));
        session.tick(0.016);
        assert!(session.is_animating());

        // Guard: once hidden (visible = false), is_animating() is false and tick() is a no-op.
        let frozen_pos = (session.x, session.y);
        let frozen_lease = session.lease_remaining;
        session.visible = false;
        assert!(!session.is_animating());
        session.tick(0.05);
        assert_eq!((session.x, session.y), frozen_pos);
        assert_eq!(session.lease_remaining, frozen_lease);

        // Lease expiry mid-glide must hide the cursor and clear active motion phase & heading.
        session.visible = true;
        session.lease_remaining = 0.0;
        session.idle_alpha = 0.01;
        session.tick(0.05);
        assert!(!session.visible);
        assert_eq!(session.idle_alpha, 0.0);
        assert_eq!(session.heading_rad, BASE_HEADING_RAD);
        assert!(!session.is_animating());
        // Making visible again without a new move should remain Idle (phase was cleared).
        session.visible = true;
        session.lease_remaining = ACTIVITY_LEASE_SECS;
        session.idle_alpha = 1.0;
        assert!(!session.is_animating());
    }

    #[test]
    fn reduce_motion_lands_instantly_and_lease_fades_out() {
        let mut session = GhostCursorSession::new("session-3".into(), true, true);
        session.move_to(640.0, 480.0, Some("Jump"));

        assert!(session.placed);
        assert!(session.visible);
        assert!(!session.is_animating());
        assert_eq!(session.x, 640.0);
        assert_eq!(session.y, 480.0);
        assert_eq!(session.effective_alpha(), 1.0);

        // Advance through 20s activity lease in clamped 0.05s steps.
        // Note: 400 * 0.05_f32 leaves a tiny ~1.8e-5 IEEE-754 residual, so the cursor
        // remains fully visible at the end of the lease before the 180ms fade-out begins.
        for _ in 0..400 {
            session.tick(0.05);
        }
        assert!(session.visible);
        assert!(session.lease_remaining < 1e-3);
        assert_eq!(session.idle_alpha, 1.0);

        // Advance through 180ms idle fade-out (0.20s > IDLE_FADE_SECS).
        for _ in 0..4 {
            session.tick(0.05);
        }
        assert!(!session.visible);
        assert_eq!(session.idle_alpha, 0.0);
        assert_eq!(session.effective_alpha(), 0.0);
    }

    #[test]
    fn tick_clamps_dt_and_expires_click_ripple() {
        let mut session = GhostCursorSession::new("session-6".into(), true, true);
        session.trigger_click(100.0, 100.0, Some("Tap"));
        assert!(session.ripple.is_some());
        assert!(session.is_animating());

        // Huge or invalid dt must be clamped to 0.0..=0.05.
        session.tick(f32::NAN);
        session.tick(-5.0);
        assert_eq!(session.lease_remaining, ACTIVITY_LEASE_SECS);
        session.tick(10.0);
        assert!((session.lease_remaining - (ACTIVITY_LEASE_SECS - 0.05)).abs() < 1e-5);
        assert!((session.ripple.unwrap().elapsed - 0.05).abs() < 1e-5);

        // Advance past CLICK_RIPPLE_DURATION_SECS (0.42s).
        for _ in 0..8 {
            session.tick(0.05);
        }
        assert!(session.ripple.is_none());
        assert!(!session.is_animating());
    }

    #[test]
    fn occlusion_grace_period_and_deterministic_hide_and_ripple_replay() {
        let mut session = GhostCursorSession::new("session-4".into(), true, true);
        session.move_to(200.0, 200.0, Some("Target"));

        // Uncertain probes have a 3-tick (300ms @ 100ms cadence) grace period.
        session.apply_occlusion_probe(OcclusionProbe::Uncertain);
        assert_eq!(session.occlusion_alpha, 1.0);
        session.apply_occlusion_probe(OcclusionProbe::Uncertain);
        assert_eq!(session.occlusion_alpha, 1.0);
        session.apply_occlusion_probe(OcclusionProbe::Uncertain);
        assert_eq!(session.occlusion_alpha, 0.0);
        assert_eq!(session.effective_alpha(), 0.0);

        // Click while uncertain-occluded stores a pending ripple that survives further Uncertain probes.
        session.trigger_click(210.0, 220.0, Some("Click"));
        assert!(session.ripple.is_none());
        session.apply_occlusion_probe(OcclusionProbe::Uncertain);
        assert_eq!(session.occlusion_alpha, 0.0);

        // Becoming Visible restores opacity and replays the pending ripple.
        session.apply_occlusion_probe(OcclusionProbe::Visible);
        assert_eq!(session.occlusion_alpha, 1.0);
        let ripple = session
            .ripple
            .expect("pending ripple should replay on Visible");
        assert_eq!((ripple.x, ripple.y), (210.0, 220.0));
        assert_eq!(ripple.elapsed, 0.0);

        // Deterministic Occluded hides immediately and drops both active and pending ripples.
        session.apply_occlusion_probe(OcclusionProbe::Occluded);
        assert_eq!(session.occlusion_alpha, 0.0);
        assert!(session.ripple.is_none());

        // Click while Occluded, then another Occluded drops the pending ripple too.
        session.trigger_click(215.0, 225.0, None);
        session.apply_occlusion_probe(OcclusionProbe::Occluded);
        session.apply_occlusion_probe(OcclusionProbe::Visible);
        assert_eq!(session.occlusion_alpha, 1.0);
        assert!(session.ripple.is_none());
    }

    #[test]
    fn turn_end_hides_immediately_and_clears_transient_state() {
        let mut session = GhostCursorSession::new("session-5".into(), true, false);
        session.target_pid = Some(12345);
        session.target_app = "Google Chrome".into();
        session.trigger_click(400.0, 300.0, Some("Submit form"));
        session.apply_occlusion_probe(OcclusionProbe::Uncertain);

        assert!(session.visible);
        assert!(session.is_animating());
        assert!(session.ripple.is_some());
        assert!(session.badge_title.is_some());

        session.hide_immediately();

        assert!(!session.visible);
        assert_eq!(session.idle_alpha, 0.0);
        assert_eq!(session.occlusion_alpha, 1.0);
        assert_eq!(session.effective_alpha(), 0.0);
        assert!(!session.is_animating());
        assert!(session.ripple.is_none());
        assert!(session.target_pid.is_none());
        assert!(session.badge_title.is_none());

        // Ensure pending ripple was also cleared by hide_immediately.
        session.apply_occlusion_probe(OcclusionProbe::Visible);
        assert!(session.ripple.is_none());
    }

    #[test]
    fn badge_sanitization_strips_controls_collapses_whitespace_and_truncates_cjk() {
        assert_eq!(sanitize_badge_title(""), None);
        assert_eq!(sanitize_badge_title("   \t\n\x00\x07\x1b  "), None);
        assert_eq!(
            sanitize_badge_title("  Click\x07\n\t  Submit\x00  Button  "),
            Some("Click Submit Button".into())
        );

        // Exactly 28 CJK chars: kept intact.
        let exact_28 = "点击提交按钮确认当前表单内容并保存设置到云端同步中心完成";
        assert_eq!(exact_28.chars().count(), BADGE_MAX_CHARS);
        assert_eq!(sanitize_badge_title(exact_28), Some(exact_28.into()));

        // 32 CJK chars: truncated to 27 chars + '…' (28 chars total).
        let long_cjk = "点击提交按钮确认当前表单内容并保存设置到云端同步中心完成额外字符";
        assert!(long_cjk.chars().count() > BADGE_MAX_CHARS);
        let sanitized = sanitize_badge_title(long_cjk).expect("non-empty badge");
        assert_eq!(sanitized.chars().count(), BADGE_MAX_CHARS);
        assert!(sanitized.ends_with('…'));
        assert_eq!(
            sanitized.chars().take(27).collect::<String>(),
            long_cjk.chars().take(27).collect::<String>()
        );
    }

    #[test]
    fn rasterizer_paints_tip_fill_outline_and_concentric_ripple() {
        let colors = derive_session_colors("session-5", true);
        let width = 128u32;
        let height = 128u32;
        let tip_x = 64.0_f32;
        let tip_y = 64.0_f32;

        let pixel = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
            let off = ((y as usize) * (width as usize) + (x as usize)) * 4;
            [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]
        };

        let no_ripple = rasterize_cursor_rgba(
            width,
            height,
            tip_x,
            tip_y,
            BASE_HEADING_RAD,
            colors,
            1.0,
            None,
        );
        assert_eq!(no_ripple.len(), (width as usize) * (height as usize) * 4);

        // Tip pixel is opaque.
        assert_eq!(pixel(&no_ripple, 64, 64)[3], 255);
        // Interior of dart body along +45 deg matches session fill color.
        let body_px = pixel(&no_ripple, 72, 72);
        assert_eq!(body_px[3], 255);
        assert_eq!([body_px[0], body_px[1], body_px[2]], colors.fill);
        // Crisp white outline wraps immediately outside the tip at (-1, -1) (distance ~1.41pt <= 1.8pt).
        let outline_px = pixel(&no_ripple, 63, 63);
        assert!(
            outline_px[3] > 200,
            "expected white outline at (63,63), got {outline_px:?}"
        );
        assert!(
            outline_px[0] > 230 && outline_px[1] > 230 && outline_px[2] > 230,
            "expected white stroke RGB at (63,63), got {outline_px:?}"
        );
        // Soft session-colored glow halo appears outside the white outline (~5pt away from tip).
        let glow_px = pixel(&no_ripple, 60, 60);
        assert!(
            glow_px[3] > 0 && glow_px[3] < 120,
            "expected soft semi-transparent glow at (60,60), got {glow_px:?}"
        );
        assert_eq!([glow_px[0], glow_px[1], glow_px[2]], colors.fill);
        // Far corner is completely transparent.
        assert_eq!(pixel(&no_ripple, 0, 0), [0, 0, 0, 0]);
        // At 25pt to the left of the tip (empty half-plane), no_ripple is transparent.
        assert_eq!(pixel(&no_ripple, 39, 64), [0, 0, 0, 0]);

        // Rotating heading to 0.0 rad (pointing right) keeps tip at (64,64) and swings body to -X.
        let rotated_right =
            rasterize_cursor_rgba(width, height, tip_x, tip_y, 0.0, colors, 1.0, None);
        assert_eq!(pixel(&rotated_right, 64, 64)[3], 255);
        let left_body = pixel(&rotated_right, 52, 64);
        assert_eq!(left_body[3], 255);
        assert_eq!([left_body[0], left_body[1], left_body[2]], colors.fill);
        assert_eq!(pixel(&rotated_right, 78, 64), [0, 0, 0, 0]);

        // With click ripple at progress = 0.5, the ring expands to r = 25pt symmetrically around tip
        // and uses colors.accent_dark (not pastel colors.fill) for visibility on light backgrounds.
        let pastel_colors = derive_session_colors("session-1", true); // #FFE485 Pineapple Soda
        assert_ne!(pastel_colors.accent_dark, pastel_colors.fill);
        let with_ripple = rasterize_cursor_rgba(
            width,
            height,
            tip_x,
            tip_y,
            BASE_HEADING_RAD,
            pastel_colors,
            1.0,
            Some(0.5),
        );
        let ring_left = pixel(&with_ripple, 39, 64);
        let ring_top = pixel(&with_ripple, 64, 39);
        assert!(
            ring_left[3] > 20,
            "expected visible ripple pixel at left ring edge, got {ring_left:?}"
        );
        assert!(
            ring_top[3] > 20,
            "expected visible ripple pixel at top ring edge, got {ring_top:?}"
        );
        assert_eq!(
            [ring_left[0], ring_left[1], ring_left[2]],
            pastel_colors.accent_dark
        );
        assert_ne!(
            [ring_left[0], ring_left[1], ring_left[2]],
            pastel_colors.fill
        );
        assert_eq!(
            [ring_top[0], ring_top[1], ring_top[2]],
            pastel_colors.accent_dark
        );

        // Zero alpha produces an empty transparent frame.
        let hidden = rasterize_cursor_rgba(
            width,
            height,
            tip_x,
            tip_y,
            BASE_HEADING_RAD,
            colors,
            0.0,
            Some(0.5),
        );
        assert!(hidden.iter().all(|&b| b == 0));
    }
}
