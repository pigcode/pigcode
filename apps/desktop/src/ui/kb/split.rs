//! The available space excludes the navigation and inspector. Only constrain
//! the rendered size: a temporarily small window must not rewrite preferences.
use super::WorkspaceLayout;
use super::state::{KbSplitMode, KbWorkspaceState};
use crate::state::DesktopState;
use crate::ui::divider::{Axis, LINE};
use crate::ui::theme::PigcodeTheme;
use rune::{Drag, El, KeyEvent, Phase, Tx};

const MIN_WIDTH: f32 = 280.;
const MIN_HEIGHT: f32 = 164.;

pub(super) struct SplitState {
    ratios: [f32; 2],
    drag: Option<Resize>,
    pub(super) zoomed: bool,
    pub(super) tab_drag: Option<super::tab_move::TabMove>,
}

impl Default for SplitState {
    fn default() -> Self {
        Self {
            ratios: [0.5; 2],
            drag: None,
            zoomed: false,
            tab_drag: None,
        }
    }
}

impl DesktopState {
    pub(super) fn kb_zoom_pane(&mut self, pane: usize) {
        self.kb.pane_more_menu_open = None;
        self.kb_focus_pane(pane);
        self.kb.split.zoomed = self.kb.split_mode != KbSplitMode::Single && !self.kb.split.zoomed;
    }

    pub(super) fn kb_swap_panes(&mut self) {
        if self.kb.split_mode == KbSplitMode::Single {
            return;
        }
        self.kb.pane_more_menu_open = None;
        self.kb.panes.swap(0, 1);
        self.kb.active_pane = 1 - self.kb.active_pane;
        self.kb.remap_pane_targets();
    }

    pub(super) fn kb_focus_pane(&mut self, index: usize) {
        if self.kb.active_pane == index {
            return;
        }
        self.kb.active_pane = index;
        self.kb_sync_focused_library();
        self.kb_refresh_inspector_for_focused();
    }

    pub(super) fn kb_sync_focused_library(&mut self) {
        if let Some(tab) = self.kb.focused_tab()
            && self.kb.active_kb_id.as_ref() != Some(&tab.kb_id)
        {
            self.kb_select_active(tab.kb_id.clone());
        }
    }
}

impl KbWorkspaceState {
    pub(super) fn has_open_overlay(&self) -> bool {
        self.tab_picker.is_some()
            || self.quick_switcher.open
            || self.ask.open
            || self.review.open
            || self.setup.is_some()
            || self.capture.open
            || self.deadline.is_some()
            || self.manage_modal.is_some()
            || self.pane_more_menu_open.is_some()
            || self.tree_context_menu.is_some()
            || self.link_menu.is_some()
            || self.type_menu_for.is_some()
            || self.kb_switcher_open
            || self.left_more_menu_open
            || (0..2)
                .filter_map(|index| self.pane_active_tab(index))
                .any(|tab| {
                    tab.prop_draft.open_choice.is_some()
                        || tab.graph.as_ref().is_some_and(|g| g.filter_popover_open)
                        || tab.data_view.as_ref().is_some_and(|dv| {
                            dv.filter_popover_open
                                || dv.sort_popover_open
                                || dv.confirming_deletion
                                || dv.select_popover.is_some()
                                || dv.board_move_menu.is_some()
                        })
                })
    }

    pub(super) fn remap_pane_targets(&mut self) {
        // An acknowledgement can arrive after its tab has changed panes.
        for (pane, group) in self.panes.iter().enumerate() {
            for tab in self.tabs.iter_mut().filter(|t| t.close_after_ack.is_some()) {
                if group.tab_ids.contains(&tab.id) {
                    tab.close_after_ack = Some(pane);
                }
            }
            if let Some((index, id)) = self.pending_focus_inline_title.as_mut()
                && group.tab_ids.contains(id)
            {
                *index = pane;
            }
        }
    }

    pub(crate) fn split_preferences(&self) -> Option<[u16; 2]> {
        let mut ratios = self.split.ratios;
        // A separate UI preference might be written mid-gesture.
        if let Some(drag) = self.split.drag {
            ratios[drag.axis] = drag.ratio;
        }
        let stored = ratios.map(|ratio| (ratio * 10_000.).round() as u16);
        (stored != [5000; 2]).then_some(stored)
    }

