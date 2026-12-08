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

struct SwitcherEntry {
    host_id: HostId,
    kb_id: KbId,
    kb_name: String,
    host_dot: Option<HostDotColor>,
    rel_path: String,
    title: String,
    snippet: Option<String>,
    is_recent: bool,
}

fn collect_entries(state: &DesktopState) -> Vec<SwitcherEntry> {
    let q = state.kb.quick_switcher.query.text.trim().to_lowercase();
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();

    // 1. Live `kb.search` results first
    for (host_id, hit) in &state.kb.quick_switcher.results {
        if !seen.insert((hit.kb_id.clone(), hit.note.rel_path.clone())) {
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
            host_id: host_id.clone(),
            kb_id: hit.kb_id.clone(),
            kb_name,
            host_dot,
            rel_path: hit.note.rel_path.clone(),
            title: hit.note.title.clone(),
            snippet: hit.snippet.clone(),
            is_recent: false,
        });
    }

    // 2. Supplement with recent notes & cached note summaries when results are still arriving or query is empty
    if q.is_empty() {
        for (host_id, kb_id, rel_path, title) in &state.kb.quick_switcher.recent {
            if !state.kb.quick_switcher.scope_all_kbs
                && state.kb.active_kb_id.as_ref() != Some(kb_id)
            {
                continue;
            }
            if !seen.insert((kb_id.clone(), rel_path.clone())) {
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
                host_id: host_id.clone(),
                kb_id: kb_id.clone(),
                kb_name,
                host_dot,
                rel_path: rel_path.clone(),
                title: title.clone(),
                snippet: None,
                is_recent: true,
            });
        }
    }

    for kb in &state.kb.kbs {
        if !state.kb.quick_switcher.scope_all_kbs && state.kb.active_kb_id.as_ref() != Some(&kb.id)
        {
            continue;
        }
        if let Some(cache) = state.kb.caches.get(&kb.id) {
            for note in &cache.note_summaries {
                let matches = q.is_empty()
                    || note.title.to_lowercase().contains(&q)
                    || note.rel_path.to_lowercase().contains(&q)
                    || note.tags.iter().any(|tg| tg.to_lowercase().contains(&q));
                if matches && seen.insert((kb.id.clone(), note.rel_path.clone())) {
                    let host_dot = state
                        .host_meta(&kb.host_id.0)
                        .filter(|h| !h.is_local)
                        .map(|h| h.dot);
                    out.push(SwitcherEntry {
                        host_id: kb.host_id.clone(),
                        kb_id: kb.id.clone(),
                        kb_name: kb.name.clone(),
                        host_dot,
                        rel_path: note.rel_path.clone(),
                        title: note.title.clone(),
                        snippet: None,
                        is_recent: false,
                    });
                }
            }
        }
    }

    out.truncate(30);
    out
}

pub fn handle_quick_switcher_key(state: &mut DesktopState, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    let entries = collect_entries(state);
    match ev.key {
        Key::Escape => {
            state.kb_close_quick_switcher();
            true
        }
        Key::Tab => {
            state.kb.quick_switcher.scope_all_kbs = !state.kb.quick_switcher.scope_all_kbs;
            state.kb_trigger_quick_switcher_search();
            true
        }
        Key::Down => {
            if !entries.is_empty() {
                state.kb.quick_switcher.selected_idx =
                    (state.kb.quick_switcher.selected_idx + 1) % entries.len();
            }
            true
        }
        Key::Up => {
            if !entries.is_empty() {
                state.kb.quick_switcher.selected_idx = if state.kb.quick_switcher.selected_idx == 0
                {
                    entries.len() - 1
                } else {
                    state.kb.quick_switcher.selected_idx - 1
                };
            }
            true
        }
        Key::Enter => {
            if let Some(entry) = entries.get(state.kb.quick_switcher.selected_idx) {
                let pane = state.kb.active_pane;
                let host_id = entry.host_id.clone();
                let kb_id = entry.kb_id.clone();
                let rel_path = entry.rel_path.clone();
                state.kb_close_quick_switcher();
                state.nav = crate::state::PrimaryNav::KnowledgeBase;
                state.kb_open_note(host_id, kb_id, rel_path, pane, true, None);
            } else {
                state.kb_close_quick_switcher();
            }
            true
        }
        _ => false,
    }
}

