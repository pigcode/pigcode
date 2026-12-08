//! Geometry and identity of a bounded set of recently returned screenshots.
use std::collections::VecDeque;

use crate::{BatchRequest, CaptureTransform, DisplayInfo, PlatformBackend, RectU32, WindowInfo};

#[derive(Clone)]
pub(crate) struct FrameContext {
    displays: Vec<DisplayInfo>,
    pub window: Option<WindowInfo>,
    visible: Vec<WindowInfo>,
}

impl FrameContext {
    pub async fn observe(backend: &dyn PlatformBackend, window_id: Option<&str>) -> Option<Self> {
        let mut displays = backend.list_displays().await.ok()?;
        if displays.is_empty() {
            return None;
        }
        displays.sort_by(|a, b| a.id.cmp(&b.id));
        let windows = backend.list_windows().await.ok()?;
        let window = match window_id {
            Some(id) => Some(
                windows
                    .iter()
                    .find(|w| {
                        w.window_id == id
                            && w.onscreen
                            && !w.is_minimized
                            && !w.is_sensitive_excluded
                    })?
                    .clone(),
            ),
            None => None,
        };
        Some(Self {
            displays,
            window,
            visible: windows,
        })
    }

    pub fn target_at(&self, [x, y]: [i32; 2]) -> Option<&WindowInfo> {
        self.window.as_ref().or_else(|| {
            self.visible.iter().find(|window| {
                window.onscreen && !window.is_minimized && window.bounds.contains(x, y)
            })
        })
    }

    pub fn matches(&self, current: &Self) -> bool {
        if self.displays != current.displays {
            return false;
        }
        match (&self.window, &current.window) {
            (Some(a), Some(b)) => {
                // Window-scoped captures remain valid as long as the target window itself has not
                // closed, minimized, changed process identity, or moved/resized. Unrelated
                // background/foreground windows moving (such as the host app or notifications)
                // should not invalidate a window-scoped capture; click-time target verification
                // independently verifies the target window at dispatch.
                a.same_window(b)
                    && a.onscreen == b.onscreen
                    && a.is_minimized == b.is_minimized
                    && a.bounds == b.bounds
            }
            (None, None) => {
                // Display-scoped captures remain valid as long as display geometry matches;
                // click-time target_at(point) verification enforces that the clicked window itself
                // still matches its identity and bounds at the target coordinate.
                true
            }
            _ => false,
        }
    }

    /// Strict capture-time / zoom layout comparison: for display-scoped frames, ensures visible
    /// top-level window identities and bounds did not shift during capture or before cropping.
    pub fn matches_for_capture(&self, current: &Self) -> bool {
        if !self.matches(current) {
            return false;
        }
        if self.window.is_none() && current.window.is_none() {
            let before_visible: Vec<_> = self
                .visible
                .iter()
                .filter(|w| w.onscreen && !w.is_minimized)
                .collect();
            let after_visible: Vec<_> = current
                .visible
                .iter()
                .filter(|w| w.onscreen && !w.is_minimized)
                .collect();
            return before_visible.len() == after_visible.len()
                && before_visible
                    .iter()
                    .zip(&after_visible)
                    .all(|(a, b)| a.same_window(b) && a.bounds == b.bounds);
        }
        true
    }

    /// Verifies that no sensitive/different window newly appeared above `target` covering `point`.
    pub fn point_unoccluded_for(&self, current: &Self, point: [i32; 2]) -> bool {
        let Some(target) = &current.window else {
            return match (self.target_at(point), current.target_at(point)) {
                (Some(a), Some(b)) => a.same_window(b) && a.bounds == b.bounds,
                (None, None) => true,
                _ => false,
            };
        };
        let mut before_top = self
            .visible
            .iter()
            .take_while(|w| w.window_id != target.window_id)
            .filter(|w| w.onscreen && !w.is_minimized && w.bounds.contains(point[0], point[1]));
        let mut after_top = current
            .visible
            .iter()
            .take_while(|w| w.window_id != target.window_id)
            .filter(|w| w.onscreen && !w.is_minimized && w.bounds.contains(point[0], point[1]));
        match (before_top.next(), after_top.next()) {
            (None, None) | (Some(_), None) => true,
            (Some(a), Some(b)) => a.same_window(b) && a.bounds == b.bounds,
            (None, Some(_)) => false,
        }
    }
}

#[derive(Clone)]
pub(crate) struct FrameReference {
    pub id: String,
    thread: String,
    #[allow(dead_code)]
    run: String,
    source: String,
    pub is_zoom: bool,
    pub context: FrameContext,
    pub transform: CaptureTransform,
    pub region: RectU32,
}

