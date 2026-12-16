//! `⌘O` Quick Switcher floating modal for instant note switching across active or all KBs
//! backed by live `kb.search` RPC + recent notes.

use pigcode_protocol::HostId;
use pigcode_protocol::kb::KbId;
use rune::{Color, El, Key, KeyEvent, ScrollSpec, Tx, col, el, hairline, icon, row, text};
use rune_kit::TextInput;

use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::settings::instant_interactive;
use crate::ui::theme::{HostDotColor, PigcodeTheme};

#[derive(Clone)]
enum ResultKind {
    Note,
    View(String),
    NoteType(String),
}

impl ResultKind {
    fn label(&self) -> &'static str {
        match self {
            Self::Note => "打开笔记",
            Self::View(_) => "打开数据视图",
            Self::NoteType(_) => "管理笔记类型",
        }
    }
}

struct SwitcherEntry {
    kind: ResultKind,
    host_id: HostId,
    kb_id: KbId,
    kb_name: String,
    host_dot: Option<HostDotColor>,
    rel_path: String,
    title: String,
    snippet: Option<String>,
    is_recent: bool,
    via_graph: bool,
    detail: Option<String>,
    terms: Vec<String>,
}

fn explanation(hit: &pigcode_protocol::KbSearchHit) -> Option<String> {
    let has = |field: &str| hit.matched_fields.iter().any(|s| s == field);
    if hit.via_graph() {
        return None;
    }
    let mut details = Vec::new();
    if let Some(p) = &hit.passage
        && !p.headings.is_empty()
    {
        details.push(p.headings.join(" › "));
    }
    let matched = if has("question") {
        "命中"
    } else if has("aliases") {
        "别名"
    } else if has("title") {
        "标题"
    } else if has("path") {
        "路径"
    } else if has("body") {
        "正文"
    } else {
        ""
    };
    if !matched.is_empty() && !hit.matched_terms.is_empty() {
        details.push(format!(
            "{matched} · {}",
            hit.matched_terms
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join("、")
        ));
    }
    if has("properties") {
        details.push("属性匹配".into());
    }
    (!details.is_empty()).then(|| details.join("    "))
}

