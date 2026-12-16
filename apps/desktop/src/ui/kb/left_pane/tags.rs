//! Sidebar tag browser. The published note index and postings are always
//! swapped together. Neither typing in a note nor scrolling filters the vault.
use super::*;
use crate::ui::kb::chrome;
use rune_kit::TextInput;
use std::{cell::RefCell, rc::Rc};

#[derive(Debug, Clone, Default)]
pub(in crate::ui::kb) struct TagCatalog {
    entries: Vec<(String, Vec<usize>)>,
    pub(super) signature: u64,
    notes: RefCell<Option<NoteMatches>>,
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
    // Only unfiltered tag labels and their counts can be reused as a
    // group. Paths and filtered results are read from the current index.
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut paint = DefaultHasher::new();
    for (label, items) in &rows {
        (label, items.len()).hash(&mut paint);
    }
    TagCatalog {
        entries: rows.into_iter().collect(),
        signature: paint.finish(),
        visible: RefCell::default(),
        notes: RefCell::default(),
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

#[derive(Default)]
pub(in crate::ui::kb) struct TagNavigation {
    pub(in crate::ui::kb) note_query: rune::TextEdit,
    tag_choice: usize,
    note_choice: usize,
}

#[derive(Clone, Debug)]
struct NoteMatches {
    tag: String,
    query: String,
    rows: Rc<Vec<usize>>,
}

impl KbDataCache {
    fn tag_rows(&self, state: &DesktopState) -> Rc<Vec<usize>> {
        let Some(tag) = state.kb.selected_tag.as_deref() else {
            return self.tag_counts.matching(&state.kb.tag_query.text);
        };
        let query = &state.kb.tag_nav.note_query.text;
        if let Some(old) = &*self.tag_counts.notes.borrow()
            && old.tag == tag
            && old.query == *query
        {
            return old.rows.clone();
        }
        let needle = query.to_lowercase();
        let terms = needle.split_whitespace().collect::<Vec<_>>();
        let rows = Rc::new(
            self.tag_counts
                .items(tag)
                .iter()
                .copied()
                .filter(|&i| {
                    let Some(note) = self.note_summaries.get(i) else {
                        return false;
                    };
                    if terms.is_empty() {
                        return true;
                    }
                    let path = note.rel_path.to_lowercase();
                    terms.iter().all(|word| path.contains(word))
                })
                .collect::<Vec<_>>(),
        );
        *self.tag_counts.notes.borrow_mut() = Some(NoteMatches {
            tag: tag.to_owned(),
            query: query.clone(),
            rows: rows.clone(),
        });
        rows
    }
}

#[derive(Clone, Copy)]
enum List {
    Tags,
    Notes,
}
impl List {
    fn active(state: &DesktopState) -> Self {
        if state.kb.selected_tag.is_some() {
            Self::Notes
        } else {
            Self::Tags
        }
    }
    fn input(self) -> &'static str {
        match self {
            Self::Tags => "kb-tag-query",
            Self::Notes => "kb-tag-note-query",
        }
    }
    fn viewport(self) -> &'static str {
        match self {
            Self::Tags => "kb-tag-list",
            Self::Notes => "kb-tag-notes",
        }
    }
    fn query(self, s: &DesktopState) -> &rune::TextEdit {
        match self {
            Self::Tags => &s.kb.tag_query,
            Self::Notes => &s.kb.tag_nav.note_query,
        }
    }
    fn query_mut(self, s: &mut DesktopState) -> &mut rune::TextEdit {
        match self {
            Self::Tags => &mut s.kb.tag_query,
            Self::Notes => &mut s.kb.tag_nav.note_query,
        }
    }
    fn choice(self, s: &DesktopState, len: usize) -> usize {
        let i = match self {
            Self::Tags => s.kb.tag_nav.tag_choice,
            Self::Notes => s.kb.tag_nav.note_choice,
        };
        i.min(len.saturating_sub(1))
    }
    fn select(self, s: &mut DesktopState, i: usize) {
        match self {
            Self::Tags => s.kb.tag_nav.tag_choice = i,
            Self::Notes => s.kb.tag_nav.note_choice = i,
        }
    }
    fn reset(self, s: &mut DesktopState, tx: &mut Tx) {
        self.query_mut(s).replace_text("");
        self.select(s, 0);
        tx.scroll_to_instant(self.viewport(), 0., 0.);
        tx.focus(self.input(), false);
    }
    fn reveal(self, s: &DesktopState, tx: &mut Tx) {
        tx.scroll_into_view_in("kb-sections-scroll", "kb-section-tags-wrap");
        if let Some(c) =
            s.kb.active_kb_id
                .as_ref()
                .and_then(|kb| s.kb.caches.get(kb))
        {
            let n = c.tag_rows(s).len();
            if n > 0 {
                let i = self.choice(s, n);
                let pane = self.viewport();
                tx.scroll_center_unless_visible_in_instant(pane, format!("{pane}-slot-{i}"));
            }
        }
    }

