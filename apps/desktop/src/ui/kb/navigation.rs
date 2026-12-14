//! Explicit destinations shared by the tree, search results and note links.
use super::state::KbSplitMode;
use crate::state::DesktopState;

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