fn collect_entries(state: &DesktopState) -> Vec<SwitcherEntry> {
    let q = state.kb.quick_switcher.query.text.trim().to_lowercase();
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let filtered = state.kb.quick_switcher.filter.field.is_some();

    // Keep recent notes at the top even when the live response is full.
    if q.is_empty() && !filtered {
        for (host_id, kb_id, rel_path, title) in &state.kb.quick_switcher.recent {
            if !state.kb.quick_switcher.scope_all_kbs
                && state.kb.active_kb_id.as_ref() != Some(kb_id)
            {
                continue;
            }
            if !seen.insert((host_id.clone(), kb_id.clone(), rel_path.clone()))
                || !state
                    .kb
                    .kbs
                    .iter()
                    .any(|kb| kb.id == *kb_id && kb.host_id == *host_id)
            {
                continue;
            }
            let kb_name = state
                .kb
                .kb_by_id(kb_id)
                .map_or_else(|| kb_id.0.clone(), |k| k.name.clone());
            let host_dot = state
                .host_meta(&host_id.0)
                .filter(|h| !h.is_local)
                .map(|h| h.dot);
            out.push(SwitcherEntry {
                kind: ResultKind::Note,
                host_id: host_id.clone(),
                kb_id: kb_id.clone(),
                kb_name,
                host_dot,
                rel_path: rel_path.clone(),
                title: title.clone(),
                snippet: None,
                is_recent: true,
                via_graph: false,
                detail: None,
                terms: Vec::new(),
            });
        }
    }

    if !filtered && !q.is_empty() && !q.contains('#') {
        for kb in &state.kb.kbs {
            if !state.kb.quick_switcher.scope_all_kbs
                && state.kb.active_kb_id.as_ref() != Some(&kb.id)
            {
                continue;
            }
            let Some(cache) = state.kb.caches.get(&kb.id) else {
                continue;
            };
            let mut add = |kind: ResultKind, name: &str, category: &str, slug: &str| {
                if !format!("{category} {name} {slug}")
                    .to_lowercase()
                    .contains(&q)
                {
                    return;
                }
                out.push(SwitcherEntry {
                    kind,
                    host_id: kb.host_id.clone(),
                    kb_id: kb.id.clone(),
                    kb_name: kb.name.clone(),
                    host_dot: state
                        .host_meta(&kb.host_id.0)
                        .filter(|host| !host.is_local)
                        .map(|h| h.dot),
                    title: name.to_owned(),
                    rel_path: category.into(),
                    snippet: None,
                    is_recent: false,
                    via_graph: false,
                    detail: None,
                    terms: Vec::new(),
                });
            };
            for view in &cache.views {
                let category = match view.layout {
                    pigcode_protocol::kb::KbViewLayout::Table => "数据视图 · 表格",
                    pigcode_protocol::kb::KbViewLayout::Card => "数据视图 · 卡片",
                    pigcode_protocol::kb::KbViewLayout::Board => "数据视图 · 看板",
                };
                add(
                    ResultKind::View(view.slug.clone()),
                    &view.name,
                    category,
                    &view.slug,
                );
            }
            for nt in &cache.note_types {
                add(
                    ResultKind::NoteType(nt.slug.clone()),
                    &nt.name,
                    "笔记类型",
                    &nt.slug,
                );
            }
        }
    }

    // The first page can also contain previously opened notes.
    for (host_id, hit) in &state.kb.quick_switcher.results {
        if !seen.insert((
            host_id.clone(),
            hit.kb_id.clone(),
            hit.note.rel_path.clone(),
        )) {
            continue;
        }
        let kb_name = state
            .kb
            .kb_by_id(&hit.kb_id)
            .map_or_else(|| hit.kb_id.0.clone(), |k| k.name.clone());
        let host_dot = state
            .host_meta(&host_id.0)
            .filter(|h| !h.is_local)
            .map(|h| h.dot);
        out.push(SwitcherEntry {
            kind: ResultKind::Note,
            host_id: host_id.clone(),
            kb_id: hit.kb_id.clone(),
            kb_name,
            host_dot,
            rel_path: hit.note.rel_path.clone(),
            title: hit.note.title.clone(),
            snippet: hit.snippet.clone(),
            is_recent: false,
            via_graph: hit.via_graph(),
            detail: explanation(hit),
            terms: hit.matched_terms.clone(),
        });
    }

    // Cached metadata may be stale or missing body text. Do not
    // reinsert it when the host returned an authoritative empty page.
    let qs = &state.kb.quick_switcher;
    if filtered || (state.live_mode && (!qs.results.is_empty() || !qs.totals.is_empty())) {
        return out;
    }
    let (words, tags) = pigcode_kb::index::split_search_text(&q);
    for kb in &state.kb.kbs {
        if !state.kb.quick_switcher.scope_all_kbs && state.kb.active_kb_id.as_ref() != Some(&kb.id)
        {
            continue;
        }
        if let Some(cache) = state.kb.caches.get(&kb.id) {
            for note in &cache.note_summaries {
                if out.len() >= 30 {
                    return out;
                }
                let matches = tags.iter().all(|tag| {
                    note.tags.iter().any(|t| {
                        let lower = t.to_lowercase();
                        lower == *tag
                            || lower
                                .strip_prefix(tag)
                                .is_some_and(|suffix| suffix.starts_with('/'))
                    })
                }) && (words.is_empty()
                    || note.title.to_lowercase().contains(&words)
                    || note.rel_path.to_lowercase().contains(&words)
                    || note
                        .tags
                        .iter()
                        .any(|tg| tg.to_lowercase().contains(&words))
                    || note
                        .aliases
                        .iter()
                        .any(|a| a.to_lowercase().contains(&words)));
                if matches
                    && seen.insert((kb.host_id.clone(), kb.id.clone(), note.rel_path.clone()))
                {
                    let host_dot = state
                        .host_meta(&kb.host_id.0)
                        .filter(|h| !h.is_local)
                        .map(|h| h.dot);
                    out.push(SwitcherEntry {
                        kind: ResultKind::Note,
                        host_id: kb.host_id.clone(),
                        kb_id: kb.id.clone(),
                        kb_name: kb.name.clone(),
                        host_dot,
                        rel_path: note.rel_path.clone(),
                        title: note.title.clone(),
                        snippet: None,
                        is_recent: false,
                        via_graph: false,
                        detail: None,
                        terms: Vec::new(),
                    });
                }
            }
        }
    }

    out
}

