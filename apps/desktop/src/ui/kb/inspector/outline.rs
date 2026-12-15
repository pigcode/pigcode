//! Outline navigation uses the original heading ordinals even when filtered.
use super::*;
use crate::ui::kb::state::KbTabState;
use rune::{Key, el};
use rune_kit::TextInput;
use std::{borrow::Cow, rc::Rc};

/// The visible heading ordinals and sibling relationships do not change on
/// ordinary edits to body text. Keep them per document, including a query
/// that is still open while the author continues typing.
#[derive(Default)]
pub(in crate::ui::kb) struct OutlineCache(std::cell::RefCell<Option<(u64, Rc<OutlineRows>)>>);

struct OutlineRows {
    query: String,
    indices: Vec<usize>,
    level: u8,
    moves: Vec<(bool, bool)>,
    keys: u64,
}

impl OutlineCache {
    fn rows(&self, tab: &KbTabState) -> Rc<OutlineRows> {
        let doc = &tab.editor.doc;
        let query = &tab.editor.outline_query.text;
        let mut cache = self.0.borrow_mut();
        if let Some((version, rows)) = cache.as_mut()
            && rows.query == *query
            && (*version == doc.version()
                || doc.single_block_edit_since(*version).is_some_and(|i| {
                    !matches!(doc.blocks()[i].kind, pigcode_kb::BlockKind::Heading { .. })
                }))
        {
            *version = doc.version();
            return rows.clone();
        }
        let indices = filtered(tab);
        let mut moves = vec![(false, false); doc.heading_indices().len()];
        let mut stack = Vec::<(u8, usize)>::new();
        let mut level = 6;
        for &ord in &indices {
            let pigcode_kb::BlockKind::Heading { level: depth, .. } =
                doc.blocks()[doc.heading_indices()[ord]].kind
            else {
                continue;
            };
            level = level.min(depth);
            // The nearest peer after popping subheadings is exactly the
            // section that can be swapped, even when levels are skipped.
            while stack.last().is_some_and(|(prev, _)| *prev > depth) {
                stack.pop();
            }
            if let Some(&(prev, peer)) = stack.last()
                && prev == depth
            {
                moves[ord].0 = true;
                moves[peer].1 = true;
                stack.pop();
            }
            stack.push((depth, ord));
        }
        use std::hash::{Hash, Hasher};
        let mut keys = std::collections::hash_map::DefaultHasher::new();
        indices.hash(&mut keys);
        let rows = Rc::new(OutlineRows {
            query: query.clone(),
            indices,
            level,
            moves,
            keys: keys.finish(),
        });
        *cache = Some((doc.version(), rows.clone()));
        rows
    }
}

fn entry(tab: &KbTabState, ord: usize) -> (u8, &str) {
    let doc = &tab.editor.doc;
    let Some(b) = doc
        .heading_indices()
        .get(ord)
        .and_then(|&i| doc.block_by_index(i))
    else {
        return (1, "");
    };
    let pigcode_kb::BlockKind::Heading {
        level,
        marker_range,
        ..
    } = &b.kind
    else {
        return (1, "");
    };
    let title = b.raw.get(marker_range.end..).unwrap_or(&b.raw).trim();
    let title = pigcode_kb::split_trailing_block_id(title).map_or(title, |(t, _)| t);
    (
        *level,
        if title.is_empty() {
            "未命名章节"
        } else {
            title
        },
    )
}
fn filtered(tab: &KbTabState) -> Vec<usize> {
    let query = tab.editor.outline_query.text.to_lowercase();
    let terms = query.split_whitespace().collect::<Vec<_>>();
    (0..tab.editor.doc.heading_indices().len())
        .filter(|&ord| {
            if terms.is_empty() {
                return true;
            }
            let title = entry(tab, ord).1.to_lowercase();
            terms.iter().all(|word| title.contains(word))
        })
        .collect()
}

fn selection(tab: &KbTabState, visible: &[usize]) -> usize {
    let editor = &tab.editor;
    let default = || {
        if editor.outline_query.text.trim().is_empty() {
            let top = editor.outline_position();
            visible
                .partition_point(|&ord| editor.doc.heading_indices()[ord] <= top)
                .saturating_sub(1)
        } else {
            0
        }
    };
    if editor.outline_query.focused || !editor.outline_query.text.is_empty() {
        editor.outline_choice.unwrap_or_else(default)
    } else {
        default()
    }
    .min(visible.len().saturating_sub(1))
}

