//! In-window board moves use the same revision-checked write as the arrow menu.
//! No native pasteboard or cross-window payload is involved.
use crate::{state::DesktopState, ui::theme::PigcodeTheme};
use rune::{Color, Drag, El, Phase, Tx, col, text};

use super::state::filename_stem_from_rel_path;

#[derive(Clone, Debug)]
pub(super) struct Column {
    pub tab_id: String,
    pub key: Option<String>,
    pub label: String,
}

#[derive(Debug, Clone)]
pub(super) struct CardDrag {
    pub path: String,
    pub target: Option<Column>,
    point: [f32; 2],
}

impl CardDrag {
    pub(super) fn preview(&self, pane: usize, t: &PigcodeTheme) -> El {
        let hint = self
            .target
            .as_ref()
            .map_or("拖到其他分组", |c| c.label.as_str());
        col()
            .key(format!("kb-board-drag-preview-{pane}"))
            .absolute((self.point[0] - 96.).max(8.), (self.point[1] - 66.).max(8.))
            .w(192.)
            .px(12.)
            .py(8.)
            .gap(4.)
            .radius(9.)
            .fill(t.elevated_bg)
            .border(0.5, t.control_border)
            .shadow(3., 10., Color::BLACK.alpha(0.12))
            .inert()
            .a11y_hidden()
            .child(
                text(filename_stem_from_rel_path(&self.path))
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .truncate(),
            )
            .child(
                text(hint.to_owned())
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .truncate(),
            )
    }
}

pub(super) struct Card {
    pub pane: usize,
    pub tab_id: String,
    pub path: String,
    pub revision: u64,
    pub field: String,
    pub origin: Option<String>,
}

impl Card {
    pub(super) fn draggable(self, card: El) -> El {
        card.claims_drag_axis(true).drag_threshold(5.).on_drag(
            move |s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
                let Some(view) =
                    s.kb.tab_by_id_mut(&self.tab_id)
                        .and_then(|t| t.data_view.as_mut())
                else {
                    return;
                };
                if d.phase == Phase::Down {
                    return;
                }
                if d.cancelled() {
                    view.board_drag = None;
                    s.kb_finish_view_edits(&self.tab_id);
                    return;
                }
                if view.board_drag.is_none() {
                    if d.phase != Phase::Move || d.dx.hypot(d.dy) < 5. {
                        return;
                    }
                    view.board_drag = Some(CardDrag {
                        point: d.window_point(),
                        path: self.path.clone(),
                        target: None,
                    });
                }
                let [x, y] = d.window_point();
                let released = d.phase == Phase::Up;
                let tab_id = self.tab_id.clone();
                let origin = self.origin.clone();
                let field = self.field.clone();
                let revision = self.revision;
                let pane = self.pane;
                tx.elements_at_with(
                    x,
                    y,
                    rune::Pick::new().interactive(true),
                    move |s: &mut DesktopState, hits, _| {
                        let Some(tab) = s.kb.pane_active_tab_mut(pane).filter(|t| t.id == tab_id)
                        else {
                            return;
                        };
                        let Some(view) = tab.data_view.as_mut() else {
                            return;
                        };
                        let target = hits
                            .iter()
                            .find_map(|el| el.data::<Column>())
                            .filter(|c| c.tab_id == tab_id && c.key != origin)
                            .cloned();
                        if !released {
                            if let Some(drag) = &mut view.board_drag {
                                drag.point = [x, y];
                                drag.target = target;
                            }
                            return;
                        }
                        let Some(drag) = view.board_drag.take() else {
                            return;
                        };
                        if let Some(dest) = target {
                            let kb = tab.kb_id.clone();
                            s.kb_data_view_move_board_card(
                                &tab_id, &kb, drag.path, revision, field, dest.key,
                            );
                        }
                        s.kb_finish_view_edits(&tab_id);
                    },
                );
            },
        )
    }
}
