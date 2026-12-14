//! Explicit destinations shared by the tree, search results and note links.
use super::state::{KbSplitMode, KbWorkspaceState};
use crate::state::DesktopState;
use crate::ui::{icons, theme::PigcodeTheme};
use rune::{El, Tx, row};
use std::collections::VecDeque;

impl DesktopState {
    /// Opening a known target must not use the generic split toggle: that
    /// would move an unrelated tab or issue a racing read for an arbitrary note.
    pub(super) fn kb_other_pane(&mut self, source: usize) -> usize {
        self.kb.settings_open = false;
        self.kb.pane_more_menu_open = None;
        self.kb.tab_picker = None;
        self.kb.split.zoomed = false;
        if self.kb.split_mode == KbSplitMode::Single {
            self.kb.split_mode = KbSplitMode::Horizontal;
            return 1;
        }
        1 - source.min(1)
    }

    pub(super) fn kb_click_pane(&mut self, source: usize, tx: &rune::Tx) -> usize {
        self.kb_destination(source, tx.mods().cmd || tx.mods().ctrl)
    }

    pub(super) fn kb_destination(&mut self, source: usize, beside: bool) -> usize {
        if beside {
            self.kb_other_pane(source)
        } else {
            source
        }
    }
}

// A mark references a live editor, never a copy of its (possibly dirty) document.
const HISTORY_LIMIT: usize = 80;
#[derive(Clone, Debug)]
struct Mark {
    id: String,
    y: f32,
}

#[derive(Default, Debug, Clone)]
pub(super) struct Trail {
    back: VecDeque<Mark>,
    forward: VecDeque<Mark>,
}

impl Trail {
    fn stack(&self, forward: bool) -> &VecDeque<Mark> {
        if forward { &self.forward } else { &self.back }
    }
    fn stack_mut(&mut self, forward: bool) -> &mut VecDeque<Mark> {
        if forward {
            &mut self.forward
        } else {
            &mut self.back
        }
    }
    fn push(&mut self, mark: Mark, forward: bool) {
        let stack = self.stack_mut(forward);
        if stack.len() >= HISTORY_LIMIT {
            stack.pop_front();
        }
        stack.push_back(mark);
    }
    pub(super) fn coalesce(&mut self, id: Option<&str>) {
        for stack in [&mut self.back, &mut self.forward] {
            if stack
                .back()
                .is_some_and(|mark| Some(mark.id.as_str()) == id)
            {
                stack.pop_back();
            }
        }
    }
    pub(super) fn redirect(&mut self, old: &str, new: &str) {
        for mark in self.back.iter_mut().chain(&mut self.forward) {
            if mark.id == old {
                mark.id = new.to_owned();
            }
        }
    }
    pub(super) fn forget(&mut self, id: &str) {
        self.back.retain(|m| m.id != id);
        self.forward.retain(|m| m.id != id);
    }
}

impl KbWorkspaceState {
    fn position(&self, pane: usize) -> Option<Mark> {
        let tab = self.pane_active_tab(pane)?;
        Some(Mark {
            id: tab.id.clone(),
            y: tab.editor.scroll_y_cell.get(),
        })
    }
    pub(super) fn remember_position(&mut self, pane: usize) {
        let prev = self.position(pane);
        let trail = &mut self.panes[pane].trail;
        if let Some(mark) = prev {
            trail.push(mark, false);
        }
        trail.forward.clear();
    }
    pub(super) fn activate(&mut self, pane: usize, id: &str) {
        if self.panes[pane].active_tab_id.as_deref() != Some(id) {
            self.remember_position(pane);
            self.panes[pane].active_tab_id = Some(id.to_owned());
        }
    }
    pub(super) fn can_navigate(&self, pane: usize, forward: bool) -> bool {
        let group = &self.panes[pane];
        group
            .trail
            .stack(forward)
            .iter()
            .rev()
            .any(|m| group.tab_ids.contains(&m.id))
    }
}

impl DesktopState {
    pub(crate) fn kb_navigate_history(&mut self, pane: usize, forward: bool, tx: &mut Tx) {
        let current = self.kb.position(pane);
        let group = &mut self.kb.panes[pane];
        let dest = loop {
            let Some(mark) = group.trail.stack_mut(forward).pop_back() else {
                return;
            };
            if group.tab_ids.contains(&mark.id) {
                break mark;
            }
        };
        if let Some(mark) = current {
            group.trail.push(mark, !forward);
        }
        // Set the destination first: select_tab should refresh the library
        // and inspector without recording a new branch of the trail.
        group.active_tab_id = Some(dest.id.clone());
        self.kb.pane_more_menu_open = None;
        self.kb_select_tab(pane, &dest.id);
        if let Some(tab) = self.kb.tab_by_id_mut(&dest.id) {
            tab.editor.pending_anchor = None;
            tab.editor.scroll_y_cell.set(dest.y);
            tx.scroll_to_instant(format!("kb-p{pane}-{}-viewport", dest.id), 0., dest.y);
        }
        // An editor in the other pane must not keep the typing focus.
        tx.focus("kb-workspace-root", false);
        tx.instant();
    }
}

pub(super) fn controls(s: &DesktopState, pane: usize, t: &PigcodeTheme) -> Option<El> {
    let can = |forward| s.kb.can_navigate(pane, forward);
    if !can(false) && !can(true) {
        return None;
    }
    let arrow = |forward: bool| {
        let (key, label, glyph, help) = if forward {
            (
                "forward",
                "前进",
                &icons::CHEVRON_RIGHT,
                if cfg!(target_os = "macos") {
                    "前进 (⌘])"
                } else {
                    "前进 (Ctrl+])"
                },
            )
        } else {
            (
                "back",
                "后退",
                &icons::CHEVRON_LEFT,
                if cfg!(target_os = "macos") {
                    "后退 (⌘[)"
                } else {
                    "后退 (Ctrl+[)"
                },
            )
        };
        let button =
            super::chrome::toolbar_button(format!("kb-nav-{key}-p{pane}"), label, glyph, false, t)
                .w(23.)
                .help(help);
        if can(forward) {
            button.on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_navigate_history(pane, forward, tx)
            })
        } else {
            button.aria_disabled(true).opacity(0.36).inert()
        }
    };
    Some(row().center_y().child(arrow(false)).child(arrow(true)))
}
