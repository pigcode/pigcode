//! Outline navigation uses the original heading ordinals even when filtered.
use super::*;
use crate::ui::kb::state::KbTabState;
use rune::{Key, el};
use rune_kit::TextInput;
use std::borrow::Cow;
#[cfg(test)]
use std::rc::Rc;

mod index;
pub(in crate::ui::kb) use index::OutlineCache;
use index::OutlineRows;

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

/// Homonymous titles in the find list need their enclosing section.
/// Use the full hierarchy even if some outline rows are folded or filtered.
pub(in crate::ui::kb) fn find_heading_path(tab: &KbTabState, ord: usize, wide: bool) -> String {
    let rows = tab.editor.outline_cache.rows(tab);
    let mut parts = rows
        .ancestors(ord)
        .take(if wide { 2 } else { 1 })
        .map(|parent| super::super::chrome::excerpt(entry(tab, parent).1))
        .collect::<Vec<_>>();
    parts.reverse();
    parts.join(" / ")
}

pub(in crate::ui::kb) fn comparison_caption(tab: &KbTabState) -> Option<(usize, String)> {
    let ord = tab.preview_ordinal()?;
    let doc = &tab.editor.doc;
    let id = doc.block_by_index(*doc.heading_indices().get(ord)?)?.id;
    let line = doc.source_line(pigcode_kb::DocPos::new(id, 0))?;
    let mut path = tab.editor.outline_cache.rows(tab).path(tab, ord);
    if !path.is_empty() {
        path.push_str(" / ");
    }
    path.push_str(entry(tab, ord).1);
    Some((line, path))
}

impl OutlineRows {
    // A flat heading is already the whole row. Keep its action and
    // virtual key identical, including while keyboard focus is moving.
    fn row_key(&self, ord: usize) -> String {
        if self.filtering() {
            format!("kb-outline-item-{ord}")
        } else {
            self.heading_key(ord)
        }
    }
    fn heading_key(&self, ord: usize) -> String {
        if self.nested {
            format!("kb-outline-item-{ord}")
        } else {
            format!("kb-outline-jump-{ord}")
        }
    }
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
    fn kb_outline_key(&mut self, key: &Key, beside: bool, tx: &mut Tx) -> bool {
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
                    self.kb_refocus_writer(tx);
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
                    self.kb_outline_choose(rows[current], beside, tx);
                } else {
                    let next =
                        (current + if *key == Key::Up { rows.len() - 1 } else { 1 }) % rows.len();
                    let key = data.row_key(rows[next]);
                    if let Some(tab) = self.kb.pane_active_tab_mut(pane) {
                        tab.editor.outline_choice = Some(next);
                    }
                    tx.scroll_into_view_in("kb-inspector-outline", key);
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
            s.kb_record_input();
            if let Some(t) = s.kb.pane_active_tab_mut(s.kb.active_pane) {
                if t.editor.outline_query.preedit().is_some() {
                    return;
                }
                t.editor.outline_choice = None;
            }
            tx.scroll_to_instant("kb-inspector-outline", 0., 0.);
        })
        .on_key(|s: &mut DesktopState, ev, tx| {
            s.kb_outline_key(&ev.key, ev.mods.cmd || ev.mods.ctrl, tx)
        })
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

