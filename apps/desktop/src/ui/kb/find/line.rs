//! One-based Markdown lines. Opening and previewing a location never moves
//! the editor or overwrites a find query in progress.
use super::*;
use pigcode_kb::{BlockKind, DocPos, ViewMode};

#[derive(Default)]
pub(super) struct LineQuery {
    pub(super) edit: TextEdit,
    pub(super) resume_find: bool,
}
fn field(pane: usize) -> String {
    format!("kb-line-input-{pane}")
}

pub(super) fn here(tab: &KbTabState) -> usize {
    let ed = &tab.editor;
    if ed.find.open
        && let Some((index, range)) = ed.find.matches.get(ed.find.active)
        && let Some(block) = ed.doc.block_by_index(*index)
        && let Some(line) = ed.doc.source_line(DocPos::new(block.id, range.start))
    {
        return line;
    }
    let focus = ed.selection.map(|s| s.focus).filter(|p| {
        ed.doc
            .block_index(p.block_id)
            .is_some_and(|i| ed.visible_block_range.contains(&i))
    });
    focus
        .or_else(|| {
            ed.doc
                .block_by_index(ed.first_visible_content())
                .map(|b| DocPos::new(b.id, 0))
        })
        .and_then(|p| ed.doc.source_line(p))
        .unwrap_or(ed.doc.first_body_line())
        .min(ed.doc.source_line_count())
}

impl DesktopState {
    pub(crate) fn kb_open_line(&mut self, pane: usize, tx: &mut Tx) -> bool {
        if self.kb.settings_open
            || self.kb.has_open_overlay()
            || self.palette.open
            || self.kb.inline_rename.is_some()
        {
            return false;
        }
        let Some(tab) = self.kb.pane_active_tab(pane) else {
            return false;
        };
        if tab.kind != KbTabKind::Note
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
        let id = tab.id.clone();
        self.kb_editor_flush_table_cell(&id);
        if self.kb_editor_sync_active_to_doc(&id) {
            self.kb_mark_tab_dirty(&id);
        }
        self.kb.active_pane = pane;
        let Some(tab) = self.kb.tab_by_id_mut(&id) else {
            return false;
        };
        let current = here(tab);
        let ed = &mut tab.editor;
        ed.popup_armed = false;
        let resume = ed
            .find
            .jump
            .as_ref()
            .map_or(ed.find.open, |j| j.resume_find);
        let mut query = LineQuery {
            resume_find: resume,
            ..Default::default()
        };
        query.edit.replace_text(current.to_string());
        query.edit.set_selection(0, query.edit.text.len());
        ed.find.jump = Some(query);
        ed.find.open = true;
        ed.find.cancel_confirmation();
        tx.focus_when_shown(field(pane), false);
        tx.instant();
        true
    }

    fn kb_go_to_line(&mut self, pane: usize, tx: &mut Tx) {
        let Some(tab) = self.kb.pane_active_tab(pane) else {
            return;
        };
        let ed = &tab.editor;
        let Some(query) = ed.find.jump.as_ref() else {
            return;
        };
        if ed.find.composing() || ed.active_edit.preedit().is_some() {
            return;
        }
        let Some(pos) = target(&ed.doc, &query.edit.text) else {
            tx.focus(field(pane), false);
            return;
        };
        let id = tab.id.clone();
        let block = ed.doc.block(pos.block_id).unwrap();
        let editable = ed.view_mode != ViewMode::Reading
            && (!matches!(block.kind, BlockKind::Table { .. })
                || ed.source_override_blocks.contains(&pos.block_id)
                || ed.view_mode == ViewMode::Source);
        let multiline = block.raw.contains('\n');
        let end = pos.utf8_offset
            + block.raw[pos.utf8_offset..]
                .split('\n')
                .next()
                .unwrap_or_default()
                .len();
        let index = ed.doc.block_index(pos.block_id).unwrap();
        self.kb.remember_position(pane);
        let ed = &mut self.kb.tab_by_id_mut(&id).unwrap().editor;
        ed.find.close();
        let delay = std::time::Duration::from_millis(1800);
        ed.reveal_mark = Some((pos.block_id, std::time::Instant::now() + delay));
        tx.wake_after(delay);
        if multiline && pos.utf8_offset < end {
            ed.find.line_mark = Some((index, pos.utf8_offset..end));
        }
        if editable {
            self.kb_editor_activate_block_at(pane, &id, pos.block_id, pos.utf8_offset, tx);
        } else {
            tx.focus("kb-workspace-root", false);
        }
        tx.scroll_center_highlight_in_instant(
            format!("kb-p{pane}-{id}-viewport"),
            block_row_key(pane, &id, pos.block_id),
            ACTIVE_HIT,
        );
        tx.instant();
    }
}