impl DesktopState {
    pub(crate) fn kb_open_outline_search(&mut self, tx: &mut Tx) -> bool {
        let Some(tab) = self.kb.focused_tab() else {
            return false;
        };
        if self.kb.settings_open
            || self.kb.has_open_overlay()
            || tab.kind != KbTabKind::Note
            || tab.editor.active_edit.preedit().is_some()
            || tab
                .editor
                .active_table_cell
                .as_ref()
                .is_some_and(|c| c.edit.preedit().is_some())
        {
            return false;
        }
        let headings = !tab.editor.doc.heading_indices().is_empty();
        self.kb.inspector.tab = KbInspectorTab::Outline;
        self.kb.inspector.open = true;
        if headings {
            tx.focus_when_shown("kb-outline-filter", false);
        }
        tx.instant();
        true
    }
    fn kb_reset_outline(&mut self, refocus: bool, tx: &mut Tx) {
        if let Some(tab) = self.kb.pane_active_tab_mut(self.kb.active_pane) {
            tab.editor.outline_query.replace_text("");
            tab.editor.outline_choice = None;
        }
        if refocus {
            tx.focus("kb-outline-filter", false);
        }
        tx.instant();
    }
    fn kb_outline_key(&mut self, key: &Key, tx: &mut Tx) -> bool {
        let pane = self.kb.active_pane;
        let Some(tab) = self.kb.pane_active_tab(pane) else {
            return false;
        };
        if tab.editor.outline_query.preedit().is_some() {
            return false;
        }
        match key {
            Key::Escape => {
                if tab.editor.outline_query.text.is_empty() {
                    self.kb_reset_outline(false, tx);
                    tx.focus("kb-workspace-root", false);
                } else {
                    self.kb_reset_outline(true, tx);
                }
            }
            Key::Up | Key::Down | Key::Enter => {
                let data = tab.editor.outline_cache.rows(tab);
                let rows = &data.indices;
                if rows.is_empty() {
                    return true;
                }
                let current = selection(tab, rows);
                if *key == Key::Enter {
                    self.kb_reset_outline(false, tx);
                    self.kb_jump_to_heading(rows[current], tx);
                } else {
                    let next =
                        (current + if *key == Key::Up { rows.len() - 1 } else { 1 }) % rows.len();
                    if let Some(tab) = self.kb.pane_active_tab_mut(pane) {
                        tab.editor.outline_choice = Some(next);
                    }
                    tx.scroll_into_view_in(
                        "kb-inspector-outline",
                        format!("kb-outline-item-{}", rows[next]),
                    );
                }
            }
            _ => return false,
        }
        tx.instant();
        true
    }
}