/// A body edit can alter line numbers in a filtered outline, so only
/// reuse the unfiltered view. Heading edits, folds, hover and keyboard
/// focus remain live even while the same paragraph is active.
pub(super) fn steady_key(tab: &KbTabState) -> Option<impl std::hash::Hash + '_> {
    let ed = &tab.editor;
    if !ed.outline_query.text.is_empty()
        || ed.outline_query.focused
        || ed.outline_query.preedit().is_some()
        || ed.doc.heading_indices().is_empty()
    {
        return None;
    }
    let rows = ed.outline_cache.rows(tab);
    Some((
        &tab.id,
        ed.structure_version,
        ed.view_mode,
        rows.built_at,
        rows.keys,
        selection(tab, &rows.indices),
        ed.outline_cache.hovered,
        ed.outline_cache.focused,
        ed.find.reflow_target(tab).is_some(),
    ))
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
    let index_style = data.nested || data.filtering();
    let count = visible.len();
    let theme = t.clone();
    let height = if data.filtering() { 47. } else { 28. };
    let focus_key = current.map(|i| data.row_key(i));
    let list = col()
        .w_full()
        .gap(2.)
        .growth(rune::GrowthSpec::default())
        .virtual_rows(
            count,
            height,
            move |_: &DesktopState, i| Cow::Owned(index.row_key(index.indices[i])),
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
        .virtual_rows_version((tab.id.clone(), keys, index_style))
        .virtual_selected_row(focus_key.as_deref())
        .reveal_selected(true)
        .virtual_overscan(0.12, 0.06);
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
    if !tab.editor.outline_query.text.trim().is_empty() && tab.editor.outline_query.focused {
        let help = if cfg!(target_os = "macos") {
            "↑↓ 选择 · ↵ 跳转 · ⌘↵ 对照"
        } else {
            "↑↓ 选择 · Enter 跳转 · Ctrl+Enter 对照"
        };
        layout = layout.child(
            row()
                .key("kb-outline-shortcuts")
                .w_full()
                .px(15.)
                .py(9.)
                .child(text(help).font(t.ty_small).color(t.text_muted).wrap()),
        );
    }
    layout
}

impl DesktopState {
    fn kb_outline_choose(&mut self, ord: usize, beside: bool, tx: &mut Tx) {
        let Some(tab) = self.kb.pane_active_tab_mut(self.kb.active_pane) else {
            return;
        };
        if tab.editor.outline_query.preedit().is_some() {
            return;
        }
        if beside {
            let filtering = !tab.editor.outline_query.text.is_empty();
            if self.kb_compare_chapter(ord) {
                self.kb_refocus_writer(tx);
            } else if filtering {
                tx.focus("kb-outline-filter", false);
            }
            return;
        }
        let data = tab.editor.outline_cache.rows(tab);
        tab.editor.outline_cache.expose(&tab.editor.doc, &data, ord);
        self.kb_reset_outline(false, tx);
        self.kb_jump_to_heading(ord, tx);
    }

    fn kb_outline_locate(&mut self, tx: &mut Tx) {
        let Some(tab) = self.kb.pane_active_tab_mut(self.kb.active_pane) else {
            return;
        };
        if tab.editor.outline_query.preedit().is_some() {
            return;
        }
        let data = tab.editor.outline_cache.rows(tab);
        let ed = &mut tab.editor;
        let top = ed.outline_position();
        let ord = ed
            .doc
            .heading_indices()
            .partition_point(|&i| i <= top)
            .saturating_sub(1);
        ed.outline_cache.expose(&ed.doc, &data, ord);
        let target = data.heading_key(ord);
        self.kb_reset_outline(false, tx);
        tx.scroll_center_unless_visible_in_instant("kb-inspector-outline", target);
        self.kb_refocus_writer(tx);
    }

    fn kb_outline_fold(&mut self, ord: Option<usize>, tx: &mut Tx) {
        let Some(tab) = self.kb.pane_active_tab_mut(self.kb.active_pane) else {
            return;
        };
        if tab.editor.outline_query.preedit().is_some()
            || !tab.editor.outline_query.text.trim().is_empty()
        {
            return;
        }
        let data = tab.editor.outline_cache.rows(tab);
        let ed = &mut tab.editor;
        ed.outline_choice = None;
        if let Some(ord) = ord {
            if !data.has_children.get(ord).copied().unwrap_or(false) {
                return;
            }
            let bid = ed.doc.blocks()[ed.doc.heading_indices()[ord]].id;
            ed.outline_cache.toggle(bid);
        } else {
            ed.outline_cache.fold_all(
                &ed.doc,
                &data,
                data.indices.len() == ed.doc.heading_indices().len(),
            );
        }
        tx.instant();
    }
}

