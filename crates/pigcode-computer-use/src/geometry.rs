//! Four-stage cross-platform coordinate transformation pipeline & ROI zoom math.
//!
//! Avoids hardcoded 2.0 Retina assumptions and letterbox padding drift by computing exact ratios
//! from `(capture_phys_w, capture_phys_h)`, `(vlm_w, vlm_h)`, and `(display.logical_w, logical_h)`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Signed integer rectangle in global logical desktop space (supports negative multi-monitor origins).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RectI32 {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl RectI32 {
    #[must_use]
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub const fn contains(&self, px: i32, py: i32) -> bool {
        let right = self.x.saturating_add_unsigned(self.width);
        let bottom = self.y.saturating_add_unsigned(self.height);
        px >= self.x && px < right && py >= self.y && py < bottom
    }

    #[must_use]
    pub const fn center(&self) -> [i32; 2] {
        [
            self.x.saturating_add_unsigned(self.width / 2),
            self.y.saturating_add_unsigned(self.height / 2),
        ]
    }
}

/// Unsigned pixel rectangle inside an image buffer (`[x, y, width, height]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RectU32 {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl RectU32 {
    #[must_use]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub const fn to_array(self) -> [u32; 4] {
        [self.x, self.y, self.width, self.height]
    }
}

/// Display topology descriptor (macOS Quartz top-left, Windows Per-Monitor v2, Wayland fractional).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DisplayInfo {
    pub id: String,
    pub name: String,
    /// Global virtual desktop X origin (may be negative when positioned left of primary).
    pub origin_x: i32,
    /// Global virtual desktop Y origin (may be negative when positioned above primary).
    pub origin_y: i32,
    pub logical_width: u32,
    pub logical_height: u32,
    pub physical_width: u32,
    pub physical_height: u32,
    pub scale_factor: f64,
    pub is_primary: bool,
}

/// Full virtual desktop bounding box (`SM_XVIRTUALSCREEN`..`SM_CYVIRTUALSCREEN` on Windows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VirtualDesktopBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl VirtualDesktopBounds {
    /// Computes the bounding box enclosing all connected displays.
    #[must_use]
    pub fn from_displays(displays: &[DisplayInfo]) -> Option<Self> {
        let first = displays.first()?;
        let mut min_x = first.origin_x;
        let mut min_y = first.origin_y;
        let mut max_x = first.origin_x.saturating_add_unsigned(first.logical_width);
        let mut max_y = first.origin_y.saturating_add_unsigned(first.logical_height);

        for d in &displays[1..] {
            min_x = min_x.min(d.origin_x);
            min_y = min_y.min(d.origin_y);
            max_x = max_x.max(d.origin_x.saturating_add_unsigned(d.logical_width));
            max_y = max_y.max(d.origin_y.saturating_add_unsigned(d.logical_height));
        }

        Some(Self {
            x: min_x,
            y: min_y,
            width: max_x.saturating_sub(min_x).max(1) as u32,
            height: max_y.saturating_sub(min_y).max(1) as u32,
        })
    }
}

/// Captures exact geometric ratios for one frame sent to a VLM (zero letterbox drift).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureTransform {
    /// Global origin of the captured display or window in OS logical coordinates.
    pub origin_x: i32,
    pub origin_y: i32,
    /// Logical dimensions of the captured display or window in OS input space.
    pub logical_width: u32,
    pub logical_height: u32,
    /// Native physical framebuffer dimensions before downscaling.
    pub capture_phys_width: u32,
    pub capture_phys_height: u32,
    /// Exact downscaled image dimensions sent to the model.
    pub vlm_width: u32,
    pub vlm_height: u32,
}

impl CaptureTransform {
    #[must_use]
    pub fn from_display(
        display: &DisplayInfo,
        capture_phys_width: u32,
        capture_phys_height: u32,
        vlm_width: u32,
        vlm_height: u32,
    ) -> Self {
        Self {
            origin_x: display.origin_x,
            origin_y: display.origin_y,
            logical_width: display.logical_width.max(1),
            logical_height: display.logical_height.max(1),
            capture_phys_width: capture_phys_width.max(1),
            capture_phys_height: capture_phys_height.max(1),
            vlm_width: vlm_width.max(1),
            vlm_height: vlm_height.max(1),
        }
    }

