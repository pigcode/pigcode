//! Sidebar tag browser. The published note index and postings are always
//! swapped together. Neither typing in a note nor scrolling filters the vault.
use super::*;
use crate::ui::kb::chrome;
use rune_kit::TextInput;
use std::{cell::RefCell, rc::Rc};

#[derive(Debug, Clone, Default)]
pub(in crate::ui::kb) struct TagCatalog {
    entries: Vec<(String, Vec<usize>)>,
    visible: RefCell<Option<(String, Rc<Vec<usize>>)>>,
}

pub(in crate::ui::kb) fn count_tags(notes: &[pigcode_protocol::kb::KbNoteSummary]) -> TagCatalog {
    let mut rows = BTreeMap::<String, Vec<usize>>::new();
    for (i, note) in notes.iter().enumerate() {
        for tag in &note.tags {
            let mut path = String::new();
            for part in tag
                .trim()
                .trim_start_matches('#')
                .split('/')
                .filter(|p| !p.is_empty())
            {
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(part);
                let indices = rows.entry(path.clone()).or_default();
                // Parent labels and duplicate tags count this note only once.
                if indices.last() != Some(&i) {
                    indices.push(i);
                }
            }
        }
    }
    TagCatalog {
        entries: rows.into_iter().collect(),
        visible: RefCell::default(),
    }
}

impl TagCatalog {
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    fn matching(&self, query: &str) -> Rc<Vec<usize>> {
        if let Some((old, rows)) = &*self.visible.borrow()
            && old == query
        {
            return rows.clone();
        }
        let needle = query.trim().trim_start_matches('#').to_lowercase();
        let terms = needle.split_whitespace().collect::<Vec<_>>();
        let rows = Rc::new(
            (0..self.entries.len())
                .filter(|&i| {
                    if terms.is_empty() {
                        return true;
                    }
                    let label = self.entries[i].0.to_lowercase();
                    terms.iter().all(|word| label.contains(word))
                })
                .collect::<Vec<_>>(),
        );
        *self.visible.borrow_mut() = Some((query.to_owned(), rows.clone()));
        rows
    }
    fn items(&self, selected: &str) -> &[usize] {
        self.entries
            .binary_search_by(|(tag, _)| tag.as_str().cmp(selected))
            .map_or(&[], |i| self.entries[i].1.as_slice())
    }
}

fn search(state: &DesktopState, t: &PigcodeTheme) -> El {
    let query = &state.kb.tag_query;
    let field = TextInput::new(query)
        .plain()
        .width(None)
        .label("筛选标签")
        .placeholder("筛选标签")
        .on_edit(|s: &mut DesktopState| &mut s.kb.tag_query)
        .on_change(|_: &mut DesktopState, tx| tx.scroll_to_instant("kb-tag-list", 0., 0.))
        .on_key(|s: &mut DesktopState, e, tx| {
            if s.kb.tag_query.preedit().is_some() {
                return false;
            }
            match e.key {
                Key::Escape if !s.kb.tag_query.text.is_empty() => {
                    s.kb.tag_query.replace_text("");
                    tx.scroll_to_instant("kb-tag-list", 0., 0.);
                    true
                }
                Key::Enter => {
                    if let Some(c) =
                        s.kb.active_kb_id
                            .as_ref()
                            .and_then(|id| s.kb.caches.get(id))
                    {
                        let tags = &c.tag_counts;
                        let hits = tags.matching(&s.kb.tag_query.text);
                        if hits.len() == 1 {
                            s.kb_select_tag_filter(Some(tags.entries[hits[0]].0.clone()));
                            tx.focus("kb-workspace-root", false);
                        }
                    }
                    true
                }
                _ => false,
            }
        })
        .build(&t.kit)
        .key("kb-tag-query")
        .focus_return("kb-workspace-root");
    row().key("kb-tag-search").w_full().px(8.).py(3.).child(
        row()
            .w_full()
            .h(28.)
            .px(6.)
            .gap(5.)
            .center_y()
            .radius(7.)
            .fill(t.field_bg)
            .child(icon(&icons::SEARCH, 12.).color(t.text_muted).a11y_hidden())
            .child(el().grow(1.).min_w(0.).child(field))
            .children((!query.text.is_empty()).then(|| {
                chrome::toolbar_button("kb-tag-clear", "清除标签筛选", &icons::CLOSE, false, t)
                    .on_press_tx(|s: &mut DesktopState, tx| {
                        s.kb.tag_query.replace_text("");
                        tx.scroll_to_instant("kb-tag-list", 0., 0.);
                        tx.focus("kb-tag-query", false);
                    })
            })),
    )
}