    fn control(self, s: &mut DesktopState, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
        if self.query(s).preedit().is_some() {
            return false;
        }
        match ev.key {
            Key::Escape => {
                if !self.query(s).text.is_empty() {
                    self.reset(s, tx);
                } else if matches!(self, Self::Notes) {
                    s.kb_tag_back(tx);
                } else {
                    s.kb_refocus_writer(tx);
                }
            }
            Key::Up | Key::Down | Key::Enter => {
                let Some(lib) = s.kb.active_kb() else {
                    return false;
                };
                let Some(c) = s.kb.caches.get(&lib.id) else {
                    return false;
                };
                let hits = c.tag_rows(s);
                if hits.is_empty() {
                    return true;
                }
                let i = self.choice(s, hits.len());
                if ev.key != Key::Enter {
                    let next =
                        (i + if ev.key == Key::Up { hits.len() - 1 } else { 1 }) % hits.len();
                    self.select(s, next);
                    self.reveal(s, tx);
                } else {
                    match self {
                        Self::Tags => {
                            let name = c.tag_counts.entries[hits[i]].0.clone();
                            s.kb_tag_choose(name, i, tx);
                        }
                        Self::Notes => {
                            let Some(n) = c.note_summaries.get(hits[i]) else {
                                return true;
                            };
                            let (host, id, path) =
                                (lib.host_id.clone(), lib.id.clone(), n.rel_path.clone());
                            let pane =
                                s.kb_destination(s.kb.active_pane, ev.mods.cmd || ev.mods.ctrl);
                            s.kb_open_note(host, id, path, pane, false, None);
                            tx.focus("kb-workspace-root", false);
                        }
                    }
                }
            }
            _ => return false,
        }
        tx.instant();
        true
    }
}

impl DesktopState {
    fn kb_tag_choose(&mut self, tag: String, i: usize, tx: &mut Tx) {
        self.kb.tag_nav.tag_choice = i;
        self.kb.selected_tag = Some(tag);
        self.kb.tag_nav.note_query = Default::default();
        self.kb.tag_nav.note_choice = 0;
        tx.focus_when_shown(List::Notes.input(), false);
        tx.instant();
    }
    fn kb_tag_back(&mut self, tx: &mut Tx) {
        self.kb.selected_tag = None;
        self.kb.tag_nav.note_query = Default::default();
        tx.focus_when_shown(List::Tags.input(), false);
        tx.instant();
    }
}

