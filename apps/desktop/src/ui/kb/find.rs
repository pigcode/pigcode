//! In-note find. Match against the current buffer, including unsaved text.
//! Byte ranges use the same Unicode matching rules as the file viewer.

mod compare;
mod line;
mod matching;
mod original;
mod replace;
mod section;
mod writing;
pub(super) use compare::FindTarget;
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

pub(super) const CONTROLS_HEIGHT: f32 = 40.;
pub(super) const ACTIVE_HIT: &str = "kb-find-active-hit";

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
    origin: Option<writing::Origin>,
    section: Option<section::Section>,
    pending_reveal: bool,
    pub(super) return_writer: Option<String>,
    reader_compact: bool,
    jump: Option<line::LineQuery>,
    replacement: Option<replace::Replacement>,
    pub(super) line_mark: Option<(usize, Range<usize>)>,
}

impl NoteFind {
    pub(super) fn is_live(&self) -> bool {
        self.open && self.jump.is_none() && !self.query.text.is_empty()
    }

    pub(super) fn composing(&self) -> bool {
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

    /// A width change can wrap text above the active hit. Keep only a
    /// result the user was actually looking at; never chase a result
    /// they manually scrolled away from, or a remembered query.
    pub(super) fn reflow_target(&self, tab: &KbTabState) -> Option<pigcode_kb::BlockId> {
        let ed = &tab.editor;
        if !self.is_live()
            || self.pending_reveal
            || ed.active_edit.focused
            || ed.pending_anchor.is_some()
        {
            return None;
        }
        ed.visible_row(self.selected_block()?)
    }

    pub(super) fn cancel_confirmation(&mut self) {
        if let Some(replace) = self.replacement.as_mut() {
            replace.clear_feedback();
        }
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

    pub(super) fn close(&mut self) {
        self.return_writer = None;
        self.reader_compact = false;
        self.jump = None;
        self.line_mark = None;
        self.replacement = None;
        self.open = false;
        self.show_list = false;
        self.remembered = false;
        self.origin = None;
        self.section = None;
        self.pending_reveal = false;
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
        let from_editor = !editor.find.open || editor.active_edit.focused;
        editor.find.reader_compact = false;
        if from_editor {
            editor.find.origin = writing::Origin::capture(editor);
        }
        let selected = editor.active_edit.selected();
        let use_selection = from_editor
            && !selected.is_empty()
            && !selected.contains(['\n', '\r'])
            && editor
                .active_block
                .and_then(|bid| editor.doc.block_index(bid))
                .is_some_and(|i| editor.visible_block_range.contains(&i));
        if use_selection {
            editor.find.query.replace_text(selected.to_owned());
        }
        editor.find.jump = None;
        editor.find.open = true;
        editor
            .find
            .query
            .set_selection(0, editor.find.query.text.len());
        editor.find.refresh(&editor.doc);
        if from_editor {
            editor.find.choose_near_origin(&editor.doc);
            // Reopening the bar selects the previous query for editing.
            // Do not scroll to a stale match before the user acts.
            editor.find.pending_reveal = !use_selection
                && editor
                    .find
                    .selected_block()
                    .is_some_and(|i| !editor.visible_block_range.contains(&i));
        }
        self.kb.active_pane = pane;
        tx.focus_when_shown(input_key(pane), false);
        if use_selection {
            self.kb_reveal_find(pane, tx);
        }
        true
    }

    pub(crate) fn kb_close_find(&mut self, pane: usize, tx: &mut Tx) -> bool {
        self.kb_dismiss_find(pane, true, tx)
    }

    pub(super) fn kb_change_find(&mut self, pane: usize, tx: &mut Tx) {
        self.kb_record_input();
        let Some(tab) = self.kb.pane_active_tab_mut(pane) else {
            return;
        };
        if tab.editor.find.query.preedit().is_some() {
            return;
        }
        tab.editor.find.refresh(&tab.editor.doc);
        tab.editor.find.choose_near_origin(&tab.editor.doc);
        tab.editor.find.pending_reveal = false;
        self.kb_reveal_find(pane, tx);
    }

    pub(crate) fn kb_step_find(&mut self, pane: usize, backwards: bool, tx: &mut Tx) -> bool {
        let pane = self.kb_find_destination(pane);
        let Some(tab) = self.kb.pane_active_tab_mut(pane) else {
            return false;
        };
        if !tab.editor.find.is_live()
            || tab.editor.find.composing()
            || tab.editor.active_edit.preedit().is_some()
            || tab
                .editor
                .active_table_cell
                .as_ref()
                .is_some_and(|c| c.edit.preedit().is_some())
        {
            return false;
        }
        if !std::mem::take(&mut tab.editor.find.pending_reveal) {
            tab.editor.find.step(backwards);
        }
        if tab.editor.active_edit.focused && !tab.editor.find.matches.is_empty() {
            if self.kb_edit_find_hit(pane, tx) {
                return true;
            }
            // A rich table has no editable paragraph at the hit. Do not
            // leave the caret connected to an off-screen paragraph.
            tx.focus_when_shown(input_key(pane), false);
        }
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
            let viewport = format!("kb-p{pane}-{}-viewport", tab.id);
            let row = block_row_key(pane, &tab.id, block.id);
            if find.summary(tab) {
                // The reader is for context. Show some text on both sides
                // even when the match just fits at the bottom of a pane.
                tx.scroll_center_highlight_in_instant(viewport, row, ACTIVE_HIT);
            } else {
                tx.scroll_center_highlight_unless_visible_in_instant(viewport, row, ACTIVE_HIT);
            }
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
    Section,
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
        Action::Section => find.toggle_section(&tab.editor.doc),
        Action::Clear => {
            find.query.replace_text("");
            find.show_list = false;
        }
        Action::List => {
            find.reader_compact = false;
            find.show_list = !find.show_list;
            if find.show_list {
                find.pending_reveal = false;
                s.kb_focus_pane(pane);
                s.kb_reveal_find(pane, tx);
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

fn filters(pane: usize, tab: &KbTabState, narrow: bool, t: &PigcodeTheme) -> El {
    let pad = if narrow { 4. } else { 7. };
    let find = &tab.editor.find;
    let mut buttons = row()
        .key(format!("kb-find-filters-{pane}"))
        .gap(if narrow { 1. } else { 3. })
        .center_y();
    for (key, title, hint, option, selected) in [
        ("case", "Aa", "区分大小写", Action::Case, find.match_case),
        (
            "heading",
            if narrow { "标题" } else { "仅标题" },
            "仅在章节标题中查找",
            Action::Headings,
            find.headings_only,
        ),
    ] {
        buttons = buttons.child(
            chip(format!("kb-find-{key}-{pane}"), title, hint, selected, t)
                .px(pad)
                .checked(selected)
                .on_press_tx(move |s: &mut DesktopState, tx| change(s, pane, option, tx)),
        );
    }
    let doc = &tab.editor.doc;
    if find.section.is_some() || find.section_target(doc).is_some() {
        let selected = find.section.is_some();
        let valid = find.section.as_ref().is_none_or(|s| s.title(doc).is_some());
        let hint = match &find.section {
            Some(section) => section.title(doc).map_or_else(
                || "原章节已变更，点此恢复全文查找".to_string(),
                |title| format!("仅查找「{title}」及其子章节，点此恢复全文查找"),
            ),
            None => "仅在光标所在章节及其子章节中查找和替换".into(),
        };
        buttons = buttons.child(
            chip(
                format!("kb-find-section-{pane}"),
                if valid { "本节" } else { "范围失效" },
                &hint,
                selected,
                t,
            )
            .px(pad)
            .checked(selected)
            .on_press_tx(move |s: &mut DesktopState, tx| change(s, pane, Action::Section, tx)),
        );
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
            .px(pad)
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
        .px(pad)
        .on_press_tx(move |s: &mut DesktopState, tx| {
            s.kb_open_line(pane, tx);
        }),
    )
}

fn choose_hit(s: &mut DesktopState, pane: usize, pos: usize, beside: bool, tx: &mut Tx) {
    let Some(tab) = s.kb.pane_active_tab_mut(pane) else {
        return;
    };
    let find = &mut tab.editor.find;
    if find.composing() || pos >= find.matches.len() {
        return;
    }
    find.active = pos;
    find.pending_reveal = false;
    if beside && tab.editor.find.can_compare(tab) {
        s.kb_compare_hit(pane, tx);
        return;
    }
    tab.editor.find.show_list = false;
    s.kb_reveal_find(pane, tx);
    tx.focus(input_key(pane), false);
    tx.instant();
}

fn preview(tab: &KbTabState, pane: usize, pos: usize, show_section: bool, t: &PigcodeTheme) -> El {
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
        .nth(if show_section { 10 } else { 5 })
        .map_or(0, |(i, _)| i)
        .max(start_of_text);
    let end = raw[range.end..]
        .char_indices()
        .nth(48)
        .map_or(raw.len(), |(i, _)| i + range.end);
    let prefix = if before == start_of_text { "" } else { "…" };
    let mut plain = format!(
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
    let snippet_end = plain.len();
    let section = match headings.binary_search(index) {
        Ok(ord) => {
            let path = super::inspector::find_heading_path(tab, ord, show_section);
            if !path.is_empty() {
                plain.push_str(" · ");
                plain.push_str(&path);
            }
            None
        }
        Err(n) if n > 0 && show_section => doc
            .block_by_index(headings[n - 1])
            .map(|heading| super::chrome::excerpt(heading.raw.trim_start_matches('#').trim())),
        _ => None,
    };
    let snippet = if plain.len() == snippet_end {
        text(plain.clone())
    } else {
        text(plain.clone()).spans(vec![
            rune::Span::new(snippet_end, plain.len()).color(t.text_secondary),
        ])
    };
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
            snippet
                .help_when_truncated(plain)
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
        .children(find.can_compare(tab).then(|| {
            super::chrome::toolbar_button(
                format!("kb-find-beside-{pane}-{pos}"),
                &format!("在另一侧对照第 {} 处，第 {source_line} 行", pos + 1),
                &super::ICON_SPLIT_H,
                false,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| choose_hit(s, pane, pos, true, tx))
        }))
        .on_press_tx(move |s: &mut DesktopState, tx| {
            choose_hit(s, pane, pos, tx.mods().cmd || tx.mods().ctrl, tx)
        });
    super::chrome::control(row, selected, t)
}

/// Keep dense searches cheap: build snippets only for rows in view.
const COMPACT_WIDTH: f32 = 684.;
const HIT_HEIGHT: f32 = 32.;

pub(super) fn extra_toolbar_height(width: f32) -> f32 {
    // Reserve space for wrapped filters and the second line of a compact
    // replace confirmation, including when the user resizes mid-operation.
    if width < 590. {
        65.
    } else if width < COMPACT_WIDTH {
        31.
    } else {
        0.
    }
}

fn results(pane: usize, find: &NoteFind, width: f32, visible: usize, t: &PigcodeTheme) -> El {
    let show_section = width >= 480.;
    let count = find.matches.len();
    let theme = t.clone();
    let list = rune::col()
        .key(format!("kb-find-content-{pane}"))
        .w_full()
        .growth(rune::GrowthSpec::default())
        .virtual_rows(
            count,
            HIT_HEIGHT,
            move |_: &DesktopState, i| std::borrow::Cow::Owned(format!("kb-find-hit-{pane}-{i}")),
            move |s: &DesktopState, i| {
                s.kb.pane_active_tab(pane)
                    .map_or_else(el, |tab| preview(tab, pane, i, show_section, &theme))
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
        .h(HIT_HEIGHT * count.min(visible) as f32)
        .shrink()
        .min_h(0.)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .child(list)
}
pub(super) fn bar(
    pane: usize,
    tab: &KbTabState,
    (width, height): (f32, f32),
    original: bool,
    t: &PigcodeTheme,
) -> El {
    let find = &tab.editor.find;
    let count = find.matches.len();
    if let Some(jump) = find.jump.as_ref() {
        return line::bar(pane, tab, jump, t);
    }
    let key = format!("kb-find-bar-{pane}");
    let reserved = super::chrome::BAR_HEIGHT
        + 2.
        + CONTROLS_HEIGHT
        + extra_toolbar_height(width)
        + if find.replacement.is_some() { 36. } else { 0. };
    let rows = (((height - reserved - 40.) / HIT_HEIGHT).floor() as usize).min(4);
    if find.show_list || find.replacement.is_some() || find.query.focused {
        return find_bar(pane, tab, width, rows, original, t).key(key);
    }
    // The article is taking input. Do not rebuild an idle toolbar on every
    // keystroke. Include the live section, resume and editing affordances.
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
        (t.surface_active, t.field_bg),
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
        (
            find.resume_line(tab),
            find.edit_target(tab).is_some(),
            find.section_target(&tab.editor.doc),
            find.section.as_ref().map(|s| s.title(&tab.editor.doc)),
        ),
        (
            width.to_bits(),
            rows,
            find.reader_compact,
            original,
            find.can_compare(tab),
            matches!(tab.reference, Some(super::state::Reference::Search)),
        ),
        palette,
    );
    rune::memo(key, state, || find_bar(pane, tab, width, rows, original, t))
}

fn find_bar(
    pane: usize,
    tab: &KbTabState,
    width: f32,
    rows: usize,
    original: bool,
    t: &PigcodeTheme,
) -> El {
    let find = &tab.editor.find;
    let count = find.matches.len();
    let counter = if find.query.text.is_empty() {
        String::new()
    } else if count == 0 {
        if find.section.is_some() {
            "本节无匹配".into()
        } else if find.headings_only {
            "标题无匹配".into()
        } else {
            "无匹配".into()
        }
    } else {
        format!("{} / {count}", find.active + 1)
    };
    let input = || {
        TextInput::new(&find.query)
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
                Key::Enter if ev.mods.shift && (ev.mods.cmd || ev.mods.ctrl) => {
                    s.kb_compare_hit(pane, tx);
                    true
                }
                Key::Enter if ev.mods.cmd || ev.mods.ctrl => {
                    s.kb_edit_original(pane, tx) || s.kb_edit_find_hit(pane, tx)
                }
                Key::Enter => s.kb_step_find(pane, ev.mods.shift, tx),
                Key::Escape => s.kb_close_find(pane, tx),
                _ => false,
            })
            .build(&t.kit)
            .key(input_key(pane))
            .focus_return("kb-workspace-root")
    };
    let reference = matches!(tab.reference, Some(super::state::Reference::Search));
    let summary = find.summary(tab);
    let (previous, next) = if reference && cfg!(target_os = "macos") {
        ("上一处 (⌘⇧G)", "下一处 (⌘G)")
    } else if reference {
        ("上一处 (Ctrl+Shift+G)", "下一处 (Ctrl+G)")
    } else {
        ("上一处 (Shift+Enter)", "下一处 (Enter)")
    };
    let resume = find.resume_line(tab);
    let editable = find.edit_target(tab).is_some();
    // The result changing line must not push the article down mid-query.
    let compact = width < COMPACT_WIDTH;
    let narrow = width < 420.;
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
                .px(if narrow { 4. } else { 6. })
                .center()
                .child(text("清空").font(t.ty_small).color(t.text_secondary))
                .on_press_tx(move |s: &mut DesktopState, tx| change(s, pane, Action::Clear, tx)),
            false,
            t,
        )
    };
    let toggle = super::chrome::toolbar_button(
        format!("kb-find-list-{pane}"),
        if rows == 0 {
            "拉高窗格可展开匹配列表"
        } else if find.show_list {
            "收起匹配列表"
        } else {
            "展开匹配列表"
        },
        &super::ICON_OUTLINE,
        rows > 0 && find.show_list,
        t,
    )
    .checked(rows > 0 && find.show_list)
    .on_press_tx(move |s: &mut DesktopState, tx| change(s, pane, Action::List, tx));
    let write = || {
        let label = if cfg!(target_os = "macos") {
            "到此编辑 (⌘Enter)"
        } else {
            "到此编辑 (Ctrl+Enter)"
        };
        let button = if narrow {
            action(format!("kb-find-edit-{pane}"), label, &icons::PENCIL, t)
        } else {
            chip(format!("kb-find-edit-{pane}"), "到此编辑", label, false, t)
        };
        button.on_press_tx(move |s: &mut DesktopState, tx| {
            s.kb_edit_find_hit(pane, tx);
        })
    };
    let compare = || {
        let label = if cfg!(target_os = "macos") {
            "在另一侧对照当前结果 (⌘⇧Enter)"
        } else {
            "在另一侧对照当前结果 (Ctrl+Shift+Enter)"
        };
        let key = format!("kb-find-compare-{pane}");
        let button = if narrow || (!compact && width < 744.) {
            action(key, label, &super::ICON_SPLIT_H, t)
        } else {
            chip(key, "对照", label, false, t)
        };
        button.on_press_tx(move |s: &mut DesktopState, tx| {
            s.kb_compare_hit(pane, tx);
        })
    };
    let back = |line: usize| {
        let label = format!("回到第 {line} 行继续写作 (Esc)");
        let title = format!("回到 {line} 行");
        let button = if narrow {
            super::chrome::toolbar_button(
                format!("kb-find-resume-{pane}"),
                &label,
                &icons::UNDO,
                false,
                t,
            )
        } else {
            chip(format!("kb-find-resume-{pane}"), &title, &label, false, t)
        };
        button.on_press_tx(move |s: &mut DesktopState, tx| {
            s.kb_close_find(pane, tx);
        })
    };
    let field = row()
        .key(format!("kb-find-field-{pane}"))
        .grow(1.)
        .min_w(0.)
        .shrink()
        .center_y()
        .h(28.)
        .gap(5.)
        .px(7.)
        .radius(7.)
        .fill(t.field_bg)
        .child(
            icon(&icons::SEARCH, 13.)
                .key(format!("kb-find-icon-{pane}"))
                .color(t.text_muted)
                .a11y_hidden(),
        );
    let field = if summary {
        compare::reader_field(field, tab, pane, t)
    } else {
        field
            .child(el().grow(1.).shrink().min_w(0.).child(input()))
            .children((!find.query.text.is_empty() && !narrow).then(clear))
    };
    let controls = row()
        .key(format!("kb-find-controls-{pane}"))
        .w_full()
        .h(CONTROLS_HEIGHT)
        .px(if width < 318. {
            4.
        } else if compact {
            7.
        } else {
            11.
        })
        .gap(if width < 318. {
            0.
        } else if narrow {
            1.
        } else {
            3.
        })
        .center_y()
        .child(field)
        .children((!compact && !summary).then(|| filters(pane, tab, narrow, t)))
        .children(resume.filter(|_| !compact).map(back))
        .children((editable && !compact).then(write))
        .children(find.can_compare(tab).then(compare))
        .children(original.then(|| original::button(pane, narrow, t)))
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
                previous,
                &icons::CHEVRON_UP,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_step_find(pane, true, tx);
                if summary && s.kb.active_pane != pane {
                    s.kb_refocus_writer(tx);
                }
            }),
        ))
        .child(when_matched(
            if summary && count > 1 && width >= 420. {
                compare::next_button(pane, next, t)
            } else {
                action(
                    format!("kb-find-next-{pane}"),
                    next,
                    &icons::CHEVRON_DOWN,
                    t,
                )
            }
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_step_find(pane, false, tx);
                if summary && s.kb.active_pane != pane {
                    s.kb_refocus_writer(tx);
                }
            }),
        ))
        .child(if rows == 0 {
            toggle.aria_disabled(true).opacity(0.4).inert()
        } else {
            when_matched(toggle)
        })
        .child(
            action(
                format!("kb-find-close-{pane}"),
                "关闭查找，留在当前位置",
                &icons::CLOSE,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_dismiss_find(pane, false, tx);
                if summary && s.kb.active_pane != pane {
                    s.kb_refocus_writer(tx);
                }
            }),
        );
    rune::col()
        .w_full()
        .shrink()
        .min_h(0.)
        .child(controls)
        .children((compact && !summary).then(|| {
            row()
                .key(format!("kb-find-options-{pane}"))
                .w_full()
                .px(8.)
                .pb(5.)
                .center_y()
                .child(filters(pane, tab, narrow, t))
                .child(el().key(format!("kb-find-spacer-{pane}")).grow(1.))
                .children((narrow && !find.query.text.is_empty()).then(clear))
                .children(resume.map(back))
                .children(editable.then(write))
        }))
        .children(
            find.replacement
                .as_ref()
                .filter(|_| replace::allowed(tab))
                .map(|r| replace::bar(pane, tab, r, width, t)),
        )
        .children(
            (rows > 0 && find.show_list && count > 0).then(|| results(pane, find, width, rows, t)),
        )
        .child(
            hairline(t.hairline)
                .key(format!("kb-find-line-{pane}"))
                .w_full()
                .a11y_hidden(),
        )
}