fn back(kb_id: &KbId, label: &str, t: &PigcodeTheme) -> El {
    let id = kb_id.clone();
    let tag = label.to_owned();
    row()
        .key("kb-tag-selected")
        .center_y()
        .w_full()
        .gap(4.)
        .pr(4.)
        .child(chrome::control(
            row()
                .key("kb-tag-back")
                .role("button")
                .label("返回标签列表")
                .help("返回标签列表")
                .h(29.)
                .grow(1.)
                .min_w(0.)
                .px(7.)
                .gap(6.)
                .center_y()
                .on_press_tx(|s: &mut DesktopState, tx| {
                    s.kb_select_tag_filter(None);
                    tx.instant();
                })
                .child(
                    icon(&icons::CHEVRON_LEFT, 12.)
                        .color(t.text_muted)
                        .a11y_hidden(),
                )
                .child(
                    text(format!("#{label}"))
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate()
                        .grow(1.)
                        .min_w(0.),
                ),
            false,
            t,
        ))
        .child(
            chrome::toolbar_button(
                "kb-tag-search-notes",
                "在库内继续搜索这个标签",
                &icons::SEARCH,
                false,
                t,
            )
            .on_press(move |s: &mut DesktopState| {
                s.kb_follow_note_link(
                    &id,
                    &tag,
                    s.kb.active_pane,
                    pigcode_kb::LinkKind::Tag,
                    crate::ui::kb::links::Action::Preview,
                );
            }),
        )
}

fn tag_item(tag: &str, count: usize, filtering: bool, t: &PigcodeTheme) -> El {
    let name = tag.to_owned();
    let indent = if filtering {
        0.
    } else {
        (tag.matches('/').count() as f32 * 12.).min(48.)
    };
    let label = if filtering {
        tag
    } else {
        tag.rsplit('/').next().unwrap_or(tag)
    };
    chrome::control(
        row()
            .key(format!("kb-tag-item-{tag}"))
            .role("button")
            .label(format!("按标签 #{tag} 筛选，{count} 篇"))
            .help(format!("#{tag}"))
            .w_full()
            .h(27.)
            .pl(18. + indent)
            .pr(8.)
            .gap(6.)
            .center_y()
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_select_tag_filter(Some(name.clone()));
                tx.instant();
            })
            .child(icon(&ICON_TAG, 12.).color(t.text_muted).a11y_hidden())
            .child(
                text(label.to_string())
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .truncate()
                    .grow(1.)
                    .shrink()
                    .min_w(0.),
            )
            .child(text(count.to_string()).font(t.ty_small).color(t.text_muted)),
        false,
        t,
    )
}

fn note(host_id: &pigcode_protocol::HostId, kb_id: &KbId, path: &str, t: &PigcodeTheme) -> El {
    let host = host_id.clone();
    let library = kb_id.clone();
    let rel = path.to_owned();
    let title = filename_stem_from_rel_path(path);
    let folder = path.rsplit_once('/').map(|(parent, _)| parent);
    chrome::control(
        row()
            .key(format!("kb-tag-hit-{path}"))
            .role("button")
            .label(format!("打开标签筛选结果 {path}"))
            .help(path.to_owned())
            .w_full()
            .h(27.)
            .pl(18.)
            .pr(8.)
            .gap(6.)
            .center_y()
            .on_press_tx(move |s: &mut DesktopState, tx| {
                tx.instant();
                let pane = s.kb_click_pane(s.kb.active_pane, tx);
                s.kb_open_note(
                    host.clone(),
                    library.clone(),
                    rel.clone(),
                    pane,
                    false,
                    None,
                );
            })
            .child(
                icon(&icons::FILE_TEXT, 12.)
                    .color(t.text_muted)
                    .a11y_hidden(),
            )
            .child(
                text(title)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate()
                    .grow(1.)
                    .shrink()
                    .min_w(0.),
            )
            .children(folder.map(|s| {
                text(s.to_owned())
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .max_w(72.)
                    .truncate()
            })),
        false,
        t,
    )
}