/// Resolve against the local buffer so edits made since the last index
/// update cannot direct the reader to an unrelated block at an old offset.
pub(super) fn best_block(
    doc: &pigcode_kb::DocumentBuffer,
    query: &str,
) -> Option<pigcode_kb::BlockId> {
    let phrase = query.to_lowercase();
    let terms: Vec<_> = phrase.split_whitespace().collect();
    if terms.is_empty() {
        return None;
    }
    let mut best = None;
    let mut count = 0;
    for block in doc.blocks() {
        let raw = block.raw.to_lowercase();
        if raw.contains(&phrase) {
            return Some(block.id);
        }
        let hits = terms.iter().filter(|t| raw.contains(**t)).count();
        if hits > count {
            best = Some(block.id);
            count = hits;
        }
    }
    best
}

fn search_reveal(
    state: &DesktopState,
    host: &HostId,
    kb: &KbId,
    path: &str,
) -> Option<crate::host_bridge::KbReveal> {
    let qs = &state.kb.quick_switcher;
    let (_, hit) = qs
        .results
        .iter()
        .find(|(h, hit)| h == host && &hit.kb_id == kb && hit.note.rel_path == path)?;
    if let Some(p) = &hit.passage {
        return Some(crate::host_bridge::KbReveal::Passage {
            note_key: hit.note.note_key.clone(),
            content_sha256: hit.note.content_sha256.clone().unwrap_or_default(),
            target: crate::host_bridge::KbPassageTarget::Block {
                index: p.block_index,
                sha256: p.block_sha256.clone(),
            },
        });
    }
    if !hit.matched_fields.iter().any(|s| s == "body") {
        return None;
    }
    let (words, _) = pigcode_kb::index::split_search_text(&qs.query.text);
    (!words.is_empty()).then_some(crate::host_bridge::KbReveal::Search(words))
}

fn open_result(
    state: &mut DesktopState,
    host: HostId,
    kb: KbId,
    path: String,
    kind: ResultKind,
    beside: bool,
) {
    let pane = state.kb_destination(
        state.kb.active_pane,
        beside && !matches!(kind, ResultKind::NoteType(_)),
    );
    let reveal = search_reveal(state, &host, &kb, &path);
    state.kb_close_quick_switcher();
    state.nav = crate::state::PrimaryNav::KnowledgeBase;
    if state.kb.active_kb_id.as_ref() != Some(&kb) {
        state.kb_select_active(kb.clone());
    }
    match kind {
        ResultKind::Note => state.kb_open_at(host, kb, path, pane, false, reveal),
        ResultKind::View(slug) => state.kb_open_data_view(Some(slug), pane),
        ResultKind::NoteType(slug) => {
            if let Some(nt) = state
                .kb
                .caches
                .get(&kb)
                .and_then(|cache| cache.note_types.iter().find(|nt| nt.slug == slug))
                .cloned()
            {
                state.kb_open_manage_types_modal();
                state.kb_load_type_editor_draft(&nt);
            }
        }
    }
}

pub(super) fn finish_queued_open(state: &mut DesktopState) {
    let qs = &mut state.kb.quick_switcher;
    if qs.open
        && qs.pending_hosts.is_empty()
        && let Some(beside) = qs.queued_open.take()
    {
        open_selected(state, beside);
    }
}

