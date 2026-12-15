//! In-note find. Match against the current buffer, including unsaved text.
//! Byte ranges use the same Unicode matching rules as the file viewer.

mod line;
mod replace;
use std::ops::Range;

use pigcode_kb::{BlockProjection, ByteRange, DocumentBuffer};
use rune::{El, Icon, Key, TextEdit, TextHighlight, Tx, el, hairline, icon, row, text};
use rune_kit::TextInput;

use super::editor::{active_input_key, block_row_key};
use super::state::{KbTabKind, KbTabState};
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::settings::instant_interactive;
use crate::ui::theme::PigcodeTheme;
use crate::workspace_fs::find_matches_in_line;

const ACTIVE_HIT: &str = "kb-find-active-hit";

#[derive(Default)]
pub(crate) struct NoteFind {
    pub open: bool,
    pub query: TextEdit,
    matches: Vec<(usize, Range<usize>)>,
    active: usize,
    match_case: bool,
    headings_only: bool,
    show_list: bool,
    remembered: bool,
    jump: Option<line::LineQuery>,
    replacement: Option<replace::Replacement>,
    pub(super) line_mark: Option<(usize, Range<usize>)>,
}

impl NoteFind {
    fn composing(&self) -> bool {
        self.query.preedit().is_some()
            || self
                .jump
                .as_ref()
                .is_some_and(|j| j.edit.preedit().is_some())
            || self
                .replacement
                .as_ref()
                .is_some_and(|r| r.input.preedit().is_some())
    }
    pub(super) fn selected_block(&self) -> Option<usize> {
        self.matches.get(self.active).map(|(i, _)| *i)
    }

    pub(super) fn cancel_confirmation(&mut self) {
        if let Some(replace) = self.replacement.as_mut() {
            replace.clear_feedback();
        }
    }

    fn match_ranges(raw: &str, query: &str, fold: bool) -> Vec<Range<usize>> {
        if query.is_empty() {
            return Vec::new();
        }
        if fold {
            find_matches_in_line(raw, query)
                .into_iter()
                .map(|(start, end)| start..end)
                .collect()
        } else {
            raw.match_indices(query)
                .map(|(start, s)| start..start + s.len())
                .collect()
        }
    }

    fn pattern(&self) -> (String, bool) {
        let text = &self.query.text;
        let fold = !self.match_case
            && text
                .chars()
                .any(|ch| ch.is_uppercase() || ch.is_lowercase());
        if fold {
            (text.to_lowercase(), true)
        } else {
            (text.clone(), false)
        }
    }

    pub fn refresh(&mut self, doc: &DocumentBuffer) {
        self.cancel_confirmation();
        self.line_mark = None;
        self.matches.clear();
        if !self.open || self.query.text.is_empty() {
            self.active = 0;
            self.show_list = false;
            return;
        }
        let (query, fold) = self.pattern();
        let mut add = |index: usize| {
            let raw = &doc.blocks()[index].raw;
            let hits = Self::match_ranges(raw, &query, fold);
            self.matches.extend(hits.into_iter().map(|r| (index, r)));
        };
        if self.headings_only {
            for &i in doc.heading_indices() {
                add(i);
            }
        } else {
            for index in 0..doc.block_count() {
                add(index);
            }
        }
        self.active = self.active.min(self.matches.len().saturating_sub(1));
        if self.matches.is_empty() {
            self.show_list = false;
        }
    }