pub(super) fn build_tags_section(
    state: &DesktopState,
    host_id: &pigcode_protocol::HostId,
    kb_id: &KbId,
    t: &PigcodeTheme,
) -> El {
    let cache = state.kb.caches.get(kb_id);
    let total = cache.map_or(0, |c| c.tag_counts.len());
    let expanded = state.kb.sidebar_tags_open;
    let mut section =
        col()
            .key("kb-section-tags-wrap")
            .w_full()
            .gap(1.)
            .child(build_collapsible_section_header(
                "kb-section-tags",
                "标签",
                total,
                expanded,
                t,
                |s| s.kb.sidebar_tags_open = !s.kb.sidebar_tags_open,
            ));
    if !expanded {
        return section;
    }
    let Some(cache) = cache else {
        return section;
    };
    let selected = state.kb.selected_tag.as_deref();
    let filtering = !state.kb.tag_query.text.trim().is_empty();
    let indices = if let Some(tag) = selected {
        section = section.child(back(kb_id, tag, t));
        None
    } else {
        if total > 8 || filtering {
            section = section.child(search(state, t));
        }
        Some(cache.tag_counts.matching(&state.kb.tag_query.text))
    };
    let count = if let Some(tag) = selected {
        cache.tag_counts.items(tag).len()
    } else {
        indices.as_ref().map_or(0, |v| v.len())
    };
    if count == 0 {
        let message = if selected.is_some() {
            "该标签下暂无笔记"
        } else if filtering {
            "没有匹配的标签"
        } else {
            "暂无标签"
        };
        return section.child(
            el().w_full()
                .pl(22.)
                .py(6.)
                .child(text(message).font(t.ty_small).color(t.text_muted)),
        );
    }
    let id = kb_id.clone();
    let host = host_id.clone();
    let theme = t.clone();
    let for_notes = selected.is_some();
    let pane = if for_notes {
        "kb-tag-notes"
    } else {
        "kb-tag-list"
    };
    let build = move |s: &DesktopState, i: usize| {
        let Some(cache) = s.kb.caches.get(&id) else {
            return el();
        };
        if let Some(rows) = &indices {
            let Some((name, notes)) = rows
                .get(i)
                .and_then(|&idx| cache.tag_counts.entries.get(idx))
            else {
                return el();
            };
            tag_item(name, notes.len(), filtering, &theme)
        } else {
            let Some(tag) = s.kb.selected_tag.as_deref() else {
                return el();
            };
            let Some(hit) = cache
                .tag_counts
                .items(tag)
                .get(i)
                .and_then(|&n| cache.note_summaries.get(n))
            else {
                return el();
            };
            note(&host, &id, &hit.rel_path, &theme)
        }
    };
    if count <= 6 {
        return section.child(
            col()
                .key(pane)
                .on_mount(move |_: &mut DesktopState, tx| {
                    tx.scroll_into_view_in("kb-sections-scroll", pane)
                })
                .w_full()
                .gap(1.)
                .children((0..count).map(|i| build(state, i))),
        );
    }
    let items = col()
        .w_full()
        .gap(1.)
        .growth(rune::GrowthSpec::default())
        .virtual_rows(
            count,
            27.,
            move |_: &DesktopState, i| Cow::Owned(format!("{pane}-slot-{i}")),
            move |s: &DesktopState, i| el().w_full().child(build(s, i)),
        )
        .virtual_rows_version(pane)
        .virtual_rows_append_only()
        .virtual_overscan(0.5, 0.25);
    section.child(
        col()
            .key(pane)
            .on_mount(move |_: &mut DesktopState, tx| {
                tx.scroll_into_view_in("kb-sections-scroll", pane)
            })
            .h(167.)
            .w_full()
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(items),
    )
}