fn open_selected(state: &mut DesktopState, beside: bool) {
    if let Some(entry) = collect_entries(state)
        .into_iter()
        .nth(state.kb.quick_switcher.selected_idx)
    {
        open_result(
            state,
            entry.host_id,
            entry.kb_id,
            entry.rel_path,
            entry.kind,
            beside,
        );
    }
}

pub fn handle_quick_switcher_key(state: &mut DesktopState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if state.kb.quick_switcher.query.preedit().is_some()
        || state.kb.quick_switcher.filter.value.preedit().is_some()
    {
        return false;
    }
    match ev.key {
        Key::Escape if state.kb.quick_switcher.filter.menu => {
            state.kb.quick_switcher.filter.menu = false
        }
        Key::Escape => state.kb_close_quick_switcher(),
        Key::Tab => {
            state.kb_choose_search_scope(!state.kb.quick_switcher.scope_all_kbs);
        }
        Key::Down | Key::Up => {
            let count = collect_entries(state).len();
            if count > 0 {
                let qs = &mut state.kb.quick_switcher;
                if ev.key == Key::Down && qs.selected_idx + 1 >= count && !qs.next_pages.is_empty()
                {
                    state.kb_search_next_page();
                    return true;
                }
                let step = if ev.key == Key::Down { 1 } else { count - 1 };
                qs.selected_idx = (qs.selected_idx + step) % count;
                tx.scroll_into_view_in("kb-qs-results", format!("kb-qs-item-{}", qs.selected_idx));
            }
        }
        Key::Enter => {
            let beside = ev.mods.cmd || ev.mods.ctrl;
            if state.kb.quick_switcher.due.is_some() {
                state.kb_trigger_quick_switcher_search();
            }
            if !state.kb.quick_switcher.pending_hosts.is_empty()
                && collect_entries(state).is_empty()
            {
                state.kb.quick_switcher.queued_open = Some(beside);
            } else {
                open_selected(state, beside);
                if !state.kb.quick_switcher.open {
                    tx.focus_when_shown("kb-workspace-root", false);
                }
            }
        }
        _ => return false,
    }
    true
}