pub fn mount_kb_quick_switcher(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    if !state.kb.quick_switcher.open {
        return;
    }

    let entries = collect_entries(state);
    let selected_idx = state
        .kb
        .quick_switcher
        .selected_idx
        .min(entries.len().saturating_sub(1));
    let cursor = t.interactive_cursor();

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
        .label("快速搜索并切换知识库笔记")
        .placeholder("输入笔记标题、路径、正文关键词或 #标签…")
        .width(None)
        .on_edit(|s: &mut DesktopState| &mut s.kb.quick_switcher.query)
        .on_key(|s: &mut DesktopState, ev, tx| handle_quick_switcher_key(s, ev, tx))
        .on_change(|s: &mut DesktopState, _tx| {
            s.kb_trigger_quick_switcher_search();
        })
        .build(&t.kit)
        .key("kb_quick_switcher_input");

    let search_row = row()
        .w_full()
        .h(46.0)
        .px(14.0)
        .gap(10.0)
        .center_y()
        .child(icon(&icons::SEARCH, 15.0).color(t.text_muted).a11y_hidden())
        .child(el().grow(1.0).shrink().min_w(0.0).child(search_input))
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
        .child(scope_pill("kb-qs-scope-active", "当前知识库", !all_kbs, t, |s| {
            s.kb.quick_switcher.scope_all_kbs = false;
            s.kb_trigger_quick_switcher_search();
        }))
        .child(scope_pill("kb-qs-scope-all", "全部主机知识库", all_kbs, t, |s| {
            s.kb.quick_switcher.scope_all_kbs = true;
            s.kb_trigger_quick_switcher_search();
        }));

    let mut list = col()
        .key("kb-qs-results")
        .w_full()
        .max_h(340.0)
        .padding(8.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if entries.is_empty() {
        list = list.child(
            el().w_full().py(26.0).center().child(
                text("没有匹配的笔记")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    } else {
        for (idx, entry) in entries.into_iter().enumerate() {
            let active = idx == selected_idx;
            let hid = entry.host_id.clone();
            let kid = entry.kb_id.clone();
            let rel = entry.rel_path.clone();
            let mut item = instant_interactive(
                row()
                    .key(format!("kb-qs-item-{idx}"))
                    .role("option")
                    .label(format!("打开笔记 {} ({})", entry.title, entry.rel_path))
                    .cursor(cursor)
                    .w_full()
                    .min_h(38.0)
                    .px(10.0)
                    .py(5.0)
                    .gap(8.0)
                    .center_y()
                    .radius(8.0)
                    .fill(if active {
                        t.selected
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press(move |s: &mut DesktopState| {
                        let pane = s.kb.active_pane;
                        s.kb_close_quick_switcher();
                        s.nav = crate::state::PrimaryNav::KnowledgeBase;
                        s.kb_open_note(hid.clone(), kid.clone(), rel.clone(), pane, true, None);
                    })
                    .child(
                        icon(
                            if entry.is_recent {
                                &icons::CLOCK
                            } else {
                                &icons::FILE_TEXT
                            },
                            13.5,
                        )
                        .color(if active {
                            t.text_primary
                        } else {
                            t.text_muted
                        })
                        .a11y_hidden(),
                    )
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(1.0)
                            .child(
                                text(entry.title)
                                    .font(t.ty_caption)
                                    .color(t.text_primary)
                                    .truncate(),
                            )
                            .child(
                                text(
                                    entry
                                        .snippet
                                        .unwrap_or(entry.rel_path),
                                )
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .truncate(),
                            ),
                    )
                    .children(entry.host_dot.map(|dot| {
                        el().size(6.0, 6.0)
                            .radius(3.0)
                            .fill(dot.color(t.dark))
                            .a11y_hidden()
                    }))
                    .child(
                        el().px(5.0)
                            .py(1.0)
                            .radius(4.0)
                            .fill(t.field_bg)
                            .child(
                                text(entry.kb_name)
                                    .font(t.ty_small)
                                    .color(t.text_secondary)
                                    .max_w(100.0)
                                    .truncate(),
                            ),
                    ),
            );
            if !active {
                item = item.hover(t.hover).press(t.selected);
            }
            list = list.child(item);
        }
    }

    let footer = row()
        .w_full()
        .h(30.0)
        .px(14.0)
        .center_y()
        .child(
            text("↑↓ 选择 · ↵ 打开 · Tab 切换检索范围 · Esc 关闭")
                .font(t.ty_small)
                .color(t.text_muted),
        );

    let card = col()
        .key("kb-quick-switcher-card")
        .role("dialog")
        .label("知识库快速切换器")
        .w(580.0)
        .max_w(580.0)
        .shrink()
        .radius(14.0)
        .fill(t.elevated_bg)
        .border(0.5, t.hairline)
        .box_shadow(t.overlay_shadow_ambient)
        .box_shadow(t.overlay_shadow_key)
        .on_press(|_: &mut DesktopState| {})
        .child(search_row)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(scope_strip)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(list)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(footer);

    let wrapper = col()
        .key("kb-quick-switcher-overlay")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(88.0)
        .items_center()
        .child(card);

    layer.push(backdrop);
    layer.push(wrapper);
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
