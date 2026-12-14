//! In-note find. Match against the current buffer, including unsaved text.
//! Byte ranges use the same Unicode matching rules as the file viewer.

use std::ops::Range;

use pigcode_kb::DocumentBuffer;
use rune::{El, Icon, Key, TextEdit, TextHighlight, Tx, el, hairline, icon, row, text};
use rune_kit::TextInput;

use super::editor::{active_input_key, block_row_key};
use super::state::{KbTabKind, KbTabState};
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::settings::instant_interactive;
use crate::ui::theme::PigcodeTheme;
use crate::workspace_fs::find_matches_in_line;

#[derive(Default)]
pub(crate) struct NoteFind {
    pub open: bool,
    pub query: TextEdit,
    matches: Vec<(usize, Range<usize>)>,
    active: usize,
}

impl NoteFind {
    pub fn refresh(&mut self, doc: &DocumentBuffer) {
        self.matches.clear();
        if !self.open || self.query.text.is_empty() {
            self.active = 0;
            return;
        }
        let query = self.query.text.to_lowercase();
        for (index, block) in doc.blocks().iter().enumerate() {
            self.matches.extend(
                find_matches_in_line(&block.raw, &query)
                    .into_iter()
                    .map(|(start, end)| (index, start..end)),
            );
        }
        self.active = self.active.min(self.matches.len().saturating_sub(1));
    }

    pub fn ranges(&self, index: usize) -> impl Iterator<Item = (&Range<usize>, bool)> {
        let start = self.matches.partition_point(|(i, _)| *i < index);
        self.matches[start..]
            .iter()
            .take_while(move |(i, _)| *i == index)
            .enumerate()
            .map(move |(i, (_, range))| (range, start + i == self.active))
    }

    pub fn decorate(&self, mut content: El, index: usize, t: &PigcodeTheme) -> El {
        for (range, active) in self.ranges(index) {
            let fill = t.warning.alpha(if active { 0.40 } else { 0.18 });
            let mut mark = TextHighlight::new(range.clone(), fill).radius(2.5).pad(1.0);
            if active {
                mark = mark.ring(t.warning.alpha(0.75), 1.0);
            }
            content = content.text_highlight(mark);
        }
        content
    }

    fn step(&mut self, backwards: bool) {
        let n = self.matches.len();
        if n != 0 {
            self.active = (self.active + if backwards { n - 1 } else { 1 }) % n;
        }
    }

    fn close(&mut self) {
        self.open = false;
        self.query.focused = false;
        self.matches.clear();
        self.active = 0;
    }
}

fn input_key(pane: usize) -> String {
    format!("kb-find-input-{pane}")
}

impl DesktopState {
    pub(crate) fn kb_open_find(&mut self, pane: usize, tx: &mut Tx) -> bool {
        if self.kb.settings_open
            || self.kb.manage_modal.is_some()
            || self.kb.quick_switcher.open
            || self.kb.distill.open
        {
            return false;
        }
        let Some(tab) = self.kb.pane_active_tab(pane) else {
            return false;
        };
        if tab.kind == KbTabKind::GlobalGraph {
            tx.focus(format!("kb-graph-search-p{pane}"), false);
            return true;
        }
        if tab.kind == KbTabKind::Tasks {
            tx.focus(format!("kb-task-search-p{pane}"), false);
            return true;
        }
        if tab.kind != KbTabKind::Note
            || tab.editor.active_edit.preedit().is_some()
            || tab
                .editor
                .active_table_cell
                .as_ref()
                .is_some_and(|cell| cell.edit.preedit().is_some())
        {
            return false;
        }
        let id = tab.id.clone();
        self.kb_editor_flush_table_cell(&id);
        if self.kb_editor_sync_active_to_doc(&id) {
            self.kb_mark_tab_dirty(&id);
        }
        let Some(tab) = self.kb.tab_by_id_mut(&id) else {
            return false;
        };
        let editor = &mut tab.editor;
        editor.popup_armed = false;
        let selected = editor.active_edit.selected();
        if !selected.is_empty() && !selected.contains(['\n', '\r']) {
            editor.find.query.replace_text(selected.to_owned());
        }
        editor.find.open = true;
        editor
            .find
            .query
            .set_selection(0, editor.find.query.text.len());
        editor.find.refresh(&editor.doc);
        self.kb.active_pane = pane;
        tx.focus_when_shown(input_key(pane), false);
        self.kb_reveal_find(pane, tx);
        true
    }

    pub(crate) fn kb_close_find(&mut self, pane: usize, tx: &mut Tx) -> bool {
        let Some(tab) = self.kb.pane_active_tab_mut(pane) else {
            return false;
        };
        if !tab.editor.find.open || tab.editor.find.query.preedit().is_some() {
            return false;
        }
        tab.editor.find.close();
        // A removed input otherwise hands focus to the next field (the
        // filename). Resume typing only if this pane had a live body editor.
        let editor = &tab.editor;
        if let Some(bid) = editor.active_block
            && editor.view_mode != pigcode_kb::ViewMode::Reading
            && !editor.is_cross_block_selection()
        {
            tx.focus(active_input_key(pane, &tab.id, bid), false);
        } else {
            tx.focus("kb-workspace-root", false);
        }
        tx.instant();
        true
    }