static COLLAPSE: rune::Icon = rune::Icon {
    name: "kb-fold-headings",
    view: 24.,
    body: r#"<path d="M6 4l6 6 6-6M6 20l6-6 6 6" stroke="currentColor" stroke-width="1.75" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#,
};
static EXPAND: rune::Icon = rune::Icon {
    name: "kb-unfold-headings",
    view: 24.,
    body: r#"<path d="M6 9l6-6 6 6M6 15l6 6 6-6" stroke="currentColor" stroke-width="1.75" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub(super) fn tools(tab: &KbTabState, t: &PigcodeTheme) -> El {
    let rows = tab.editor.outline_cache.rows(tab);
    let fold = rows.indices.len() == tab.editor.doc.heading_indices().len();
    row()
        .grow(1.)
        .justify_end()
        .center_y()
        .gap(2.)
        .children((rows.filtering() && !rows.indices.is_empty()).then(|| {
            let ord = rows.indices[selection(tab, &rows.indices)];
            let label = if cfg!(target_os = "macos") {
                "在另一侧查看选中章节 (⌘Enter)"
            } else {
                "在另一侧查看选中章节 (Ctrl+Enter)"
            };
            toolbar_button(
                "kb-outline-beside",
                label,
                &crate::ui::kb::ICON_SPLIT_H,
                false,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| s.kb_outline_choose(ord, true, tx))
        }))
        .children((!rows.filtering() && rows.nested).then(|| {
            let (key, title, glyph) = if fold {
                ("kb-outline-collapse-all", "折叠全部子章节", &COLLAPSE)
            } else {
                ("kb-outline-expand-all", "展开全部子章节", &EXPAND)
            };
            toolbar_button(key, title, glyph, false, t)
                .on_press_tx(|s: &mut DesktopState, tx| s.kb_outline_fold(None, tx))
        }))
        .child(
            toolbar_button(
                "kb-outline-locate",
                "在大纲中定位当前章节",
                &icons::TARGET,
                false,
                t,
            )
            .on_press_tx(DesktopState::kb_outline_locate),
        )
}
fn item(tab: &KbTabState, ord: usize, rows: &OutlineRows, selected: bool, t: &PigcodeTheme) -> El {
    let ed = &tab.editor;
    let id = ed.doc.blocks()[ed.doc.heading_indices()[ord]].id;
    let label = entry(tab, ord).1;
    let palette = (
        t.ty_ui,
        t.ty_ui_medium,
        t.ty_small,
        t.pointer_cursor,
        t.hover,
        t.selected,
        t.surface_active,
        t.text_primary,
        t.text_secondary,
        t.text_muted,
    );
    let key = rows.row_key(ord);
    if rows.filtering() {
        let line = ed
            .doc
            .source_line(pigcode_kb::DocPos::new(id, 0))
            .unwrap_or(1);
        let parent = rows.path(tab, ord);
        return rune::memo(
            key,
            (&tab.id, label, &parent, line, selected, palette),
            || {
                let number = format!("第 {line} 行");
                let title = if parent.is_empty() {
                    format!("{label}，{number}")
                } else {
                    format!("{label}，{parent}，{number}")
                };
                let mut hit = col()
                    .w_full()
                    .px(9.)
                    .pt(if parent.is_empty() { 14. } else { 5. })
                    .gap(2.)
                    .h(47.)
                    .child(
                        row()
                            .w_full()
                            .center_y()
                            .gap(5.)
                            .child(
                                text(label.to_owned())
                                    .font(t.ty_ui)
                                    .color(t.text_primary)
                                    .grow(1.)
                                    .shrink()
                                    .min_w(0.)
                                    .truncate(),
                            )
                            .child(text(number).font(t.ty_small).color(t.text_secondary)),
                    );
                if !parent.is_empty() {
                    hit = hit.child(
                        text(parent.clone())
                            .font(t.ty_small)
                            .color(t.text_secondary)
                            .w_full()
                            .truncate(),
                    );
                }
                let action = super::super::chrome::control(
                    hit.key(format!("kb-outline-jump-{ord}"))
                        .role("button")
                        .label(&title)
                        .help(title)
                        .checked(selected)
                        .on_press_tx(move |s: &mut DesktopState, tx| {
                            s.kb_outline_choose(ord, tx.mods().cmd || tx.mods().ctrl, tx)
                        }),
                    selected,
                    t,
                );
                col()
                    .w_full()
                    .child(action)
                    .children(current_marker(tab, rows, ord, selected))
            },
        );
    }
    let tree = rows.nested;
    let branch = rows.has_children[ord];
    let collapsed = branch && ed.outline_cache.is_folded(id);
    let indent = f32::from(rows.levels[ord]) * 12.;
    let (up, down) = if ed.view_mode != pigcode_kb::ViewMode::Reading {
        rows.moves[ord]
    } else {
        (false, false)
    };
    let active = ed.outline_cache.hovered == Some(id) || ed.outline_cache.focused == Some(id);
    rune::memo(
        key,
        (
            &tab.id,
            id,
            label,
            indent.to_bits(),
            tree,
            branch,
            collapsed,
            selected,
            active,
            up,
            down,
            palette,
        ),
        || {
            let start =
                if tree { 3. } else { 8. } + indent + if tree && !branch { 20. } else { 0. };
            let title = if branch { t.ty_ui_medium } else { t.ty_ui };
            let title = instant_interactive(
                text(label.to_owned())
                    .font(title.lh(28.))
                    .color(if selected || branch {
                        t.text_primary
                    } else {
                        t.text_secondary
                    })
                    .key(format!("kb-outline-jump-{ord}"))
                    .role("button")
                    .label(format!("跳转到标题 {label}"))
                    .checked(selected)
                    .cursor(t.interactive_cursor())
                    .focusable(true)
                    .help_when_truncated(label.to_owned())
                    .truncate()
                    .grow(1.)
                    .shrink()
                    .min_w(0.)
                    .h(28.)
                    .radius(5.)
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
                    .on_key(move |s: &mut DesktopState, ev, tx| {
                        if ev.key == Key::Enter {
                            s.kb_outline_choose(ord, ev.mods.cmd || ev.mods.ctrl, tx);
                            true
                        } else {
                            false
                        }
                    })
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        s.kb_outline_choose(ord, tx.mods().cmd || tx.mods().ctrl, tx)
                    }),
            );
            let fold_button = || {
                let (verb, glyph) = if collapsed {
                    ("展开", &icons::CHEVRON_RIGHT)
                } else {
                    ("折叠", &icons::CHEVRON_DOWN)
                };
                instant_interactive(
                    el().key(format!("kb-outline-fold-{ord}"))
                        .role("button")
                        .label(format!("{verb}章节 {label}"))
                        .help(format!("{verb}子章节"))
                        .cursor(t.interactive_cursor())
                        .center()
                        .radius(5.)
                        .size(20., 22.)
                        .hover(t.hover)
                        .on_press_tx(move |s: &mut DesktopState, tx| {
                            s.kb_outline_fold(Some(ord), tx)
                        })
                        .child(icon(glyph, 13.).a11y_hidden().color(t.text_secondary)),
                )
            };
            let mut line = if tree {
                row().children(branch.then(fold_button)).child(title)
            } else {
                title.shrink_by(0.)
            }
            .w_full()
            .h(28.)
            .pl(start)
            .pr(4.)
            .center_y()
            .radius(6.)
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            });
            if up || down {
                let hover_id = tab.id.clone();
                let focus_id = tab.id.clone();
                line = line
                    .on_hover_change(move |s: &mut DesktopState, inside, tx| {
                        if let Some(tab) = s.kb.tab_by_id_mut(&hover_id) {
                            let slot = &mut tab.editor.outline_cache.hovered;
                            if inside || *slot == Some(id) {
                                *slot = inside.then_some(id);
                                tx.instant();
                                return;
                            }
                        }
                        tx.live_only();
                    })
                    .on_focus_within_change(move |s: &mut DesktopState, inside, tx| {
                        if let Some(tab) = s.kb.tab_by_id_mut(&focus_id) {
                            let slot = &mut tab.editor.outline_cache.focused;
                            if inside || *slot == Some(id) {
                                *slot = inside.then_some(id);
                                tx.instant();
                                return;
                            }
                        }
                        tx.live_only();
                    });
            }
            if active {
                let mut edge = 4.;
                for (enabled, ascending, name, action, glyph) in [
                    (up, true, "up", "上移章节", &icons::ARROW_UP),
                    (down, false, "down", "下移章节", &icons::ARROW_DOWN),
                ] {
                    if enabled {
                        let action = instant_interactive(
                            el().key(format!("kb-outline-{name}-{ord}"))
                                .role("button")
                                .label(format!("{action} {label}"))
                                .help(action)
                                .cursor(t.interactive_cursor())
                                .size(22., 22.)
                                .radius(4.)
                                .center()
                                .hover(t.hover)
                                .on_press_tx(move |s: &mut DesktopState, tx| {
                                    s.kb_reorder_heading(ord, ascending, tx)
                                })
                                .child(icon(glyph, 12.).color(t.text_secondary).a11y_hidden()),
                        );
                        line = line.child(if tree {
                            action
                        } else {
                            edge += 22.;
                            let right = if ascending && down { 26. } else { 4. };
                            action.pin(None, Some(3.), Some(right), None)
                        });
                    }
                }
                if !tree {
                    line = line.pr(edge);
                }
            }
            line.children(current_marker(tab, rows, ord, selected))
        },
    )
}