    pub(crate) fn restore_split_preferences(&mut self, ratios: [u16; 2]) {
        self.split.ratios = ratios.map(|r| match r {
            1..=9999 => f32::from(r) / 10_000.,
            _ => 0.5,
        });
    }
}

#[derive(Clone, Copy)]
struct Resize {
    start: f32,
    ratio: f32,
    axis: usize,
}

#[derive(Clone, Copy)]
pub(super) struct Track {
    horizontal: bool,
    span: f32,
    minimum: [f32; 2],
}

impl Track {
    pub(super) fn new(state: &DesktopState, size: &WorkspaceLayout) -> Self {
        let horizontal = size.split == KbSplitMode::Horizontal;
        let full = if horizontal {
            size.center
        } else {
            state.content_height
        };
        let span = (full - LINE).max(1.);
        // A narrow search has a second line of actions. Limit only the
        // pane using it and leave the stored divider ratio untouched.
        let minimum = [0, 1].map(|pane| {
            let min = if horizontal {
                MIN_WIDTH
            } else if state
                .kb
                .pane_active_tab(pane)
                .is_some_and(|tab| tab.editor.find.open)
            {
                MIN_HEIGHT + super::find::extra_toolbar_height(size.center)
            } else {
                MIN_HEIGHT
            };
            min.min(span * 0.5)
        });
        Self {
            horizontal,
            span,
            minimum,
        }
    }

    fn axis(self) -> usize {
        usize::from(!self.horizontal)
    }

    fn limit(self, first: f32) -> f32 {
        first.clamp(self.minimum[0], self.span - self.minimum[1])
    }

    pub(super) fn sizes(self, state: &SplitState) -> (f32, f32) {
        let first = self.limit((self.span * state.ratios[self.axis()]).round());
        (first, self.span - first)
    }

    fn resize(self, state: &mut SplitState, d: &Drag) {
        let axis = self.axis();
        match d.phase {
            Phase::Down => {
                state.drag = Some(Resize {
                    start: self.sizes(state).0,
                    ratio: state.ratios[axis],
                    axis,
                });
            }
            Phase::Move => {
                if let Some(drag) = state.drag.filter(|drag| drag.axis == axis) {
                    let delta = if self.horizontal { d.dx } else { d.dy };
                    state.ratios[axis] = self.limit(drag.start + delta) / self.span;
                }
            }
            Phase::Up => {
                if let Some(drag) = state.drag.take()
                    && (d.cancelled() || drag.axis != axis)
                {
                    state.ratios[drag.axis] = drag.ratio;
                }
            }
        }
    }

    fn direction(self) -> Axis {
        if self.horizontal {
            Axis::Columns
        } else {
            Axis::Rows
        }
    }

    pub(super) fn divider(self, state: &DesktopState, t: &PigcodeTheme) -> El {
        let split = &state.kb.split;
        self.direction()
            .rule(t, "kb-splitter-center", true, split.drag.is_some())
            .key("kb-divider-center")
    }

    pub(super) fn grip(self, first: f32) -> El {
        let axis = self.direction();
        let label = if self.horizontal {
            "调整左右分屏宽度"
        } else {
            "调整上下分屏高度"
        };
        let handle = axis
            .handle("kb-splitter-center", label)
            .description("拖动调整分屏，双击恢复均分")
            .on_double_press_tx(move |s: &mut DesktopState, tx| {
                s.kb.split.ratios[self.axis()] = 0.5;
                s.persist_ui_prefs();
                tx.instant();
            })
            .on_key(move |s: &mut DesktopState, ev: &KeyEvent, tx| {
                let Some(delta) = axis.step(ev) else {
                    return false;
                };
                let next = self.limit(self.sizes(&s.kb.split).0 + delta);
                s.kb.split.ratios[self.axis()] = next / self.span;
                s.persist_ui_prefs();
                tx.instant();
                true
            })
            .on_drag(move |s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
                let previous = s.kb.split.drag;
                self.resize(&mut s.kb.split, d);
                if d.phase == Phase::Up
                    && previous.is_some_and(|start| s.kb.split.ratios[start.axis] != start.ratio)
                {
                    s.persist_ui_prefs();
                }
                tx.instant();
            });
        axis.at(handle, first)
    }
}