    /// Maps a point in VLM image coordinates (`0..vlm_width`, `0..vlm_height`) to global OS logical coordinates.
    #[must_use]
    pub fn vlm_to_global_logical(&self, x_vlm: f64, y_vlm: f64) -> [i32; 2] {
        let vlm_w = f64::from(self.vlm_width.max(1));
        let vlm_h = f64::from(self.vlm_height.max(1));
        let safe_x = if x_vlm.is_finite() { x_vlm } else { 0.0 };
        let safe_y = if y_vlm.is_finite() { y_vlm } else { 0.0 };
        let clamped_x = safe_x.clamp(0.0, vlm_w);
        let clamped_y = safe_y.clamp(0.0, vlm_h);
        let max_local_x = self.logical_width.saturating_sub(1);
        let max_local_y = self.logical_height.saturating_sub(1);
        let local_x =
            ((clamped_x * f64::from(self.logical_width) / vlm_w).round() as u32).min(max_local_x);
        let local_y =
            ((clamped_y * f64::from(self.logical_height) / vlm_h).round() as u32).min(max_local_y);
        [
            self.origin_x.saturating_add_unsigned(local_x),
            self.origin_y.saturating_add_unsigned(local_y),
        ]
    }

    /// Maps Gemini's `0..=999` normalized grid coordinate to global OS logical coordinates.
    #[must_use]
    pub fn gemini_grid_to_global_logical(&self, u: u32, v: u32) -> [i32; 2] {
        let clamped_u = f64::from(u.min(999));
        let clamped_v = f64::from(v.min(999));
        let max_local_x = self.logical_width.saturating_sub(1);
        let max_local_y = self.logical_height.saturating_sub(1);
        let local_x =
            ((clamped_u * f64::from(self.logical_width) / 1000.0).round() as u32).min(max_local_x);
        let local_y =
            ((clamped_v * f64::from(self.logical_height) / 1000.0).round() as u32).min(max_local_y);
        [
            self.origin_x.saturating_add_unsigned(local_x),
            self.origin_y.saturating_add_unsigned(local_y),
        ]
    }

    /// Projects a VLM-space `zoom` region `[x0, y0, x1, y1]` onto the native full-resolution physical buffer.
    #[must_use]
    pub fn zoom_region_to_capture_rect(&self, region_vlm: [u32; 4]) -> RectU32 {
        let vlm_w = self.vlm_width.max(1);
        let vlm_h = self.vlm_height.max(1);
        let x0 = region_vlm[0].min(region_vlm[2]).min(vlm_w);
        let y0 = region_vlm[1].min(region_vlm[3]).min(vlm_h);
        let x1 = region_vlm[0].max(region_vlm[2]).min(vlm_w);
        let y1 = region_vlm[1].max(region_vlm[3]).min(vlm_h);

        let scale_x = f64::from(self.capture_phys_width.max(1)) / f64::from(vlm_w);
        let scale_y = f64::from(self.capture_phys_height.max(1)) / f64::from(vlm_h);

        let px0 = ((x0 as f64) * scale_x).floor() as u32;
        let py0 = ((y0 as f64) * scale_y).floor() as u32;
        let px1 = ((x1 as f64) * scale_x)
            .ceil()
            .min(self.capture_phys_width as f64) as u32;
        let py1 = ((y1 as f64) * scale_y)
            .ceil()
            .min(self.capture_phys_height as f64) as u32;

        RectU32::new(
            px0.min(self.capture_phys_width.saturating_sub(1)),
            py0.min(self.capture_phys_height.saturating_sub(1)),
            px1.saturating_sub(px0).max(1),
            py1.saturating_sub(py0).max(1),
        )
    }
}

/// Computes exact target dimensions scaled proportionally so `max(w, h) <= max_long_edge`
/// AND `ceil(w / 28) * ceil(h / 28) <= 1568` Vision tiles, matching `cc-haha` / Anthropic vision
/// scaling so API servers never rescale behind our back.
#[must_use]
pub fn fit_dimensions_within(width: u32, height: u32, max_long_edge: u32) -> (u32, u32) {
    const VISION_TILE_PX: u32 = 28;
    const MAX_VISION_TILES: u64 = 1568;

    let w = width.max(1);
    let h = height.max(1);
    let cap = max_long_edge.max(1);
    let long_edge = w.max(h);
    let fits_tiles = |cw: u32, ch: u32| {
        u64::from(cw.div_ceil(VISION_TILE_PX))
            .saturating_mul(u64::from(ch.div_ceil(VISION_TILE_PX)))
            <= MAX_VISION_TILES
    };

    if long_edge <= cap && fits_tiles(w, h) {
        return (w, h);
    }

    let edge_ratio = if long_edge > cap {
        f64::from(cap) / f64::from(long_edge)
    } else {
        1.0
    };
    let max_area = (MAX_VISION_TILES as f64) * f64::from(VISION_TILE_PX * VISION_TILE_PX);
    let tile_ratio = (max_area / (f64::from(w) * f64::from(h))).sqrt();
    let mut scale = edge_ratio.min(tile_ratio).min(1.0);
    loop {
        let dst_w = ((f64::from(w) * scale).floor().max(1.0) as u32).min(cap);
        let dst_h = ((f64::from(h) * scale).floor().max(1.0) as u32).min(cap);
        if fits_tiles(dst_w, dst_h) || (dst_w == 1 && dst_h == 1) {
            return (dst_w, dst_h);
        }
        scale *= 0.99;
    }
}

