//! Replacement uses the same raw Markdown ranges as highlighting. A batch
//! reparses one contiguous window, even when all ten thousand rows match.
use super::*;
use pigcode_kb::{DocPos, DocSelection, ViewMode};

#[derive(Default)]
pub(super) struct Replacement {
    pub(super) input: TextEdit,
    pub(super) confirm: Option<Preview>,
    undo: Option<Undo>,
    status: String,
}

struct Undo {
    version: u64,
    ordinal: usize,
    origin: Option<writing::SavedOrigin>,
}

pub(super) struct Preview {
    version: u64,
    count: usize,
    to: String,
    impact: String,
}

impl Replacement {
    pub(super) fn clear_feedback(&mut self) {
        self.confirm = None;
        self.undo = None;
        self.status.clear();
    }
}

pub(super) fn allowed(tab: &KbTabState) -> bool {
    tab.kind == KbTabKind::Note
        && tab.editor.view_mode != ViewMode::Reading
        && tab.conflict.is_none()
        && !tab.renaming()
}

pub(super) fn input(pane: usize) -> String {
    format!("kb-replace-input-{pane}")
}

struct Rewrite {
    selection: DocSelection,
    text: String,
    count: usize,
}

fn rewrite(doc: &DocumentBuffer, hits: &[(usize, Range<usize>)], to: &str) -> Option<Rewrite> {
    let &(start, ref first) = hits.first()?;
    let &(end, ref last) = hits.last()?;
    let selection = DocSelection::new(
        DocPos::new(doc.blocks().get(start)?.id, first.start),
        DocPos::new(doc.blocks().get(end)?.id, last.end),
    );
    let mut text = String::new();
    let mut row = start;
    let mut offset = first.start;
    let mut count = 0;
    for (i, range) in hits {
        while row < *i {
            text.push_str(doc.blocks()[row].raw.get(offset..)?);
            text.push('\n');
            offset = 0;
            row += 1;
        }
        let raw = &doc.blocks()[row].raw;
        if raw.get(range.clone())? != to {
            count += 1;
        }
        text.push_str(raw.get(offset..range.start)?);
        text.push_str(to);
        offset = range.end;
    }
    Some(Rewrite {
        selection,
        text,
        count,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Operation {
    Current,
    Preview,
    Confirm,
    Cancel,
    Undo,
}

impl DesktopState {
    pub(super) fn kb_toggle_replacement(&mut self, pane: usize, tx: &mut Tx) {
        let Some(tab) = self.kb.pane_active_tab_mut(pane).filter(|t| allowed(t)) else {
            return;
        };
        let f = &mut tab.editor.find;
        if !f.open || f.composing() {
            return;
        }
        if f.replacement.take().is_some() {
            tx.focus_when_shown(input_key(pane), false);
        } else {
            f.replacement = Some(Replacement::default());
            tx.focus_when_shown(input(pane), false);
        }
        tx.instant();
    }

    fn kb_replace_in_note(&mut self, pane: usize, op: Operation, tx: &mut Tx) {
        let Some(tab) = self.kb.pane_active_tab(pane).filter(|t| allowed(t)) else {
            return;
        };
        let ed = &tab.editor;
        if !ed.find.open
            || ed.find.jump.is_some()
            || ed.find.composing()
            || ed.active_edit.preedit().is_some()
            || ed
                .active_table_cell
                .as_ref()
                .is_some_and(|cell| cell.edit.preedit().is_some())
        {
            return;
        }
        let id = tab.id.clone();
        let version = ed.doc.version();
        self.kb_editor_flush_table_cell(&id);
        if self.kb_editor_sync_active_to_doc(&id) {
            self.kb_mark_tab_dirty(&id);
        }
        let ed = &mut self.kb.tab_by_id_mut(&id).unwrap().editor;
        let f = &mut ed.find;
        let Some(r) = f.replacement.as_mut() else {
            return;
        };
        tx.focus_when_shown(input(pane), false);
        tx.instant();
        if version != ed.doc.version() || op == Operation::Cancel {
            r.clear_feedback();
            return;
        }
        if op == Operation::Undo {
            let Some(undo) = r.undo.take() else {
                return;
            };
            if version != undo.version {
                return;
            }
            self.kb_editor_undo(pane, &id, tx);
            let ed = &mut self.kb.tab_by_id_mut(&id).unwrap().editor;
            if let Some(origin) = undo.origin {
                origin.restore(ed);
            }
            // The replacement field owns keyboard focus until explicitly
            // dismissed. A model-focused paragraph would override that.
            ed.active_edit.focused = false;
            ed.find.active = undo.ordinal.min(ed.find.matches.len().saturating_sub(1));
            self.kb_reveal_find(pane, tx);
            tx.focus_when_shown(input(pane), false);
            return;
        }
        if f.matches.is_empty() {
            return;
        }
        let to = &r.input.text;
        if op == Operation::Preview {
            let mut count = 0;
            let mut first = None;
            let mut last = None;
            let mut affects_heading = false;
            for (i, range) in &f.matches {
                let block = &ed.doc.blocks()[*i];
                if block.raw.get(range.clone()) == Some(to.as_str()) {
                    continue;
                }
                count += 1;
                let pos = DocPos::new(block.id, range.start);
                first.get_or_insert(pos);
                last = Some(pos);
                affects_heading |= matches!(block.kind, pigcode_kb::BlockKind::Heading { .. });
            }
            if count == 0 {
                r.clear_feedback();
                r.status = "内容相同，未修改".into();
                return;
            }
            // Resolve just the two endpoints even when a single code
            // fence contains thousands of matches.
            let line = |pos: Option<DocPos>| pos.and_then(|p| ed.doc.source_line(p)).unwrap_or(1);
            let (a, b) = (line(first), line(last));
            let mut impact = if a == b {
                format!("第 {a} 行")
            } else {
                format!("第 {a}–{b} 行内")
            };
            if affects_heading {
                impact.push_str(" · 修改标题可能使章节链接失效");
            }
            r.confirm = Some(Preview {
                version,
                count,
                impact,
                to: to.clone(),
            });
            return;
        }
        let all = op == Operation::Confirm;
        if all
            && r.confirm
                .as_ref()
                .is_none_or(|c| c.version != version || c.to != *to)
        {
            return;
        }
        let ordinal = f.active;
        let hits = if all {
            f.matches.as_slice()
        } else {
            &f.matches[ordinal..=ordinal]
        };
        let Some(edit) = rewrite(&ed.doc, hits, to) else {
            return;
        };
        if edit.count == 0 {
            r.clear_feedback();
            r.status = "内容相同，已跳过".into();
            f.step(false);
            self.kb_reveal_find(pane, tx);
            return;
        }
        let origin = writing::SavedOrigin::capture(ed);
        let Ok(next) = ed.doc.replace_found_range(edit.selection, &edit.text) else {
            return;
        };
        ed.find.origin = Some(writing::Origin::at(next));
        ed.active_block = None;
        ed.active_edit = Default::default();
        ed.active_table_cell = None;
        ed.popup_armed = false;
        ed.selection = Some(DocSelection::collapsed(next));
        ed.bump_structure();
        self.kb_mark_tab_dirty(&id);
        let ed = &mut self.kb.tab_by_id_mut(&id).unwrap().editor;
        let f = &mut ed.find;
        let row = ed.doc.block_index(next.block_id).unwrap_or_default();
        let next_hit = f
            .matches
            .partition_point(|(i, hit)| (*i, hit.start) < (row, next.utf8_offset));
        f.active = if all || next_hit == f.matches.len() {
            0
        } else {
            next_hit
        };
        if let Some(r) = f.replacement.as_mut() {
            r.confirm = None;
            r.undo = Some(Undo {
                version: ed.doc.version(),
                ordinal,
                origin,
            });
            r.status = format!("已替换 {} 处", edit.count);
        }
        self.kb_reveal_find(pane, tx);
    }
}

pub(super) fn bar(
    pane: usize,
    tab: &KbTabState,
    r: &Replacement,
    width: f32,
    t: &PigcodeTheme,
) -> El {
    let f = &tab.editor.find;
    let button = |key: &str, title: &str, help: &str, op: Operation| {
        let action = chip(
            format!("kb-replace-{key}-{pane}"),
            title,
            help,
            op == Operation::Confirm,
            t,
        )
        .on_press_tx(move |s: &mut DesktopState, tx| s.kb_replace_in_note(pane, op, tx));
        if f.composing()
            || (f.matches.is_empty() && matches!(op, Operation::Current | Operation::Preview))
        {
            action.aria_disabled(true).opacity(0.42).inert()
        } else {
            action
        }
    };
    let mut controls = row()
        .key(format!("kb-replace-row-{pane}"))
        .w_full()
        .px(if width < 590. { 8. } else { 13. })
        .pb(6.)
        .gap(4.)
        .center_y();
    if let Some(c) = &r.confirm {
        let scope = match (
            f.section.as_ref().and_then(|s| s.title(&tab.editor.doc)),
            f.headings_only,
        ) {
            (Some(name), true) => format!("「{name}」的标题中"),
            (Some(name), false) => format!("「{name}」中"),
            (None, true) => "标题中".into(),
            (None, false) => "本篇中".into(),
        };
        let prompt = if c.to.is_empty() {
            format!("删除{scope} {} 处「{}」？", c.count, f.query.text)
        } else {
            format!(
                "将{scope} {} 处「{}」替换为「{}」？",
                c.count, f.query.text, c.to
            )
        };
        let details = rune::col()
            .key(format!("kb-replace-preview-{pane}"))
            .grow(1.)
            .min_w(0.)
            .gap(3.)
            .child(
                text(prompt.clone())
                    .key(format!("kb-replace-message-{pane}"))
                    .help(prompt)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .w_full()
                    .truncate(),
            )
            .child(
                text(c.impact.clone())
                    .font(t.ty_small)
                    .color(t.text_secondary)
                    .w_full()
                    .truncate()
                    .help(c.impact.clone()),
            );
        let actions = row()
            .center_y()
            .gap(4.)
            .child(button("cancel", "取消", "取消全部替换", Operation::Cancel))
            .child(button(
                "confirm",
                if c.to.is_empty() {
                    "确认删除"
                } else {
                    "确认替换"
                },
                "确认更改本篇笔记，可一次撤销",
                Operation::Confirm,
            ));
        if width < 485. {
            return rune::col()
                .w_full()
                .child(controls.child(details))
                .child(row().w_full().justify_end().px(8.).pb(6.).child(actions));
        }
        return controls.child(details).child(actions);
    }
    let editor = TextInput::new(&r.input)
        .plain()
        .width(None)
        .label("替换为，留空可删除匹配内容")
        .placeholder("替换为，留空则删除")
        .on_edit(move |s: &mut DesktopState| {
            if let Some(id) = s.kb.panes[pane].active_tab_id.as_ref()
                && let Some(tab) = s.kb.tabs.iter_mut().find(|t| t.id == *id)
                && let Some(r) = tab.editor.find.replacement.as_mut()
            {
                &mut r.input
            } else {
                &mut s.kb.fallback_edit
            }
        })
        .on_change(move |s: &mut DesktopState, _| {
            if let Some(tab) = s.kb.pane_active_tab_mut(pane) {
                tab.editor.find.cancel_confirmation();
            }
        })
        .on_key(move |s: &mut DesktopState, e, tx| match e.key {
            Key::Enter => {
                s.kb_replace_in_note(pane, Operation::Current, tx);
                true
            }
            Key::Escape => {
                s.kb_toggle_replacement(pane, tx);
                true
            }
            _ => false,
        })
        .build(&t.kit)
        .key(input(pane))
        .focus_return("kb-workspace-root");
    let compact = width < 590.;
    controls = controls
        .child(
            el().grow(1.)
                .min_w(0.)
                .shrink()
                .fill(t.field_bg)
                .radius(7.)
                .px(7.)
                .h(28.)
                .center_y()
                .child(editor),
        )
        .child(button(
            "one",
            if r.input.text.is_empty() {
                "删除当前"
            } else {
                "替换当前"
            },
            "替换当前匹配并跳到下一处 (Enter)",
            Operation::Current,
        ))
        .child(button(
            "all",
            if r.input.text.is_empty() {
                "全部删除"
            } else {
                "全部替换"
            },
            "预览全部更改",
            Operation::Preview,
        ));
    if r.status.is_empty() {
        return controls;
    }
    let feedback = row()
        .key(format!("kb-replace-state-{pane}"))
        .gap(5.)
        .center_y()
        .child(
            text(r.status.clone())
                .font(t.ty_caption)
                .color(t.text_secondary),
        )
        .children(
            r.undo
                .is_some()
                .then(|| button("undo", "撤销", "撤销刚才的替换", Operation::Undo)),
        );
    if compact {
        rune::col()
            .w_full()
            .child(controls)
            .child(row().px(10.).pb(4.).child(feedback))
    } else {
        controls.child(feedback)
    }
}