pub fn mount_kb_quick_switcher(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    if !state.kb.quick_switcher.open {
        return;
    }

    let entries = collect_entries(state);
    let qs = &state.kb.quick_switcher;
    let busy = !qs.pending_hosts.is_empty() || qs.due.is_some();
    let failed = !qs.failed_hosts.is_empty();
    let selected_idx = state
        .kb
        .quick_switcher
        .selected_idx
        .min(entries.len().saturating_sub(1));
    let cursor = t.interactive_cursor();
    let (words, _) = pigcode_kb::index::split_search_text(&qs.query.text);
    let lowered = words.to_lowercase();
    let default_terms = lowered
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let marked = |value: String, style: rune::TextStyle, color: Color, terms: &[String]| {
        let mut line = text(value.clone()).font(style).color(color).truncate();
        for term in (if terms.is_empty() {
            &default_terms[..]
        } else {
            terms
        })
        .iter()
        .take(12)
        {
            for (a, b) in crate::workspace_fs::find_matches_in_line(&value, term)
                .into_iter()
                .take(10)
            {
                line = line.text_highlight(
                    rune::TextHighlight::new(
                        a..b,
                        t.warning.alpha(if t.dark { 0.26 } else { 0.19 }),
                    )
                    .radius(2.),
                );
            }
        }
        line
    };

    let backdrop = el()
        .key("kb-quick-switcher-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(if t.dark {
            Color::BLACK.alpha(0.45)
        } else {
            Color::BLACK.alpha(0.18)
        })
        .on_press(|s: &mut DesktopState| s.kb_close_quick_switcher())
        .a11y_hidden();

    let search_input = TextInput::new(&state.kb.quick_switcher.query)
        .plain()
        .label("搜索笔记、正文、路径或标签")
        .placeholder("搜索标题、路径、#标签，或输入完整问题…")
        .width(None)
        .on_edit(|s: &mut DesktopState| &mut s.kb.quick_switcher.query)
        .on_key(|s: &mut DesktopState, ev, tx| handle_quick_switcher_key(s, ev, tx))
        .on_change(|s: &mut DesktopState, tx| {
            s.kb_record_input();
            if s.kb.quick_switcher.query.preedit().is_none() {
                s.kb_schedule_search(tx);
                tx.scroll_into_view_in("kb-qs-results", "kb-qs-item-0");
            }
        })
        .build(&t.kit)
        .key("kb_quick_switcher_input")
        .on_mount(|_: &mut DesktopState, tx| tx.focus("kb_quick_switcher_input", false));

    let search_row = row()
        .w_full()
        .h(46.0)
        .px(14.0)
        .gap(10.0)
        .center_y()
        .child(icon(&icons::SEARCH, 15.0).color(t.text_muted).a11y_hidden())
        .child(el().grow(1.0).shrink().min_w(0.0).child(search_input))
        .children(state.kb.active_kb().map(|_| super::ask::entry(t)))
        .children(super::saved_search::note_pin(state, t))
        .child(instant_interactive(
            el().key("kb-qs-esc")
                .role("button")
                .label("关闭快速切换器")
                .cursor(cursor)
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .border(0.5, t.hairline)
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| s.kb_close_quick_switcher())
                .child(text("Esc").font(t.ty_small).color(t.text_muted)),
        ));

    let all_kbs = state.kb.quick_switcher.scope_all_kbs;
    let scope_strip = row()
        .w_full()
        .h(34.0)
        .px(12.0)
        .gap(4.0)
        .center_y()
        .child(scope_pill(
            "kb-qs-scope-active",
            "当前知识库",
            !all_kbs,
            t,
            |s| {
                s.kb_choose_search_scope(false);
            },
        ))
        .child(scope_pill(
            "kb-qs-scope-all",
            "全部主机知识库",
            all_kbs,
            t,
            |s| {
                s.kb_choose_search_scope(true);
            },
        ))
        .child(super::search_filter::button(qs, t))
        .child(el().grow(1.))
        .child(super::chrome::control(
            row()
                .key("kb-qs-related")
                .role("button")
                .label("包含相关笔记")
                .help("额外显示双链相邻笔记及部分关键词匹配")
                .checked(qs.related)
                .px(8.)
                .h(23.)
                .gap(5.)
                .center_y()
                .child(
                    icon(&super::ICON_GRAPH, 12.)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text("包含相关笔记")
                        .font(t.ty_caption)
                        .color(if qs.related {
                            t.text_primary
                        } else {
                            t.text_secondary
                        }),
                )
                .on_press_tx(|s: &mut DesktopState, tx| {
                    s.kb.quick_switcher.related = !s.kb.quick_switcher.related;
                    s.kb_trigger_quick_switcher_search();
                    tx.focus("kb_quick_switcher_input", false);
                    tx.scroll_to_instant("kb-qs-results", 0., 0.);
                }),
            qs.related,
            t,
        ));

    let mut list = col()
        .key("kb-qs-results")
        .w_full()
        .max_h(if qs.filter.field.is_some() {
            299.
        } else {
            335.
        })
        .padding(8.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if entries.is_empty() {
        list = list.child(
            el().w_full().py(26.0).center().child(
                text(
                    if qs.filter.field.is_some() && qs.filter.condition().is_none() {
                        qs.filter.prompt()
                    } else if busy {
                        "正在搜索…".into()
                    } else if failed {
                        "未能完成搜索，请检查主机连接".into()
                    } else {
                        "没有匹配的结果".into()
                    },
                )
                .font(t.ty_caption)
                .color(t.text_muted),
            ),
        );
        if !busy
            && !failed
            && !qs.query.text.trim().is_empty()
            && state.kb.active_kb().is_some()
            && (qs.filter.field.is_none() || qs.filter.condition().is_some())
        {
            list = list.child(row().w_full().center().pb(14.).child(
                crate::ui::settings::pill_secondary_btn(
                    "kb-review-no-result",
                    "记录没找到的资料",
                    None,
                    false,
                    t,
                    DesktopState::kb_report_miss,
                ),
            ));
        }
    } else {
        let mut related = false;
        for (idx, entry) in entries.into_iter().enumerate() {
            if entry.via_graph && !related {
                related = true;
                list = list.child(
                    row()
                        .key("kb-qs-graph-section")
                        .h(25.)
                        .w_full()
                        .center_y()
                        .px(10.)
                        .gap(10.)
                        .child(text("双链相关笔记").font(t.ty_small).color(t.text_muted))
                        .child(hairline(t.hairline).grow(1.)),
                );
            }
            let active = idx == selected_idx;
            let hid = entry.host_id.clone();
            let kid = entry.kb_id.clone();
            let rel = entry.rel_path.clone();
            let kind = entry.kind.clone();
            let beside = (!matches!(kind, ResultKind::NoteType(_))).then(|| {
                let (host, kb, path, kind) = (hid.clone(), kid.clone(), rel.clone(), kind.clone());
                let button = super::chrome::toolbar_button(
                    format!("kb-qs-beside-{idx}"),
                    "在另一侧打开",
                    &super::ICON_SPLIT_H,
                    false,
                    t,
                )
                .label(format!("在另一侧打开 {}", entry.title))
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    tx.instant();
                    tx.focus_when_shown("kb-workspace-root", false);
                    open_result(
                        s,
                        host.clone(),
                        kb.clone(),
                        path.clone(),
                        kind.clone(),
                        true,
                    );
                });
                if active {
                    button
                } else {
                    button
                        .group_opacity(0., 1.)
                        .group_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
                }
            });
            let mut item = instant_interactive(
                row()
                    .key(format!("kb-qs-item-{idx}"))
                    .hover_group_pointer()
                    .role("option")
                    .checked(active)
                    .label(format!(
                        "{} {} ({})",
                        entry.kind.label(),
                        entry.title,
                        entry.rel_path
                    ))
                    .cursor(cursor)
                    .w_full()
                    .min_h(44.)
                    .px(10.0)
                    .py(5.0)
                    .gap(8.0)
                    .center_y()
                    .radius(8.0)
                    .fill(if active {
                        t.surface_active
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        tx.instant();
                        tx.focus_when_shown("kb-workspace-root", false);
                        open_result(
                            s,
                            hid.clone(),
                            kid.clone(),
                            rel.clone(),
                            kind.clone(),
                            tx.mods().cmd || tx.mods().ctrl,
                        );
                    })
                    .child(
                        icon(
                            match entry.kind {
                                ResultKind::View(_) => &icons::TABLE,
                                ResultKind::NoteType(_) => &icons::LAYOUT_GRID,
                                ResultKind::Note if entry.is_recent => &icons::CLOCK,
                                ResultKind::Note => &icons::FILE_TEXT,
                            },
                            13.5,
                        )
                        .color(if active { t.text_primary } else { t.text_muted })
                        .a11y_hidden(),
                    )
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(1.0)
                            .child(marked(entry.title, t.ty_ui, t.text_primary, &entry.terms))
                            .child(marked(
                                match entry.snippet {
                                    Some(snippet)
                                        if !snippet.is_empty() && snippet != entry.rel_path =>
                                    {
                                        format!("{}  ·  {}", entry.rel_path, snippet)
                                    }
                                    _ => entry.rel_path,
                                },
                                t.ty_small,
                                t.text_secondary,
                                &entry.terms,
                            ))
                            .children(entry.detail.map(|label| {
                                text(label).font(t.ty_small).color(t.text_muted).truncate()
                            })),
                    )
                    .children(
                        entry
                            .via_graph
                            .then(|| text("双链相关").font(t.ty_small).color(t.text_muted)),
                    )
                    .children(entry.host_dot.map(|dot| {
                        el().size(6.0, 6.0)
                            .radius(3.0)
                            .fill(dot.color(t.dark))
                            .a11y_hidden()
                    }))
                    .children(qs.scope_all_kbs.then(|| {
                        el().px(5.0).py(1.0).radius(4.0).fill(t.field_bg).child(
                            text(entry.kb_name)
                                .font(t.ty_small)
                                .color(t.text_secondary)
                                .max_w(100.0)
                                .truncate(),
                        )
                    }))
                    .children(beside),
            );
            if !active {
                item = item.hover(t.hover).press(t.selected);
            }
            list = list.child(item);
        }
    }

    let total = qs.totals.values().sum::<u64>();
    let status = if busy {
        "正在搜索…".to_owned()
    } else if failed {
        format!("{} 台主机未响应", qs.failed_hosts.len())
    } else if total > 0 {
        format!("{} / {total} 篇", qs.results.len())
    } else {
        String::new()
    };
    let footer = row()
        .w_full()
        .h(34.0)
        .px(14.0)
        .gap(8.0)
        .center_y()
        .child(
            text(if cfg!(target_os = "macos") {
                "↑↓ 选择 · ↵ 打开 · ⌘↵ 在另一侧打开 · Tab 切换范围 · Esc 关闭"
            } else {
                "↑↓ 选择 · Enter 打开 · Ctrl+Enter 在另一侧打开 · Tab 切换范围 · Esc 关闭"
            })
            .font(t.ty_small)
            .color(t.text_muted)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .truncate(),
        )
        .child(text(status).font(t.ty_small).color(t.text_secondary))
        .children((!busy && !qs.next_pages.is_empty()).then(|| {
            let label = if failed { "重试" } else { "加载更多" };
            instant_interactive(
                el().key("kb-qs-more")
                    .role("button")
                    .label(label)
                    .cursor(cursor)
                    .h(24.0)
                    .px(8.0)
                    .center()
                    .radius(6.0)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(|s: &mut DesktopState| s.kb_search_next_page())
                    .child(text(label).font(t.ty_caption).color(t.text_primary)),
            )
        }));

    let mut card = col()
        .key("kb-quick-switcher-card")
        .modal(true, |s: &mut DesktopState| s.kb_close_quick_switcher())
        .role("dialog")
        .label("知识库快速切换器")
        .w(580.0)
        .max_w(580.0)
        .shrink()
        .radius(14.0)
        .fill(t.elevated_bg.alpha(1.0))
        .border(0.5, t.hairline)
        .box_shadow(t.overlay_shadow_ambient)
        .box_shadow(t.overlay_shadow_key)
        .on_press(|_: &mut DesktopState| {})
        .child(search_row)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(scope_strip)
        .children(super::search_filter::input(qs, t))
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(list)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(footer);

    if let Some(trigger) = &qs.trigger {
        card = card.focus_return(trigger.clone());
    }

    let wrapper = col()
        .key("kb-quick-switcher-overlay")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(58.0)
        .items_center()
        .child(card);

    layer.push(backdrop);
    layer.push(wrapper);
    super::search_filter::menu(state, t, layer);
}