/// Normalizes global virtual desktop coordinates onto Windows `SendInput` `0..=65535` space
/// using `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` rounding (`MulDiv(..., 65536, virt)`).
#[must_use]
pub fn global_to_windows_sendinput_abs(
    x_glob: i32,
    y_glob: i32,
    virtual_desktop: VirtualDesktopBounds,
) -> (i32, i32) {
    let vw = i64::from(virtual_desktop.width.max(1));
    let vh = i64::from(virtual_desktop.height.max(1));
    let rel_x = (i64::from(x_glob) - i64::from(virtual_desktop.x)).clamp(0, vw - 1);
    let rel_y = (i64::from(y_glob) - i64::from(virtual_desktop.y)).clamp(0, vh - 1);

    // Rounded scaling avoiding 1px truncation drift at right/bottom screen edges.
    let dx = ((rel_x * 65_536 + (vw / 2)) / vw).clamp(0, 65_535) as i32;
    let dy = ((rel_y * 65_536 + (vh / 2)) / vh).clamp(0, 65_535) as i32;
    (dx, dy)
}

/// Converts macOS AppKit bottom-left Y coordinate into Quartz/CoreGraphics top-left Y coordinate.
#[must_use]
pub const fn appkit_to_quartz_y(y_appkit: i32, primary_display_logical_height: i32) -> i32 {
    primary_display_logical_height.saturating_sub(y_appkit)
}

/// Computes Wayland fractional scale factor (`wp_fractional_scale_v1`: `preferred_scale / 120.0`).
#[must_use]
pub fn wayland_fractional_scale(preferred_scale_120: u32) -> f64 {
    f64::from(preferred_scale_120.max(60)) / 120.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retina_and_negative_monitor_offset_map_accurately() {
        // Secondary Retina display mounted to the left of primary (-1728, 0).
        let display = DisplayInfo {
            id: "disp-2".to_owned(),
            name: "MacBook Pro".to_owned(),
            origin_x: -1728,
            origin_y: 0,
            logical_width: 1728,
            logical_height: 1117,
            physical_width: 3456,
            physical_height: 2234,
            scale_factor: 2.0,
            is_primary: false,
        };
        let (vlm_w, vlm_h) = fit_dimensions_within(3456, 2234, 1568);
        assert!(vlm_w <= 1568 && vlm_h <= 1568);
        assert!(
            vlm_w.div_ceil(28) * vlm_h.div_ceil(28) <= 1568,
            "16:10 Retina capture must fit 1568 28x28 Vision tiles, got {vlm_w}x{vlm_h}"
        );

        let transform = CaptureTransform::from_display(&display, 3456, 2234, vlm_w, vlm_h);
        // Center of VLM image must land on center of secondary display (-864, 559).
        let center = transform.vlm_to_global_logical(vlm_w as f64 / 2.0, vlm_h as f64 / 2.0);
        assert_eq!(center, [-864, 559]);

        // Zoom region maps to native 3456x2234 physical pixels.
        let zoom = transform.zoom_region_to_capture_rect([0, 0, vlm_w / 2, vlm_h / 2]);
        assert_eq!(zoom.x, 0);
        assert_eq!(zoom.y, 0);
        assert!((zoom.width as i32 - 1728).abs() <= 2);
    }

    #[test]
    fn windows_virtual_desktop_handles_negative_coordinates() {
        let virt = VirtualDesktopBounds {
            x: -1920,
            y: 0,
            width: 3840,
            height: 1080,
        };
        assert_eq!(global_to_windows_sendinput_abs(-1920, 0, virt), (0, 0));
        let (mid_x, mid_y) = global_to_windows_sendinput_abs(0, 540, virt);
        assert_eq!(mid_x, 32_768);
        assert_eq!(mid_y, 32_768);
        let (max_x, max_y) = global_to_windows_sendinput_abs(1919, 1079, virt);
        assert!((65_510..=65_535).contains(&max_x));
        assert!((65_450..=65_535).contains(&max_y));
    }

    #[test]
    fn gemini_grid_and_wayland_fractional_scale_work() {
        let display = DisplayInfo {
            id: "d1".to_owned(),
            name: "Primary".to_owned(),
            origin_x: 0,
            origin_y: 0,
            logical_width: 1440,
            logical_height: 900,
            physical_width: 1800,
            physical_height: 1125,
            scale_factor: wayland_fractional_scale(150),
            is_primary: true,
        };
        assert!((display.scale_factor - 1.25).abs() < 1e-9);
        let transform = CaptureTransform::from_display(&display, 1800, 1125, 1440, 900);
        assert_eq!(
            transform.gemini_grid_to_global_logical(500, 500),
            [720, 450]
        );
        assert_eq!(appkit_to_quartz_y(100, 900), 800);
    }
}