    /// Splice only the edited rows. Inserting or removing rows before the
    /// active result changes its ordinal, but should keep the same paragraph.
    pub(super) fn update_rows(
        &mut self,
        doc: &DocumentBuffer,
        old: Range<usize>,
        new: Range<usize>,
    ) {
        self.cancel_confirmation();
        self.line_mark = None;
        if !self.open || self.query.text.is_empty() {
            return;
        }
        let first = self.matches.partition_point(|(i, _)| *i < old.start);
        let end = self.matches.partition_point(|(i, _)| *i < old.end);
        let (query, fold) = self.pattern();
        let mut updated = Vec::new();
        for index in new.clone() {
            let block = &doc.blocks()[index];
            if self.headings_only && !matches!(block.kind, pigcode_kb::BlockKind::Heading { .. }) {
                continue;
            }
            updated.extend(
                Self::match_ranges(&block.raw, &query, fold)
                    .into_iter()
                    .map(|hit| (index, hit)),
            );
        }
        if old == new && self.matches[first..end] == updated {
            return;
        }
        if old.len() != new.len() {
            for (index, _) in &mut self.matches[end..] {
                *index = *index - old.len() + new.len();
            }
        }
        if !self.matches.is_empty() && self.active >= end {
            self.active = self.active - (end - first) + updated.len();
        } else if self.active >= first && self.active < end {
            self.active = first + (self.active - first).min(updated.len().saturating_sub(1));
        }
        self.matches.splice(first..end, updated);
        if self.matches.is_empty() {
            self.show_list = false;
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
            .chain(
                self.line_mark
                    .iter()
                    .filter(move |(i, _)| *i == index)
                    .map(|(_, range)| (range, true)),
            )
    }

    pub(super) fn hit_is_hidden(&self, index: usize, projection: &BlockProjection) -> bool {
        self.ranges(index).any(|(range, _)| {
            let overlaps = |r: &ByteRange| r.start < range.end && range.start < r.end;
            projection.concealed.iter().any(overlaps)
                || projection.replacements.iter().any(|r| overlaps(&r.range))
        })
    }

    pub fn decorate(&self, mut content: El, index: usize, t: &PigcodeTheme) -> El {
        for (range, active) in self.ranges(index) {
            let fill = t.warning.alpha(if active { 0.40 } else { 0.18 });
            let mut mark = TextHighlight::new(range.clone(), fill).radius(2.5).pad(1.0);
            if active {
                mark = mark.key(ACTIVE_HIT).ring(t.warning.alpha(0.75), 1.0);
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
        self.jump = None;
        self.line_mark = None;
        self.replacement = None;
        self.open = false;
        self.show_list = false;
        self.remembered = false;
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
            || tab.editor.find.composing()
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
        editor.find.jump = None;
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
        if !tab.editor.find.open || tab.editor.find.composing() {
            return false;
        }
        let find = &mut tab.editor.find;
        if find.jump.take().is_some_and(|q| q.resume_find) {
            tx.focus_when_shown(input_key(pane), false);
            tx.instant();
            return true;
        }
        if let Some(rewrite) = find.replacement.as_mut()
            && rewrite.confirm.is_some()
        {
            rewrite.clear_feedback();
            tx.focus_when_shown(replace::input(pane), false);
            tx.instant();
            return true;
        }
        find.close();
        // A distant hit can unmount the original paragraph. Asking Rune to
        // focus that stale key would fall through to the filename. Keep the
        // hit in view and wait for an explicit click in the new paragraph.
        let editor = &tab.editor;
        if let Some(bid) = editor.active_block
            && editor.view_mode != pigcode_kb::ViewMode::Reading
            && !editor.is_cross_block_selection()
            && editor
                .doc
                .block_index(bid)
                .is_some_and(|i| editor.visible_block_range.contains(&i))
            && (editor.view_mode == pigcode_kb::ViewMode::Source
                || editor.source_override_blocks.contains(&bid)
                || !editor
                    .doc
                    .block(bid)
                    .is_some_and(|b| matches!(b.kind, pigcode_kb::BlockKind::Table { .. })))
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
        if !tab.editor.find.open || tab.editor.find.jump.is_some() || tab.editor.find.composing() {
            return false;
        }
        tab.editor.find.step(backwards);
        self.kb_reveal_find(pane, tx);
        true
    }

    fn kb_reveal_find(&mut self, pane: usize, tx: &mut Tx) {
        if let Some(tab) = self.kb.pane_active_tab_mut(pane)
            && !tab.editor.find.remembered
            && let Some((index, _)) = tab.editor.find.matches.get(tab.editor.find.active)
            && (!tab.editor.visible_block_range.contains(index)
                || tab
                    .editor
                    .doc
                    .block_by_index(*index)
                    .and_then(|b| tab.editor.block_rects.get(&b.id))
                    .is_some_and(|r| r[3] > tab.editor.viewport_rect[3]))
        {
            tab.editor.find.remembered = true;
            self.kb.remember_position(pane);
        }
        let Some(tab) = self.kb.pane_active_tab(pane) else {
            return;
        };
        let find = &tab.editor.find;
        if let Some((index, _)) = find.matches.get(find.active)
            && let Some(block) = tab.editor.doc.block_by_index(*index)
        {
            if find.show_list {
                tx.scroll_into_view_in(
                    format!("kb-find-results-{pane}"),
                    format!("kb-find-hit-{pane}-{}", find.active),
                );
            }
            tx.scroll_center_highlight_unless_visible_in_instant(
                format!("kb-p{pane}-{}-viewport", tab.id),
                block_row_key(pane, &tab.id, block.id),
                ACTIVE_HIT,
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

#[derive(Clone, Copy)]
enum Action {
    Case,
    Headings,
    List,
    Clear,
}

fn change(s: &mut DesktopState, pane: usize, action: Action, tx: &mut Tx) {
    let Some(tab) = s.kb.pane_active_tab_mut(pane) else {
        return;
    };
    let find = &mut tab.editor.find;
    if find.composing() {
        return;
    }
    match action {
        Action::Case => find.match_case = !find.match_case,
        Action::Headings => find.headings_only = !find.headings_only,
        Action::Clear => {
            find.query.replace_text("");
            find.show_list = false;
        }
        Action::List => {
            find.show_list = !find.show_list;
            if find.show_list {
                tx.scroll_into_view_in(
                    format!("kb-find-results-{pane}"),
                    format!("kb-find-hit-{pane}-{}", find.active),
                );
            }
        }
    }
    if !matches!(action, Action::List) {
        s.kb_change_find(pane, tx);
    }
    tx.focus(input_key(pane), false);
    tx.instant();
}

fn chip(key: String, title: &str, hint: &str, on: bool, t: &PigcodeTheme) -> El {
    super::chrome::control(
        el().key(key)
            .role("button")
            .label(hint)
            .help(hint)
            .h(26.)
            .px(7.)
            .center()
            .child(text(title.to_string()).font(t.ty_caption).color(if on {
                t.text_primary
            } else {
                t.text_secondary
            })),
        on,
        t,
    )
}

fn filters(pane: usize, tab: &KbTabState, t: &PigcodeTheme) -> El {
    let find = &tab.editor.find;
    let mut buttons = row()
        .key(format!("kb-find-filters-{pane}"))
        .gap(3.)
        .center_y();
    for (key, title, hint, option, selected) in [
        ("case", "Aa", "区分大小写", Action::Case, find.match_case),
        (
            "heading",
            "仅标题",
            "仅在本篇的章节标题中查找",
            Action::Headings,
            find.headings_only,
        ),
    ] {
        buttons = buttons.child(super::chrome::control(
            el().key(format!("kb-find-{key}-{pane}"))
                .role("button")
                .checked(selected)
                .label(hint)
                .help(hint)
                .h(25.)
                .px(7.)
                .center()
                .child(text(title).font(t.ty_caption).color(if selected {
                    t.text_primary
                } else {
                    t.text_secondary
                }))
                .on_press_tx(move |s: &mut DesktopState, tx| change(s, pane, option, tx)),
            selected,
            t,
        ));
    }
    buttons = buttons.child(el().w(1.).h(13.).mx(3.).fill(t.hairline).a11y_hidden());
    if replace::allowed(tab) {
        buttons = buttons.child(
            chip(
                format!("kb-find-replace-{pane}"),
                "替换",
                "查找和替换",
                find.replacement.is_some(),
                t,
            )
            .checked(find.replacement.is_some())
            .on_press_tx(move |s: &mut DesktopState, tx| s.kb_toggle_replacement(pane, tx)),
        );
    }
    buttons.child(
        chip(
            format!("kb-find-line-jump-{pane}"),
            "行号",
            if cfg!(target_os = "macos") {
                "跳到行 (⌘L)"
            } else {
                "跳到行 (Ctrl+L)"
            },
            false,
            t,
        )
        .on_press_tx(move |s: &mut DesktopState, tx| {
            s.kb_open_line(pane, tx);
        }),
    )
}

fn preview(tab: &KbTabState, pane: usize, pos: usize, t: &PigcodeTheme) -> El {
    let find = &tab.editor.find;
    let Some((index, range)) = find.matches.get(pos) else {
        return el();
    };
    let doc = &tab.editor.doc;
    let Some(block) = doc.block_by_index(*index) else {
        return el();
    };
    let raw = &block.raw;
    let marker_end = match &block.kind {
        pigcode_kb::BlockKind::Heading { marker_range, .. } => marker_range.end,
        pigcode_kb::BlockKind::ListItem { prefix_range, .. } => prefix_range.end,
        _ => 0,
    };
    let start_of_text = if range.start >= marker_end {
        marker_end
    } else {
        0
    };
    let before = raw[..range.start]
        .char_indices()
        .rev()
        .nth(10)
        .map_or(0, |(i, _)| i)
        .max(start_of_text);
    let end = raw[range.end..]
        .char_indices()
        .nth(48)
        .map_or(raw.len(), |(i, _)| i + range.end);
    let prefix = if before == start_of_text { "" } else { "…" };
    let plain = format!(
        "{prefix}{}{}",
        raw[before..end].replace(['\n', '\r'], " "),
        if end < raw.len() { "…" } else { "" }
    );
    let start = prefix.len() + range.start - before;
    let highlight = rune::TextHighlight::new(
        start..start + range.len(),
        t.warning.alpha(if t.dark { 0.30 } else { 0.20 }),
    )
    .radius(2.);
    let headings = doc.heading_indices();
    let section = headings
        .partition_point(|i| i <= index)
        .checked_sub(1)
        .and_then(|i| doc.block_by_index(headings[i]))
        .filter(|heading| heading.id != block.id)
        .map(|heading| super::chrome::excerpt(heading.raw.trim_start_matches('#').trim()));
    let selected = pos == find.active;
    let source_line = doc
        .source_line(pigcode_kb::DocPos::new(block.id, range.start))
        .unwrap_or(1);
    let row = row()
        .role("button")
        .key(format!("kb-find-hit-{pane}-{pos}"))
        .checked(selected)
        .label(format!(
            "定位第 {} 处，第 {source_line} 行 {plain}",
            pos + 1
        ))
        .help(plain.clone())
        .w_full()
        .h(32.)
        .px(9.)
        .center_y()
        .gap(9.)
        .child(
            text(format!("{source_line} 行"))
                .font(t.ty_small)
                .color(t.text_muted)
                .w(if doc.source_line_count() >= 1000 {
                    57.
                } else {
                    41.
                })
                .truncate(),
        )
        .child(
            text(plain)
                .font(t.ty_caption)
                .color(t.text_primary)
                .text_highlight(highlight)
                .grow(1.)
                .min_w(0.)
                .truncate(),
        )
        .children(section.map(|s| {
            text(s)
                .font(t.ty_small)
                .color(t.text_secondary)
                .max_w(124.)
                .min_w(0.)
                .shrink()
                .truncate()
        }))
        .on_press_tx(move |s: &mut DesktopState, tx| {
            if let Some(tab) = s.kb.pane_active_tab_mut(pane) {
                let find = &mut tab.editor.find;
                if pos >= find.matches.len() {
                    return;
                }
                find.active = pos;
                find.show_list = false;
            }
            s.kb_reveal_find(pane, tx);
            tx.focus(input_key(pane), false);
            tx.instant();
        });
    super::chrome::control(row, selected, t)
}

/// Keep dense searches cheap: build snippets only for rows in view.
fn results(pane: usize, find: &NoteFind, t: &PigcodeTheme) -> El {
    let count = find.matches.len();
    let theme = t.clone();
    let list = rune::col()
        .key(format!("kb-find-content-{pane}"))
        .w_full()
        .growth(rune::GrowthSpec::default())
        .virtual_rows(
            count,
            32.,
            move |_: &DesktopState, i| std::borrow::Cow::Owned(format!("kb-find-hit-{pane}-{i}")),
            move |s: &DesktopState, i| {
                s.kb.pane_active_tab(pane)
                    .map_or_else(el, |tab| preview(tab, pane, i, &theme))
            },
        )
        // Match rows always use ordinal keys, independent of the query.
        .virtual_rows_version(pane)
        .virtual_rows_append_only()
        .virtual_selected_row(Some(format!("kb-find-hit-{pane}-{}", find.active).as_str()))
        .reveal_selected(true)
        .virtual_overscan(0.35, 0.3);
    rune::col()
        .key(format!("kb-find-results-{pane}"))
        .w_full()
        .px(10.)
        .h(32. * count.min(4) as f32)
        .shrink()
        .min_h(0.)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .child(list)
}
pub(super) fn bar(pane: usize, tab: &KbTabState, width: f32, t: &PigcodeTheme) -> El {
    let find = &tab.editor.find;
    let count = find.matches.len();
    if let Some(jump) = find.jump.as_ref() {
        return line::bar(pane, tab, jump, t);
    }
    let key = format!("kb-find-bar-{pane}");
    if find.show_list || find.replacement.is_some() || find.query.focused {
        return find_bar(pane, tab, width, t).key(key);
    }
    // The article is taking input. Do not rebuild an idle toolbar on every
    // keystroke. Only its count and cursor depend on document matches.
    let palette = (
        t.dark,
        t.pointer_cursor,
        t.ty_caption,
        t.ty_small,
        t.ty_ui,
        t.text_primary,
        t.text_secondary,
        t.text_muted,
        t.hover,
        t.selected,
        t.surface_active,
        t.hairline,
    );
    let state = (
        &tab.id,
        &find.query,
        find.match_case,
        find.headings_only,
        count,
        find.active,
        replace::allowed(tab),
        width.to_bits(),
        palette,
    );
    rune::memo(key, state, || find_bar(pane, tab, width, t))
}

fn find_bar(pane: usize, tab: &KbTabState, width: f32, t: &PigcodeTheme) -> El {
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
        .key(input_key(pane))
        .focus_return("kb-workspace-root");
    let compact = width < 590.;
    let when_matched = |widget: El| {
        if count == 0 {
            widget.aria_disabled(true).opacity(0.36).inert()
        } else {
            widget
        }
    };
    let clear = || {
        super::chrome::control(
            el().key(format!("kb-find-clear-{pane}"))
                .role("button")
                .label("清空查找")
                .help("清空查找")
                .h(24.)
                .px(6.)
                .center()
                .child(text("清空").font(t.ty_small).color(t.text_secondary))
                .on_press_tx(move |s: &mut DesktopState, tx| change(s, pane, Action::Clear, tx)),
            false,
            t,
        )
    };
    let toggle = super::chrome::toolbar_button(
        format!("kb-find-list-{pane}"),
        if find.show_list {
            "收起匹配列表"
        } else {
            "展开匹配列表"
        },
        &super::ICON_OUTLINE,
        find.show_list,
        t,
    )
    .checked(find.show_list)
    .on_press_tx(move |s: &mut DesktopState, tx| change(s, pane, Action::List, tx));
    let controls = row()
        .key(format!("kb-find-controls-{pane}"))
        .w_full()
        .h(40.)
        .px(if compact { 7. } else { 13. })
        .gap(4.)
        .center_y()
        .child(
            icon(&icons::SEARCH, 13.)
                .key(format!("kb-find-icon-{pane}"))
                .color(t.text_muted)
                .a11y_hidden(),
        )
        .child(
            el().key(format!("kb-find-field-{pane}"))
                .grow(1.)
                .shrink()
                .min_w(0.)
                .child(input),
        )
        .children((!find.query.text.is_empty() && !compact).then(clear))
        .children((!compact).then(|| filters(pane, tab, t)))
        .child(
            text(counter)
                .key(format!("kb-find-counter-{pane}"))
                .ml(if compact { 0. } else { 5. })
                .font(t.ty_caption)
                .color(t.text_secondary)
                .min_w(0.)
                .shrink()
                .truncate(),
        )
        .child(when_matched(
            action(
                format!("kb-find-previous-{pane}"),
                "上一处 (Shift+Enter)",
                &icons::CHEVRON_UP,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_step_find(pane, true, tx);
            }),
        ))
        .child(when_matched(
            action(
                format!("kb-find-next-{pane}"),
                "下一处 (Enter)",
                &icons::CHEVRON_DOWN,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_step_find(pane, false, tx);
            }),
        ))
        .child(when_matched(toggle))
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
        );
    rune::col()
        .w_full()
        .shrink()
        .min_h(0.)
        .child(controls)
        .children(compact.then(|| {
            row()
                .key(format!("kb-find-options-{pane}"))
                .w_full()
                .px(8.)
                .pb(5.)
                .center_y()
                .child(filters(pane, tab, t))
                .child(el().key(format!("kb-find-spacer-{pane}")).grow(1.))
                .children((!find.query.text.is_empty()).then(clear))
        }))
        .children(
            find.replacement
                .as_ref()
                .filter(|_| replace::allowed(tab))
                .map(|r| replace::bar(pane, tab, r, width, t)),
        )
        .children((find.show_list && count > 0).then(|| results(pane, find, t)))
        .child(
            hairline(t.hairline)
                .key(format!("kb-find-line-{pane}"))
                .w_full()
                .a11y_hidden(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_a_heading_keeps_the_filtered_results_live() {
        let mut doc = DocumentBuffer::from_markdown("# 概览\n\n发布\n\n## 发布");
        let mut find = NoteFind {
            open: true,
            headings_only: true,
            ..Default::default()
        };
        find.query.replace_text("发布");
        find.refresh(&doc);
        assert_eq!(find.matches.len(), 1);
        let v = doc.version();
        doc.replace_block_raw(doc.blocks()[0].id, "# 发布概览", None)
            .unwrap();
        let index = doc.single_block_edit_since(v).unwrap();
        find.update_rows(&doc, index..index + 1, index..index + 1);
        assert_eq!(find.matches.len(), 2);
        assert_eq!(find.active, 1);
        assert_eq!(find.matches[1].0, *doc.heading_indices().last().unwrap());
    }

    #[test]
    fn incremental_search_tracks_edits_before_the_current_hit_and_undo() {
        let mut doc = DocumentBuffer::from_markdown("# 计划\n\nAPI 🚀\n\n校对\n\n检查 api");
        let mut find = NoteFind {
            open: true,
            ..Default::default()
        };
        find.query.replace_text("API");
        find.refresh(&doc);
        assert_eq!(find.matches.len(), 2);
        find.step(true);
        let chosen = find.matches[1].clone();
        let (index, id) = doc
            .blocks()
            .iter()
            .enumerate()
            .find(|(_, b)| b.raw.starts_with("校对"))
            .map(|(i, b)| (i, b.id))
            .unwrap();
        let check = |doc: &DocumentBuffer, find: &NoteFind| {
            let mut fresh = NoteFind {
                open: true,
                ..Default::default()
            };
            fresh.query.replace_text("API");
            fresh.refresh(doc);
            assert_eq!(find.matches, fresh.matches);
            assert_eq!(find.matches[find.active], chosen);
        };
        for replacement in ["校对 Api-api 🚀", "无", "API", "接口 API api API"] {
            doc.replace_block_raw(id, replacement, None).unwrap();
            find.update_rows(&doc, index..index + 1, index..index + 1);
            check(&doc, &find);
        }
        doc.undo();
        find.update_rows(&doc, index..index + 1, index..index + 1);
        check(&doc, &find);
        doc.redo();
        find.update_rows(&doc, index..index + 1, index..index + 1);
        check(&doc, &find);
        let last = chosen.0;
        doc.replace_block_raw(doc.blocks()[last].id, "已删除命中", None)
            .unwrap();
        find.update_rows(&doc, last..last + 1, last..last + 1);
        assert_eq!(find.active + 1, find.matches.len());
    }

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