pub(crate) fn scene(s: &mut DesktopState, property: bool) {
    let Some(kb) = s.kb.active_kb().cloned() else {
        return;
    };
    let Some(source) =
        s.kb.caches
            .get(&kb.id)
            .and_then(|c| c.note_summaries.first())
            .cloned()
    else {
        return;
    };
    let owner = super::search_filter::fields(s)
        .into_iter()
        .find(|f| f.key == "owner");
    let q = &mut s.kb.quick_switcher;
    q.open = true;
    q.query.focused = true;
    q.related = !property;
    if let Some(owner) = owner
        && property
    {
        q.filter.restore(Some(&(owner, "小林".into())));
    } else {
        q.query.replace_text("两台设备同时修改后该怎么验收？");
    }
    for (i, (title, folder, heading, snippet, terms)) in [
        (
            "验证离线恢复",
            "任务",
            "验收条件",
            "在另一台设备上改动同一条便签，然后让第一台设备联网。",
            vec!["设备", "改动", "验收"],
        ),
        (
            "发布检查清单",
            "手册",
            "离线编辑",
            "如果其他设备也改了同一条便签，两份内容都应该能找回来。",
            vec!["设备", "修改"],
        ),
        (
            "核对更新说明",
            "任务",
            "冲突处理",
            "联网后，如果另一台设备也修改了同一条便签，请在原目录查找副本。",
            vec!["设备", "修改"],
        ),
        (
            "草稿为什么消失了",
            "复盘",
            "",
            "与搜索结果相隔 1 层双链",
            vec![],
        ),
    ]
    .into_iter()
    .enumerate()
    .take(if property { 1 } else { 4 })
    {
        let mut note = source.clone();
        note.title = title.into();
        note.rel_path = format!("{folder}/{title}.md");
        note.note_key = format!("path:{}", note.rel_path);
        q.results.push((
            kb.host_id.clone(),
            pigcode_protocol::KbSearchHit {
                kb_id: kb.id.clone(),
                note,
                score: 10. - i as f64,
                snippet: Some(snippet.into()),
                matched_anchor: None,
                matched_fields: if property {
                    vec!["properties".into()]
                } else if terms.is_empty() {
                    vec!["graph".into()]
                } else {
                    vec!["question".into(), "body".into()]
                },
                matched_terms: if property {
                    vec![]
                } else {
                    terms.into_iter().map(str::to_owned).collect()
                },
                passage: (!property && !heading.is_empty()).then(|| {
                    pigcode_protocol::KbSearchPassage {
                        block_index: 1,
                        block_sha256: String::new(),
                        headings: vec![heading.into()],
                        section_anchor: None,
                    }
                }),
            },
        ));
    }
    q.totals.insert(kb.host_id, q.results.len() as u64);
}