impl FrameReference {
    pub fn new(
        request: &BatchRequest,
        context: FrameContext,
        display: &DisplayInfo,
        size: (u32, u32),
        image: (u32, u32),
        region: RectU32,
        is_zoom: bool,
    ) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            thread: request.thread_id.clone(),
            run: request.run_id.clone(),
            source: display.id.clone(),
            is_zoom,
            context,
            transform: CaptureTransform::from_display(display, size.0, size.1, image.0, image.1),
            region,
        }
    }

    pub fn crop(&self, region: [u32; 4]) -> RectU32 {
        let mut local = self.transform.clone();
        local.capture_phys_width = self.region.width;
        local.capture_phys_height = self.region.height;
        let mut cropped = local.zoom_region_to_capture_rect(region);
        cropped.x += self.region.x;
        cropped.y += self.region.y;
        cropped
    }

    pub fn point(&self, [x, y]: [u32; 2]) -> Option<[i32; 2]> {
        let t = &self.transform;
        if x >= t.vlm_width || y >= t.vlm_height {
            return None;
        }
        let axis =
            |p: u32, image: u32, start: u32, span: u32, full: u32, logical: u32, origin: i32| {
                if image == 0 || full == 0 || logical == 0 {
                    return None;
                }
                let source =
                    f64::from(start) + (f64::from(p) + 0.5) * f64::from(span) / f64::from(image);
                origin.checked_add_unsigned(
                    (source * f64::from(logical) / f64::from(full))
                        .floor()
                        .min(f64::from(logical.saturating_sub(1))) as u32,
                )
            };
        Some([
            axis(
                x,
                t.vlm_width,
                self.region.x,
                self.region.width,
                t.capture_phys_width,
                t.logical_width,
                t.origin_x,
            )?,
            axis(
                y,
                t.vlm_height,
                self.region.y,
                self.region.height,
                t.capture_phys_height,
                t.logical_height,
                t.origin_y,
            )?,
        ])
    }
}

#[derive(Default)]
pub(crate) struct FrameReferences(VecDeque<FrameReference>);
impl FrameReferences {
    pub fn insert(&mut self, reference: FrameReference) {
        if !reference.is_zoom {
            self.0.retain(|r| {
                !(r.thread == reference.thread && r.source == reference.source && !r.is_zoom)
            });
        }
        if self.0.len() >= 128 {
            self.0.pop_front();
        }
        self.0.push_back(reference);
    }

    pub fn get(&self, id: &str, request: &BatchRequest) -> Option<FrameReference> {
        self.0
            .iter()
            .find(|r| r.id == id && r.thread == request.thread_id)
            .cloned()
    }

    pub fn latest(&self, request: &BatchRequest, source: &str) -> Option<FrameReference> {
        self.0
            .iter()
            .rev()
            .find(|r| r.thread == request.thread_id && r.source == source && !r.is_zoom)
            .cloned()
    }

    pub fn latest_for_thread(
        &self,
        request: &BatchRequest,
        window_id: Option<&str>,
    ) -> Option<FrameReference> {
        if let Some(wid) = window_id {
            return self
                .0
                .iter()
                .rev()
                .find(|r| {
                    r.thread == request.thread_id
                        && r.context
                            .window
                            .as_ref()
                            .is_some_and(|w| w.window_id == wid)
                })
                .cloned();
        }
        self.0
            .iter()
            .rev()
            .find(|r| r.thread == request.thread_id)
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pixels_follow_the_returned_image_and_never_reach_an_adjacent_monitor() {
        let frame = FrameReference {
            id: "shot".into(),
            thread: "thread".into(),
            run: "run".into(),
            source: "secondary".into(),
            is_zoom: false,
            context: FrameContext {
                displays: Vec::new(),
                visible: Vec::new(),
                window: None,
            },
            transform: CaptureTransform {
                origin_x: -1400,
                origin_y: 75,
                logical_width: 1000,
                logical_height: 600,
                capture_phys_width: 2000,
                capture_phys_height: 1200,
                vlm_width: 500,
                vlm_height: 300,
            },
            region: RectU32::new(0, 0, 2000, 1200),
        };
        assert_eq!(frame.point([250, 150]), Some([-899, 376]));
        assert_eq!(frame.point([499, 299]), Some([-401, 674]));
        assert_eq!(frame.point([500, 0]), None);
        let crop = FrameReference {
            region: RectU32::new(500, 300, 1000, 600),
            ..frame
        };
        assert_eq!(crop.point([0, 0]), Some([-1150, 225]));
    }
}