    pub(super) fn kb_change_find(&mut self, pane: usize, tx: &mut Tx) {
        let Some(tab) = self.kb.pane_active_tab_mut(pane) else {
            return;
        };
        if tab.editor.find.query.preedit().is_some() {
            return;
        }
        tab.editor.find.active = 0;
        tab.editor.find.refresh(&tab.editor.doc);
        self.kb_reveal_find(pane, tx);
    }

    pub(crate) fn kb_step_find(&mut self, pane: usize, backwards: bool, tx: &mut Tx) -> bool {
        let Some(tab) = self.kb.pane_active_tab_mut(pane) else {
            return false;
        };
        if !tab.editor.find.open || tab.editor.find.query.preedit().is_some() {
            return false;
        }
        tab.editor.find.step(backwards);
        self.kb_reveal_find(pane, tx);
        true
    }

    fn kb_reveal_find(&self, pane: usize, tx: &mut Tx) {
        let Some(tab) = self.kb.pane_active_tab(pane) else {
            return;
        };
        let find = &tab.editor.find;
        if let Some((index, _)) = find.matches.get(find.active)
            && let Some(block) = tab.editor.doc.block_by_index(*index)
        {
            tx.scroll_center_unless_visible_in_instant(
                format!("kb-p{pane}-{}-viewport", tab.id),
                block_row_key(pane, &tab.id, block.id),
            );
        }
    }
}

fn action(key: String, label: &'static str, glyph: &'static Icon, t: &PigcodeTheme) -> El {
    instant_interactive(
        el().key(key)
            .role("button")
            .label(label)
            .help(label)
            .cursor(t.interactive_cursor())
            .size(24.0, 24.0)
            .radius(6.0)
            .center()
            .hover(t.hover)
            .press(t.selected)
            .child(icon(glyph, 13.0).color(t.text_secondary).a11y_hidden()),
    )
}

pub(super) fn bar(pane: usize, tab: &KbTabState, t: &PigcodeTheme) -> El {
    let find = &tab.editor.find;
    let count = find.matches.len();
    let counter = if find.query.text.is_empty() {
        String::new()
    } else if count == 0 {
        "无匹配".into()
    } else {
        format!("{} / {count}", find.active + 1)
    };
    let input = TextInput::new(&find.query)
        .plain()
        .label("在当前笔记中查找")
        .placeholder("在笔记中查找")
        .width(None)
        .on_edit(move |s: &mut DesktopState| {
            if let Some(id) = s.kb.panes[pane].active_tab_id.as_ref()
                && let Some(tb) = s.kb.tabs.iter_mut().find(|tab| tab.id == *id)
            {
                &mut tb.editor.find.query
            } else {
                &mut s.kb.fallback_edit
            }
        })
        .on_change(move |s: &mut DesktopState, tx| s.kb_change_find(pane, tx))
        .on_key(move |s: &mut DesktopState, ev, tx| match ev.key {
            Key::Enter => s.kb_step_find(pane, ev.mods.shift, tx),
            Key::Escape => s.kb_close_find(pane, tx),
            _ => false,
        })
        .build(&t.kit)
        .key(input_key(pane));
    rune::col()
        .key(format!("kb-find-bar-{pane}"))
        .w_full()
        .child(
            row()
                .w_full()
                .px(12.0)
                .h(38.0)
                .gap(4.0)
                .center_y()
                .child(icon(&icons::SEARCH, 13.0).color(t.text_muted).a11y_hidden())
                .child(el().grow(1.0).shrink().min_w(0.0).child(input))
                .child(text(counter).font(t.ty_small).color(if count == 0 {
                    t.danger
                } else {
                    t.text_secondary
                }))
                .child(
                    action(
                        format!("kb-find-previous-{pane}"),
                        "上一处 (Shift+Enter)",
                        &icons::CHEVRON_UP,
                        t,
                    )
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        s.kb_step_find(pane, true, tx);
                    }),
                )
                .child(
                    action(
                        format!("kb-find-next-{pane}"),
                        "下一处 (Enter)",
                        &icons::CHEVRON_DOWN,
                        t,
                    )
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        s.kb_step_find(pane, false, tx);
                    }),
                )
                .child(
                    action(
                        format!("kb-find-close-{pane}"),
                        "关闭查找 (Esc)",
                        &icons::CLOSE,
                        t,
                    )
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        s.kb_close_find(pane, tx);
                    }),
                ),
        )
        .child(hairline(t.hairline).w_full().a11y_hidden())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_ranges_wrap_in_both_directions_and_follow_reloads() {
        let doc = DocumentBuffer::from_markdown("🌿 笔记 与 笔记\n\n# 笔记");
        let mut find = NoteFind {
            open: true,
            ..Default::default()
        };
        find.query.replace_text("笔记");
        find.refresh(&doc);
        assert_eq!(find.matches.len(), 3);
        for (index, range) in &find.matches {
            assert_eq!(&doc.blocks()[*index].raw[range.clone()], "笔记");
        }
        find.step(true);
        assert_eq!(find.active, 2);
        find.step(false);
        assert_eq!(find.active, 0);
        assert_eq!(
            find.ranges(0).map(|(_, active)| active).collect::<Vec<_>>(),
            [true, false]
        );
        find.refresh(&DocumentBuffer::from_markdown("空白"));
        assert!(find.matches.is_empty());
        find.close();
        assert!(!find.open);
    }
}