fn target(doc: &DocumentBuffer, raw: &str) -> Option<DocPos> {
    doc.source_line_start(raw.trim().parse::<usize>().ok()?)
}

pub(super) fn bar(pane: usize, tab: &KbTabState, query: &LineQuery, t: &PigcodeTheme) -> El {
    let doc = &tab.editor.doc;
    let count = doc.source_line_count();
    let valid = target(doc, &query.edit.text);
    let composing = query.edit.preedit().is_some();
    let preview = if let Some(pos) = valid {
        let raw = &doc.block(pos.block_id).unwrap().raw[pos.utf8_offset..];
        let line = raw.split('\n').next().unwrap_or_default().trim();
        if line.is_empty() {
            "空行".into()
        } else {
            line.chars().take(128).collect::<String>()
        }
    } else if count < doc.first_body_line() {
        "笔记只有属性，还没有可跳转的正文".into()
    } else if query.edit.text.is_empty() || composing {
        format!("输入 {} 到 {count} 之间的行号", doc.first_body_line())
    } else if query
        .edit
        .text
        .trim()
        .parse::<usize>()
        .is_ok_and(|n| n > 0 && n < doc.first_body_line())
    {
        "这些行是笔记属性，请在属性面板查看".into()
    } else {
        format!("行号应在 {} 到 {count} 之间", doc.first_body_line())
    };
    let input = TextInput::new(&query.edit)
        .plain()
        .width(None)
        .label("输入要跳转的行号")
        .placeholder("行号")
        .on_edit(move |s: &mut DesktopState| {
            if let Some(id) = s.kb.panes[pane].active_tab_id.as_ref()
                && let Some(tab) = s.kb.tabs.iter_mut().find(|tab| tab.id == *id)
                && let Some(jump) = tab.editor.find.jump.as_mut()
            {
                &mut jump.edit
            } else {
                &mut s.kb.fallback_edit
            }
        })
        .on_key(move |s: &mut DesktopState, e, tx| match e.key {
            Key::Enter => {
                s.kb_go_to_line(pane, tx);
                true
            }
            Key::Escape => s.kb_close_find(pane, tx),
            _ => false,
        })
        .build(&t.kit)
        .key(field(pane))
        .focus_return("kb-workspace-root");
    let submit = chip(
        format!("kb-line-submit-{pane}"),
        "跳转",
        "跳到指定行 (Enter)",
        false,
        t,
    )
    .on_press_tx(move |s: &mut DesktopState, tx| s.kb_go_to_line(pane, tx));
    let header = row()
        .key(format!("kb-line-head-{pane}"))
        .w_full()
        .h(42.)
        .px(10.)
        .gap(7.)
        .center_y()
        .child(text("跳到行").font(t.ty_caption).color(t.text_secondary))
        .child(
            el().grow(1.)
                .shrink()
                .min_w(0.)
                .center_y()
                .fill(t.field_bg)
                .radius(7.)
                .px(7.)
                .h(28.)
                .child(input),
        )
        .child(
            text(format!("共 {count} 行"))
                .font(t.ty_small)
                .color(t.text_secondary),
        )
        .child(if valid.is_none() || composing {
            submit.inert().aria_disabled(true).opacity(0.45)
        } else {
            submit
        })
        .child(
            action(
                format!("kb-line-close-{pane}"),
                "取消跳转 (Esc)",
                &icons::CLOSE,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_close_find(pane, tx);
            }),
        );
    rune::col()
        .key(format!("kb-line-bar-{pane}"))
        .w_full()
        .child(header)
        .child(
            row()
                .key(format!("kb-line-preview-{pane}"))
                .w_full()
                .px(12.)
                .h(28.)
                .gap(9.)
                .center_y()
                .child(
                    text(if valid.is_some() { "预览" } else { "提示" })
                        .font(t.ty_small)
                        .color(t.text_muted),
                )
                .child(
                    text(preview)
                        .font(t.ty_caption)
                        .color(
                            if valid.is_none() && !query.edit.text.is_empty() && !composing {
                                t.danger
                            } else {
                                t.text_secondary
                            },
                        )
                        .grow(1.)
                        .min_w(0.)
                        .truncate(),
                ),
        )
        .child(
            hairline(t.hairline)
                .key(format!("kb-line-rule-{pane}"))
                .w_full()
                .a11y_hidden(),
        )
}