fn search(state: &DesktopState, count: usize, t: &PigcodeTheme) -> El {
    let list = List::active(state);
    let query = list.query(state);
    let (label, help) = match list {
        List::Tags => ("筛选标签", "输入标签名，上下键选择，回车查看所属笔记"),
        List::Notes => (
            "筛选笔记或路径",
            if cfg!(target_os = "macos") {
                "上下键选择，回车打开，⌘Enter 在另一侧打开"
            } else {
                "上下键选择，回车打开，Ctrl+Enter 在另一侧打开"
            },
        ),
    };
    let field = TextInput::new(query)
        .plain()
        .width(None)
        .label(label)
        .placeholder(label)
        .on_edit(move |s: &mut DesktopState| list.query_mut(s))
        .on_change(move |s: &mut DesktopState, tx| {
            s.kb_record_input();
            if list.query(s).preedit().is_none() {
                list.select(s, 0);
                tx.scroll_to_instant(list.viewport(), 0., 0.);
                tx.scroll_into_view_in("kb-sections-scroll", "kb-section-tags-wrap");
            }
        })
        .on_key(move |s: &mut DesktopState, e, tx| list.control(s, e, tx))
        .build(&t.kit)
        .key(list.input())
        .on_focus_within_change(move |s: &mut DesktopState, active, tx| {
            if active {
                list.reveal(s, tx);
            }
            tx.instant();
        })
        .focus_return("kb-workspace-root");
    let clear = if matches!(list, List::Tags) {
        "清除标签筛选"
    } else {
        "清除笔记筛选"
    };
    row().key("kb-tag-search").w_full().px(6.).py(3.).child(
        row()
            .w_full()
            .h(29.)
            .px(7.)
            .gap(5.)
            .center_y()
            .radius(7.)
            .fill(t.field_bg)
            .help(help)
            .child(icon(&icons::SEARCH, 12.).color(t.text_muted).a11y_hidden())
            .child(el().grow(1.).min_w(0.).child(field))
            .children(
                (!query.text.is_empty() || matches!(list, List::Notes)).then(|| {
                    text(format!("{count} 项"))
                        .key("kb-tag-match-count")
                        .font(t.ty_small)
                        .color(t.text_secondary)
                }),
            )
            .children((!query.text.is_empty()).then(|| {
                chrome::toolbar_button("kb-tag-clear", clear, &icons::CLOSE, false, t)
                    .size(20., 20.)
                    .on_press_tx(move |s: &mut DesktopState, tx| list.reset(s, tx))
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
                    s.kb_tag_back(tx);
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

fn tag_item(
    tag: &str,
    count: usize,
    filtering: bool,
    index: usize,
    selected: bool,
    t: &PigcodeTheme,
) -> El {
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
        text(label.to_string())
            .font(t.ty_caption.lh(27.))
            .color(t.text_secondary)
            .truncate()
            .shrink_by(0.)
            .min_w(0.)
            .checked(selected)
            .role("button")
            .label(format!("按标签 #{tag} 筛选，{count} 篇"))
            .help(format!("#{tag}"))
            .w_full()
            .h(27.)
            .pl(36. + indent)
            .pr(16. + (count.max(1).ilog10() + 1) as f32 * t.ty_small.size)
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_tag_choose(name.clone(), index, tx);
            })
            .child(
                icon(&ICON_TAG, 12.)
                    .color(t.text_muted)
                    .absolute(18. + indent, 7.5)
                    .a11y_hidden(),
            )
            .child(
                text(count.to_string())
                    .font(t.ty_small.lh(27.))
                    .color(t.text_muted)
                    .h(27.)
                    .pin(None, Some(0.), Some(8.), None),
            ),
        selected,
        t,
    )
}

fn note(
    host_id: &pigcode_protocol::HostId,
    kb_id: &KbId,
    path: &str,
    selected: bool,
    t: &PigcodeTheme,
) -> El {
    let host = host_id.clone();
    let library = kb_id.clone();
    let rel = path.to_owned();
    let title = filename_stem_from_rel_path(path);
    let folder = path.rsplit_once('/').map(|(parent, _)| parent);
    chrome::control(
        row()
            .checked(selected)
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
        selected,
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
    let list = List::active(state);
    let indices = cache.tag_rows(state);
    let count = indices.len();
    let filtering = !list.query(state).text.trim().is_empty();
    let selected = state.kb.selected_tag.as_deref();
    if let Some(tag) = selected {
        section = section.child(back(kb_id, tag, t));
    }
    if total > 0 || filtering || selected.is_some() {
        section = section.child(search(state, count, t));
    }
    if count == 0 {
        let msg = match (list, filtering) {
            (List::Tags, false) => "暂无标签",
            (List::Tags, true) => "没有匹配的标签",
            (List::Notes, false) => "该标签下暂无笔记",
            (List::Notes, true) => "没有匹配的笔记",
        };
        return section.child(
            el().w_full()
                .pl(22.)
                .py(6.)
                .child(text(msg).font(t.ty_small).color(t.text_muted)),
        );
    }
    let host = host_id.clone();
    let id = kb_id.clone();
    let pane = list.viewport();
    let theme = t.clone();
    let style = navigation_style(t);
    let chosen = list.query(state).focused.then(|| list.choice(state, count));
    let build = move |s: &DesktopState, i: usize| {
        let Some(cache) = s.kb.caches.get(&id) else {
            return el();
        };
        let Some(&index) = indices.get(i) else {
            return el();
        };
        let current = chosen == Some(i);
        match list {
            List::Tags => {
                let Some((name, notes)) = cache.tag_counts.entries.get(index) else {
                    return el();
                };
                memo(
                    format!("kb-tag-item-{name}"),
                    (style, i, filtering, current, notes.len()),
                    || tag_item(name, notes.len(), filtering, i, current, &theme),
                )
            }
            List::Notes => {
                let Some(n) = cache.note_summaries.get(index) else {
                    return el();
                };
                memo(
                    format!("kb-tag-hit-{}", n.rel_path),
                    (style, &id, &host, current),
                    || note(&host, &id, &n.rel_path, current, &theme),
                )
            }
        }
    };
    // Keep both the filter and keyboard selection visible when the
    // library tools share their own scroll viewport on short windows.
    // Seven headers, including review, plus filter and padding. When the
    // user deliberately shrinks the tools, let the outer list scroll.
    let reserve = 7. * resize::TOOL_ROW + 35. + 13. + if selected.is_some() { 30. } else { 0. };
    let limit = section_limit(state);
    let min_rows = if selected.is_some() && limit < 155. {
        1.
    } else {
        2.
    };
    let max_rows = ((limit - reserve) / 28.).floor().max(min_rows) as usize;
    let list_box = col()
        .key(pane)
        .w_full()
        // Revealing on every layout would pull the scroll view back to
        // tags when the user tries to reach bookmarks or the trash.
        .on_mount(|_: &mut DesktopState, tx| {
            tx.scroll_into_view_in("kb-sections-scroll", "kb-section-tags-wrap");
            tx.live_only();
        });
    if count <= max_rows {
        return section.child(
            list_box
                .gap(1.)
                .children((0..count).map(|i| build(state, i))),
        );
    }
    let focus = chosen.map(|i| format!("{pane}-slot-{i}"));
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
        .virtual_selected_row(focus.as_deref())
        .reveal_selected(true)
        .virtual_overscan(0.2, 0.1);
    section.child(
        list_box
            .h((max_rows * 28 - 1) as f32)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(items),
    )
}