fn scope_pill(
    key: &'static str,
    label: &'static str,
    active: bool,
    t: &PigcodeTheme,
    on_press: fn(&mut DesktopState),
) -> El {
    let mut pill = instant_interactive(
        el().key(key)
            .role("tab")
            .checked(active)
            .label(label)
            .cursor(t.interactive_cursor())
            .h(22.0)
            .px(9.0)
            .radius(6.0)
            .center()
            .fill(if active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(on_press)
            .child(text(label).font(t.ty_caption).color(if active {
                t.text_primary
            } else {
                t.text_muted
            })),
    );
    if !active {
        pill = pill.hover(t.hover).press(t.selected);
    }
    pill
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::kb::state::{KbManageModal, KbTabKind};
    use pigcode_protocol::kb::KbViewLayout;
    #[test]
    fn quick_switcher_opens_views_and_note_types_in_their_own_library() {
        let mut state = DesktopState::default();
        state.load_kb_dataview_scene_fixture(KbViewLayout::Board);
        let kb = state.kb.active_kb_id.clone().unwrap();
        let view = state
            .kb
            .focused_tab()
            .unwrap()
            .data_view
            .as_ref()
            .unwrap()
            .view
            .clone();
        let cache = state.kb.caches.get_mut(&kb).unwrap();
        let nt = cache.note_types[0].clone();
        cache.views = vec![view.clone()];
        state.kb.quick_switcher.open = true;
        state
            .kb
            .quick_switcher
            .query
            .replace_text(view.name.clone());
        let v = collect_entries(&state)
            .into_iter()
            .find(|e| matches!(e.kind, ResultKind::View(_)))
            .unwrap();
        open_result(&mut state, v.host_id, v.kb_id, v.rel_path, v.kind, false);
        assert!(
            matches!(&state.kb.focused_tab().unwrap().kind,KbTabKind::DataView{slug:Some(s)} if s==&view.slug)
        );
        state.kb.quick_switcher.open = true;
        state.kb.quick_switcher.query.replace_text(nt.name.clone());
        let item = collect_entries(&state)
            .into_iter()
            .find(|e| matches!(e.kind, ResultKind::NoteType(_)))
            .unwrap();
        open_result(
            &mut state,
            item.host_id,
            item.kb_id,
            item.rel_path,
            item.kind,
            false,
        );
        assert_eq!(state.kb.manage_modal, Some(KbManageModal::ManageTypes));
        assert_eq!(
            state.kb.type_editor_draft.editing_slug.as_deref(),
            Some(nt.slug.as_str())
        );
    }
}