fn search(tab: &KbTabState, results: usize, t: &PigcodeTheme) -> El {
    let input = TextInput::new(&tab.editor.outline_query)
        .plain()
        .label("查找本篇章节")
        .placeholder("查找章节")
        .width(None)
        .on_edit(|s: &mut DesktopState| {
            let pane = s.kb.active_pane;
            if let Some(id) = s.kb.panes[pane].active_tab_id.as_ref()
                && let Some(t) = s.kb.tabs.iter_mut().find(|t| &t.id == id)
            {
                &mut t.editor.outline_query
            } else {
                &mut s.kb.fallback_edit
            }
        })
        .on_change(|s: &mut DesktopState, tx| {
            if let Some(t) = s.kb.pane_active_tab_mut(s.kb.active_pane) {
                if t.editor.outline_query.preedit().is_some() {
                    return;
                }
                t.editor.outline_choice = None;
            }
            tx.scroll_to_instant("kb-inspector-outline", 0., 0.);
        })
        .on_key(|s: &mut DesktopState, ev, tx| s.kb_outline_key(&ev.key, tx))
        .build(&t.kit)
        .key("kb-outline-filter");
    let active = !tab.editor.outline_query.text.is_empty();
    el().key("kb-outline-search-shell")
        .w_full()
        .px(13.)
        .py(5.)
        .child(
            row()
                .key("kb-outline-search-field")
                .w_full()
                .h(31.)
                .px(8.)
                .gap(5.)
                .center_y()
                .radius(8.)
                .fill(t.field_bg)
                .child(
                    icon(&icons::SEARCH, 13.)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(el().min_w(0.).shrink().grow(1.).center_y().child(input))
                .children(active.then(|| {
                    text(format!("{results} 项"))
                        .key("kb-outline-filter-count")
                        .font(t.ty_small)
                        .color(t.text_secondary)
                }))
                .children(active.then(|| {
                    toolbar_button("kb-outline-clear", "清除章节查找", &icons::CLOSE, false, t)
                        .size(20., 20.)
                        .on_press_tx(|s: &mut DesktopState, tx| s.kb_reset_outline(true, tx))
                })),
        )
}

pub(super) fn view(state: &DesktopState, t: &PigcodeTheme) -> El {
    let Some(tab) = state.kb.focused_tab() else {
        return el();
    };
    let headings = tab.editor.doc.heading_indices();
    if headings.is_empty() {
        return inspector_empty(
            "暂无大纲标题",
            "正文中使用 Markdown 标题后，可在这里跳转和调整章节顺序。",
            t,
        );
    }
    let data = tab.editor.outline_cache.rows(tab);
    let visible = &data.indices;
    let current = visible.get(selection(tab, visible)).copied();
    let mut layout = col()
        .key("kb-outline-panel")
        .w_full()
        .grow(1.)
        .min_h(0.)
        .shrink()
        .child(search(tab, visible.len(), t));
    if visible.is_empty() {
        return layout.child(
            el().key("kb-outline-empty").w_full().padding(16.).child(
                text("没有匹配的章节")
                    .font(t.ty_caption)
                    .color(t.text_secondary),
            ),
        );
    }
    let rows = col()
        .key("kb-inspector-outline")
        .w_full()
        .grow(1.)
        .min_h(0.)
        .shrink()
        .padding(8.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    let index = data.clone();
    let keys = data.keys;
    let count = visible.len();
    let theme = t.clone();
    let focus_key = current.map(|i| format!("kb-outline-item-{i}"));
    let list = col()
        .w_full()
        .gap(2.)
        .growth(rune::GrowthSpec::default())
        .virtual_rows(
            count,
            28.,
            move |_: &DesktopState, i| Cow::Owned(format!("kb-outline-item-{}", index.indices[i])),
            move |s: &DesktopState, i| {
                let Some(tab) = s.kb.focused_tab() else {
                    return el();
                };
                let Some(&ord) = data.indices.get(i) else {
                    return el();
                };
                if ord >= tab.editor.doc.heading_indices().len() {
                    return el();
                }
                item(tab, ord, &data, current == Some(ord), &theme)
            },
        )
        .virtual_rows_version((tab.id.clone(), keys))
        .virtual_selected_row(focus_key.as_deref())
        .reveal_selected(true)
        .virtual_overscan(0.25, 0.12);
    // The selected ordinal can stay unchanged while the inspector
    // shrinks below it. Keep the chapter of a visible search result
    // in view without following the body during normal outline scrolls.
    let rows = if let Some(target) = focus_key
        && tab.editor.find.reflow_target(tab).is_some()
        && tab.editor.outline_query.text.is_empty()
    {
        rows.on_layout_tx(move |_: &mut DesktopState, _, tx| {
            tx.scroll_into_view_in("kb-inspector-outline", target.clone());
            tx.live_only();
        })
    } else {
        rows
    };
    layout = layout.child(rows.child(list));
    layout
}

fn item(tab: &KbTabState, ord: usize, rows: &OutlineRows, selected: bool, t: &PigcodeTheme) -> El {
    let cursor = t.interactive_cursor();
    let (level, label) = entry(tab, ord);
    let indent = 7. + f32::from(level.saturating_sub(rows.level)) * 12.;
    let editable =
        tab.editor.view_mode != pigcode_kb::ViewMode::Reading && rows.query.trim().is_empty();
    let (can_up, can_down) = if editable {
        rows.moves[ord]
    } else {
        (false, false)
    };
    let palette = (
        t.ty_ui,
        t.pointer_cursor,
        t.hover,
        t.selected,
        t.text_primary,
        t.text_secondary,
        t.text_muted,
    );
    rune::memo(
        format!("kb-outline-item-{ord}"),
        (
            &tab.id,
            label,
            indent.to_bits(),
            selected,
            can_up,
            can_down,
            palette,
        ),
        || {
            row()
                .hover_group()
                .hover_motion_within(rune::Anim::INSTANT, rune::Anim::INSTANT)
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .w_full()
                .h(28.0)
                .pl(indent)
                .pr(4.0)
                .gap(4.0)
                .center_y()
                .radius(6.0)
                .child(instant_interactive(
                    row()
                        .key(format!("kb-outline-jump-{ord}"))
                        .role("button")
                        .label(format!("跳转到标题 {label}"))
                        .checked(selected)
                        .cursor(cursor)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .h_full()
                        .gap(5.0)
                        .center_y()
                        .radius(5.0)
                        .hover(if selected {
                            Color::TRANSPARENT
                        } else {
                            t.hover
                        })
                        .press(if selected {
                            Color::TRANSPARENT
                        } else {
                            t.selected
                        })
                        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                            s.kb_reset_outline(false, tx);
                            s.kb_jump_to_heading(ord, tx);
                        })
                        .children(selected.then(|| {
                            el().key(format!("kb-outline-current-{}-{ord}", tab.id))
                                .absolute(0., 0.)
                                .size(0., 0.)
                                .a11y_hidden()
                                .on_mount(move |_: &mut DesktopState, tx| {
                                    tx.scroll_into_view_in(
                                        "kb-inspector-outline",
                                        format!("kb-outline-item-{ord}"),
                                    );
                                })
                        }))
                        .child(
                            text(label.to_owned())
                                .help_when_truncated(label.to_owned())
                                .font(t.ty_ui)
                                .color(if selected {
                                    t.text_primary
                                } else {
                                    t.text_secondary
                                })
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        ),
                ))
                .children(can_up.then(|| {
                    instant_interactive(
                        el().key(format!("kb-outline-up-{ord}"))
                            .group_opacity(0., 1.)
                            .role("button")
                            .label(format!("上移章节 {label}"))
                            .help("上移章节")
                            .cursor(cursor)
                            .size(20.0, 20.0)
                            .radius(4.0)
                            .center()
                            .hover(t.hover)
                            .on_press(move |s: &mut DesktopState| {
                                s.kb_reorder_heading(ord, true);
                            })
                            .child(
                                icon(&icons::ARROW_UP, 11.0)
                                    .color(t.text_muted)
                                    .a11y_hidden(),
                            ),
                    )
                }))
                .children(can_down.then(|| {
                    instant_interactive(
                        el().key(format!("kb-outline-down-{ord}"))
                            .group_opacity(0., 1.)
                            .role("button")
                            .label(format!("下移章节 {label}"))
                            .help("下移章节")
                            .cursor(cursor)
                            .size(20.0, 20.0)
                            .radius(4.0)
                            .center()
                            .hover(t.hover)
                            .on_press(move |s: &mut DesktopState| {
                                s.kb_reorder_heading(ord, false);
                            })
                            .child(
                                icon(&icons::ARROW_DOWN, 11.0)
                                    .color(t.text_muted)
                                    .a11y_hidden(),
                            ),
                    )
                }))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typing_reuses_outline_while_titles_and_filters_recompute_peers() {
        let mut state = DesktopState::default();
        state.load_kb_workspace_scene_fixture(false);
        let tab = state.kb.pane_active_tab_mut(0).unwrap();
        let body = "# 总览\n## 甲\n#### 一\n#### 二\n## 乙\n说明\n# 总结\n### 丙";
        tab.editor.reload_markdown(body);
        let rows = tab.editor.outline_cache.rows(tab);
        assert_eq!(rows.indices.len(), 7);
        assert_eq!(
            rows.moves,
            [
                (false, true),
                (false, true),
                (false, true),
                (true, false),
                (true, false),
                (true, false),
                (false, false)
            ]
        );
        let text = tab.editor.doc.blocks()[5].id;
        tab.editor
            .doc
            .replace_block_raw(text, "续写", None)
            .unwrap();
        let typed = tab.editor.outline_cache.rows(tab);
        assert!(Rc::ptr_eq(&rows, &typed));
        tab.editor.outline_query.replace_text("甲");
        let previous = tab.editor.outline_cache.rows(tab);
        assert_eq!(previous.indices, [1]);
        let first = tab.editor.doc.blocks()[1].id;
        tab.editor
            .doc
            .replace_block_raw(first, "## 替换", None)
            .unwrap();
        assert!(tab.editor.outline_cache.rows(tab).indices.is_empty());
        tab.editor.doc.undo();
        assert_eq!(tab.editor.outline_cache.rows(tab).indices, [1]);
        tab.editor.reload_markdown("# 总览\n## 乙\n## 甲");
        let swapped = tab.editor.outline_cache.rows(tab);
        assert_eq!(swapped.indices, [2]);
        assert_ne!(swapped.keys, previous.keys);
    }
}