fn current_marker(tab: &KbTabState, rows: &OutlineRows, ord: usize, selected: bool) -> Option<El> {
    selected.then(|| {
        let target = rows.row_key(ord);
        el().key(format!("kb-outline-current-{}-{ord}", tab.id))
            .absolute(0., 0.)
            .size(0., 0.)
            .a11y_hidden()
            .on_mount(move |_: &mut DesktopState, tx| {
                tx.scroll_into_view_in("kb-inspector-outline", target.clone())
            })
    })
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

    #[test]
    fn a_burst_of_body_edits_keeps_the_heading_index_until_a_title_changes() {
        let mut state = DesktopState::default();
        state.load_kb_workspace_scene_fixture(false);
        let tab = state.kb.pane_active_tab_mut(0).unwrap();
        let id = tab.id.clone();
        let source = (1..=5000)
            .map(|i| format!("## 标题 {i}\n开场。"))
            .collect::<Vec<_>>()
            .join("\n");
        tab.editor.reload_markdown(&source);
        tab.editor.outline_query.replace_text("标题 2501");
        let rows = tab.editor.outline_cache.rows(tab);
        let bid = tab.editor.doc.blocks()[5001].id;
        let mut raw = String::from("开场。");
        for c in "一二三四五六七八".chars() {
            raw.push(c);
            state
                .kb
                .tab_by_id_mut(&id)
                .unwrap()
                .editor
                .doc
                .replace_block_raw(bid, &raw, None)
                .unwrap();
            state.kb_mark_tab_dirty(&id);
        }
        let tab = state.kb.tab_by_id_mut(&id).unwrap();
        assert!(Rc::ptr_eq(&rows, &tab.editor.outline_cache.rows(tab)));
        let h = tab.editor.doc.blocks()[5000].id;
        tab.editor
            .doc
            .replace_block_raw(h, "## 最新进展", None)
            .unwrap();
        state.kb_mark_tab_dirty(&id);
        let tab = state.kb.tab_by_id_mut(&id).unwrap();
        tab.editor
            .doc
            .replace_block_raw(bid, "新的正文", None)
            .unwrap();
        state.kb_mark_tab_dirty(&id);
        let tab = state.kb.tab_by_id(&id).unwrap();
        assert!(tab.editor.outline_cache.rows(tab).indices.is_empty());
    }
}
