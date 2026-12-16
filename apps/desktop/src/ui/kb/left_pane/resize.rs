//! Height of the library tools below the file tree. Only persist a size
//! chosen by the user, never a temporary clamp or an incomplete drag.
use crate::state::DesktopState;
use crate::ui::divider::{self, Axis};
use crate::ui::theme::PigcodeTheme;
use rune::{Drag, El, Phase, Tx, el};

const KEY: &str = "kb-splitter-tools";
const MIN_TREE: f32 = 96.;
const MIN_TOOLS: f32 = 135.;
// A tool header is 30px tall with a 1px gap to the next item.
pub(super) const TOOL_ROW: f32 = 31.;

#[derive(Default)]
pub(in crate::ui::kb) struct LibrarySplit {
    pub(in crate::ui::kb) preferred: Option<u16>,
    pub(in crate::ui::kb) drag_start: Option<f32>,
    pub(super) measured: f32,
    pub(super) space: f32,
}

impl LibrarySplit {
    fn clamp(&self, requested: f32) -> f32 {
        let max = (self.space - MIN_TREE - divider::GRIP).max(MIN_TOOLS);
        requested.clamp(MIN_TOOLS, max)
    }
    pub(super) fn limit(&self, window: f32, tags: bool) -> f32 {
        // The review row below Link Check needs one 30px row and its 1px gap.
        // Reserve that space in the automatic layout only. Keep five complete
        // tag hits, every tool and the user's explicit divider position.
        let automatic = if tags {
            ((window - 185.) * 0.57 + TOOL_ROW).clamp(MIN_TOOLS, 430.)
        } else {
            ((window - 185.) * 0.47 + TOOL_ROW).clamp(MIN_TOOLS, 355.)
        };
        let height = self.preferred.map_or(automatic, f32::from);
        if self.space > 0. {
            self.clamp(height)
        } else {
            height
        }
    }
    fn resize(&mut self, height: f32) {
        self.preferred = Some(self.clamp(height).round() as u16);
    }
}

pub(super) fn grip(state: &DesktopState, t: &PigcodeTheme) -> El {
    let axis = Axis::Rows;
    let target = axis
        .handle(KEY, "调整目录与工具区高度")
        .description("上下拖动调整高度，双击恢复自动布局")
        .on_double_press_tx(|s: &mut DesktopState, tx| {
            s.kb.library_split.preferred = None;
            tx.instant();
        })
        .on_key(move |s: &mut DesktopState, ev, tx| {
            let Some(step) = axis.step(ev) else {
                return false;
            };
            let split = &mut s.kb.library_split;
            split.resize(split.measured - step);
            tx.instant();
            true
        })
        .on_drag(|s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
            let split = &mut s.kb.library_split;
            match d.phase {
                Phase::Down => {
                    split.drag_start = Some(split.measured);
                    d.data = split.preferred.map_or(0., f32::from);
                }
                Phase::Move => {
                    if let Some(start) = split.drag_start {
                        split.resize(start - d.dy);
                    }
                }
                Phase::Up => {
                    split.drag_start = None;
                    if d.cancelled() {
                        split.preferred = (d.data > 0.).then_some(d.data as u16);
                    }
                }
            }
            tx.instant();
        });
    el().key("kb-sections-divider")
        .w_full()
        .h(divider::GRIP)
        .min_h(divider::GRIP)
        .px(12.)
        .center_y()
        .child(
            axis.rule(t, KEY, true, state.kb.library_split.drag_start.is_some())
                .key("kb-divider-tools"),
        )
        .child(axis.at(target, divider::PAD))
}
