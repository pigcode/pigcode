//! Moving a tab only transfers its reference between pane lists. The original
//! editor, undo stack, revision and pending save continue to belong to the tab.
mod merge;
use super::state::{KbPaneState, KbSplitMode};
use crate::state::DesktopState;
use crate::ui::theme::PigcodeTheme;
use rune::{Color, Drag, El, Phase, Tx, el, text};

impl KbPaneState {
    pub(super) fn detach(&mut self, id: &str) {
        if let Some(index) = self.tab_ids.iter().position(|item| item == id) {
            self.tab_ids.remove(index);
            self.trail.forget(id);
            if self.active_tab_id.as_deref() == Some(id) {
                let next = index.min(self.tab_ids.len().saturating_sub(1));
                self.active_tab_id = self.tab_ids.get(next).cloned();
                self.trail.coalesce(self.active_tab_id.as_deref());
            }
        }
    }
}

impl DesktopState {
    pub(super) fn kb_move_tab(&mut self, source: usize, id: &str) {
        self.kb.pane_more_menu_open = None;
        if self.kb.split_mode == KbSplitMode::Single
            || self.kb.split.zoomed
            || !self.kb.panes[source].tab_ids.iter().any(|tid| tid == id)
        {
            return;
        }
        let dest = 1 - source;
        self.kb.panes[source].detach(id);
        self.kb.panes[dest].tab_ids.push(id.to_owned());
        self.kb.remap_pane_targets();
        self.kb_select_tab(dest, id);
        self.kb.merge_duplicate_tabs(dest);
        self.kb_sort_pinned(dest);
        if self.kb.panes[source].tab_ids.is_empty() {
            self.kb_set_split_mode(KbSplitMode::Single);
        }
    }
}

pub(super) struct TabMove {
    source: usize,
    id: String,
    point: [f32; 2],
    pub(super) target: Option<usize>,
}

impl TabMove {
    pub(super) fn preview(&self, s: &DesktopState, t: &PigcodeTheme) -> El {
        let label = if self.target.is_none() {
            "拖到另一个窗格"
        } else if s.kb.panes[self.source].tab_ids.len() == 1 {
            "松开后合并窗格"
        } else {
            "松开移到此窗格"
        };
        let x = (self.point[0] - 70.).clamp(8., (s.content_width + s.rail_width - 148.).max(8.));
        el().key("kb-tab-move-preview")
            .absolute(x, (self.point[1] - 48.).max(8.))
            .size(140., 32.)
            .center()
            .radius(8.)
            .fill(t.elevated_bg.alpha(1.))
            .border(0.5, t.control_border)
            .shadow(3., 8., Color::BLACK.alpha(0.12))
            .inert()
            .a11y_hidden()
            .child(text(label).font(t.ty_ui_medium).color(t.text_primary))
    }
}

pub(super) fn draggable(item: El, source: usize, id: String) -> El {
    item.drag_threshold(5.)
        .on_drag(move |s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
            if d.phase == Phase::Down || d.cancelled() {
                s.kb.split.tab_drag = None;
                return;
            }
            let point = d.window_point();
            if s.kb.split.tab_drag.is_none() {
                if d.phase != Phase::Move || d.dx.hypot(d.dy) < 5. {
                    return;
                }
                s.kb.split.tab_drag = Some(TabMove {
                    source,
                    id: id.clone(),
                    point,
                    target: None,
                });
            }
            let dest = 1 - source;
            let released = d.phase == Phase::Up;
            let id = id.clone();
            tx.read_layout(
                format!("kb-center-pane-{dest}"),
                move |s: &mut DesktopState, rect, tx| {
                    let Some(drag) = s.kb.split.tab_drag.as_mut().filter(|drag| drag.id == id)
                    else {
                        return;
                    };
                    tx.instant();
                    let inside = rect.is_some_and(|[x, y, w, h]| {
                        (x..x + w).contains(&point[0]) && (y..y + h).contains(&point[1])
                    });
                    if released {
                        s.kb.split.tab_drag = None;
                        if inside {
                            s.kb_move_tab(source, &id);
                        }
                    } else {
                        drag.point = point;
                        drag.target = inside.then_some(dest);
                    }
                },
            );
        })
}
