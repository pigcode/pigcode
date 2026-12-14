//! Right collapsible context inspector for the Desktop 「知识库」 workspace:
//! - Backlinks (`kb.links.backlinks`) with context snippet & click-to-open
//! - Outlinks (`kb.links.outlinks`) including ghost-link indicator & 1-click create/open
//! - Interactive Outline (derived from headings, click to jump + up/down section reorder)
//! - Version History timeline (`kb.history.{list,diff,restore}`) with unified diff preview,
//!   confirmed single rollback and batch-group (`batchGroupId`) atomic rollback
//! - Clean Local Graph card wired to `kb.graph.local` (1-hop neighbor navigation + Slice 5 stub).

use pigcode_protocol::kb::KbSnapshotReason;
use rune::{Color, El, ScrollSpec, Tx, col, el, hairline, icon, row, text};

use super::chrome::{BAR_HEIGHT, toolbar_button};
use crate::host_bridge::format_relative_timestamp;
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::kb::graph_view::build_local_graph_inspector_view;
use crate::ui::kb::state::{HistoryRestore, KbInspectorTab, KbManageModal, KbTabKind};
use crate::ui::kb::{ICON_BACKLINKS, ICON_GRAPH, ICON_OUTLINE, ICON_OUTLINKS};
use crate::ui::settings::instant_interactive;
use crate::ui::theme::PigcodeTheme;

pub fn build_kb_right_inspector(state: &DesktopState, t: &PigcodeTheme) -> El {
    let mut tab_bar = row()
        .key("kb-inspector-tabs")
        .role("tablist")
        .label("知识库上下文检查器")
        .w_full()
        .h(BAR_HEIGHT)
        .px(8.0)
        .gap(2.0)
        .center_y();

    for &tab in KbInspectorTab::ALL {
        let active = state.kb.inspector.tab == tab;
        let glyph = match tab {
            KbInspectorTab::Backlinks => &ICON_BACKLINKS,
            KbInspectorTab::Outlinks => &ICON_OUTLINKS,
            KbInspectorTab::Outline => &ICON_OUTLINE,
            KbInspectorTab::History => &icons::CLOCK,
            KbInspectorTab::Graph => &ICON_GRAPH,
        };
        let pill = toolbar_button(
            format!("kb-insp-tab-{tab:?}"),
            tab.label(),
            glyph,
            active,
            t,
        )
        .role("tab")
        .checked(active)
        .on_press_tx(move |s: &mut DesktopState, tx| {
            tx.instant();
            s.kb.inspector.tab = tab;
            if tab == KbInspectorTab::Graph {
                s.kb_refresh_local_graph_for_focused();
            } else if matches!(
                tab,
                KbInspectorTab::Backlinks | KbInspectorTab::Outlinks | KbInspectorTab::History
            ) {
                s.kb_refresh_inspector_for_focused();
            }
        });
        tab_bar = tab_bar.child(pill);
    }

    tab_bar = tab_bar.child(el().grow(1.)).child(
        toolbar_button(
            "kb-inspector-close",
            "收起右侧检查器",
            &icons::CLOSE,
            false,
            t,
        )
        .on_press_tx(|s: &mut DesktopState, tx| {
            tx.instant();
            s.kb.inspector.open = false;
        }),
    );

    let note = state
        .kb
        .focused_tab()
        .filter(|tab| tab.kind == KbTabKind::Note);
    let inspector = &state.kb.inspector;
    let backlinks = if note.is_some() && inspector.tab == KbInspectorTab::Backlinks {
        backlink_groups(&inspector.backlinks)
    } else {
        Vec::new()
    };
    let outbound = if note.is_some() && inspector.tab == KbInspectorTab::Outlinks {
        outlink_groups(&inspector.outlinks)
    } else {
        Vec::new()
    };
    let count = note
        .and(match inspector.tab {
            KbInspectorTab::Backlinks => Some(backlinks.len()),
            KbInspectorTab::Outlinks => Some(outbound.len()),
            KbInspectorTab::History if !inspector.history_loading => Some(inspector.history.len()),
            _ => None,
        })
        .filter(|n| *n > 0);
    let body = if note.is_none() {
        inspector_empty(
            "尚未打开笔记",
            "从左侧目录树打开任意笔记后，将在此展示反向链接、正向出链、大纲、版本历史与局部图谱。",
            t,
        )
    } else {
        match state.kb.inspector.tab {
            KbInspectorTab::Backlinks => build_backlinks_view(state, &backlinks, t),
            KbInspectorTab::Outlinks => build_outlinks_view(state, &outbound, t),
            KbInspectorTab::Outline => build_outline_view(state, t),
            KbInspectorTab::History => build_history_view(state, t),
            KbInspectorTab::Graph => build_local_graph_inspector_view(state, t),
        }
    };

    col()
        .key("kb-right-inspector")
        .role("complementary")
        .label("笔记上下文检查器")
        .min_w(0.0)
        .h_full()
        .fill(t.content_bg)
        .child(tab_bar)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(
            row()
                .w_full()
                .px(18.)
                .pt(14.)
                .pb(5.)
                .gap(7.)
                .center_y()
                .child(
                    text(inspector.tab.label())
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                )
                .children(count.map(|n| {
                    let label = if inspector.tab == KbInspectorTab::Backlinks
                        && n < inspector.backlinks.len()
                    {
                        format!("{n} 篇 · {} 处", inspector.backlinks.len())
                    } else if inspector.tab == KbInspectorTab::Outlinks
                        && n < inspector.outlinks.len()
                    {
                        format!("{n} 项 · {} 处", inspector.outlinks.len())
                    } else {
                        n.to_string()
                    };
                    text(label)
                        .key("kb-inspector-count")
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                })),
        )
        .child(body)
}

// ============================================================================
// 1. Backlinks (`kb.links.backlinks`)
// ============================================================================

// Preserve the host's source order. Long notes often repeat the same link,
// and a repeated quote provides no extra context in the inspector.
fn backlink_groups(links: &[pigcode_protocol::kb::KbBacklinkItem]) -> Vec<Vec<usize>> {
    let mut sources = std::collections::HashMap::new();
    let mut groups = Vec::new();
    for (idx, link) in links.iter().enumerate() {
        let group = *sources.entry(&link.source_rel_path).or_insert_with(|| {
            let group = groups.len();
            groups.push(Vec::new());
            group
        });
        groups[group].push(idx);
    }
    groups
}

fn build_backlinks_view(state: &DesktopState, groups: &[Vec<usize>], t: &PigcodeTheme) -> El {
    let Some(tab) = state.kb.focused_tab() else {
        return el();
    };
    let host_id = tab.host_id.clone();
    let kb_id = tab.kb_id.clone();
    let backlinks = &state.kb.inspector.backlinks;
    if backlinks.is_empty() {
        return inspector_empty(
            "暂无反向链接",
            "其他笔记链接到这里时，会显示引用的原文。",
            t,
        );
    }

    let cursor = t.interactive_cursor();
    let mut list = col()
        .key("kb-inspector-backlinks")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(12.0)
        .py(8.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    for group in groups {
        let idx = group[0];
        let bl = &backlinks[idx];
        if idx > 0 {
            list = list.child(hairline(t.hairline).w_full().a11y_hidden());
        }
        let hid = host_id.clone();
        let kid = kb_id.clone();
        let src_path = bl.source_rel_path.clone();
        let target = bl.raw_target.clone();
        let folder = src_path
            .rsplit_once('/')
            .map(|(dir, _)| dir.replace('/', " / "))
            .unwrap_or_else(|| "根目录".to_owned());
        let source = if group.len() > 1 {
            format!("{folder}  ·  引用 {} 处", group.len())
        } else {
            bl.line_no
                .map(|l| format!("{folder}  ·  第 {l} 行"))
                .unwrap_or(folder)
        };
        let mut seen = std::collections::HashSet::new();
        let mut quotes = group.iter().filter_map(|&index| {
            let quote = super::chrome::excerpt(backlinks[index].context_snippet.as_deref()?.trim());
            (!quote.trim().is_empty() && seen.insert(quote.clone())).then_some((index, quote))
        });
        let preview = |(index, quote): (usize, String)| {
            text(quote)
                .key(format!("kb-backlink-preview-{index}"))
                .font(t.ty_caption)
                .color(t.text_secondary)
                .w_full()
                .wrap_anywhere()
                .max_lines(3)
        };

        list = list.child(instant_interactive(
            col()
                .key(format!("kb-backlink-item-{idx}"))
                .role("button")
                .label(format!("跳转到反链笔记 {}", bl.source_title))
                .help(src_path.clone())
                .cursor(cursor)
                .w_full()
                .px(6.0)
                .py(10.0)
                .gap(4.0)
                .radius(6.0)
                .fill(Color::TRANSPARENT)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    tx.instant();
                    let pane = s.kb_click_pane(s.kb.active_pane, tx);
                    s.kb_open_at(
                        hid.clone(),
                        kid.clone(),
                        src_path.clone(),
                        pane,
                        false,
                        Some(crate::host_bridge::KbReveal::Reference(target.clone())),
                    );
                })
                .child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .child(
                            icon(&icons::FILE_TEXT, 13.)
                                .color(t.text_secondary)
                                .a11y_hidden(),
                        )
                        .child(
                            text(bl.source_title.clone())
                                .font(t.ty_ui_medium)
                                .color(t.text_primary)
                                .truncate()
                                .grow(1.)
                                .shrink()
                                .min_w(0.),
                        ),
                )
                .children(quotes.next().map(preview))
                .child(text(source).font(t.ty_small).color(t.text_muted).truncate()),
        ));
        let more = quotes.collect::<Vec<_>>();
        if !more.is_empty() {
            let path = bl.source_rel_path.clone();
            let open = state.kb.inspector.expanded_backlinks.contains(&path);
            let label = if open {
                "收起原文".to_owned()
            } else {
                format!("展开另外 {} 段原文", more.len())
            };
            list = list.child(super::chrome::control(
                row()
                    .key(format!("kb-backlink-expand-{idx}"))
                    .role("button")
                    .label(label.clone())
                    .expanded(open)
                    .h(25.)
                    .gap(5.)
                    .px(6.)
                    .center_y()
                    .child(
                        icon(
                            if open {
                                &icons::CHEVRON_DOWN
                            } else {
                                &icons::CHEVRON_RIGHT
                            },
                            11.,
                        )
                        .color(t.text_muted)
                        .a11y_hidden(),
                    )
                    .child(text(label).font(t.ty_small).color(t.text_secondary))
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        let expanded = &mut s.kb.inspector.expanded_backlinks;
                        if !expanded.remove(&path) {
                            expanded.insert(path.clone());
                        }
                        tx.instant();
                    }),
                false,
                t,
            ));
            if open {
                list = list.child(
                    col()
                        .w_full()
                        .px(7.)
                        .py(6.)
                        .gap(10.)
                        .children(more.into_iter().map(preview)),
                );
            }
        }
    }
    list
}

// ============================================================================
// 2. Outlinks (`kb.links.outlinks`)
// ============================================================================

// Group identical destinations only. A link to another heading or an alias
// can have a different purpose even if it resolves to the same document.
fn outlink_groups(links: &[pigcode_protocol::kb::KbOutlinkItem]) -> Vec<(usize, usize)> {
    let mut seen = std::collections::HashMap::new();
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for (idx, link) in links.iter().enumerate() {
        let target = link.target_rel_path.as_ref().unwrap_or(&link.raw_target);
        let key = (target, &link.subpath, &link.alias, link.kind, link.is_ghost);
        let pos = *seen.entry(key).or_insert_with(|| {
            let i = groups.len();
            groups.push((idx, 0));
            i
        });
        groups[pos].1 += 1;
    }
    groups
}

fn build_outlinks_view(state: &DesktopState, groups: &[(usize, usize)], t: &PigcodeTheme) -> El {
    let Some(tab) = state.kb.focused_tab() else {
        return el();
    };
    let kb_id = tab.kb_id.clone();
    let outlinks = &state.kb.inspector.outlinks;
    if outlinks.is_empty() {
        return inspector_empty(
            "暂无出链",
            "在正文输入 [[ 链接其他笔记，就能在这里看到它们。",
            t,
        );
    }

    let cursor = t.interactive_cursor();
    let mut list = col()
        .key("kb-inspector-outlinks")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(12.0)
        .py(8.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    for &(idx, count) in groups {
        let ol = &outlinks[idx];
        if idx > 0 {
            list = list.child(hairline(t.hairline).w_full().a11y_hidden());
        }
        let label = ol
            .target_title
            .as_deref()
            .or(ol.alias.as_deref())
            .unwrap_or(&ol.raw_target)
            .to_owned();
        let kid = kb_id.clone();
        let mut raw_target = ol
            .target_rel_path
            .clone()
            .unwrap_or_else(|| ol.raw_target.clone());
        if let Some(anchor) = &ol.subpath {
            raw_target.push('#');
            raw_target.push_str(anchor.trim_start_matches('#'));
        }
        let path_label = raw_target.clone();
        let is_ghost = ol.is_ghost;
        let missing_file = is_ghost && ol.kind == pigcode_protocol::kb::KbLinkKind::MarkdownLink;

        list = list.child(instant_interactive(
            row()
                .key(format!("kb-outlink-item-{idx}"))
                .role("button")
                .label(if missing_file {
                    format!("检查失效链接 {label}")
                } else if is_ghost {
                    format!("创建并打开笔记 {label}")
                } else {
                    format!("打开出链笔记 {label}")
                })
                .cursor(cursor)
                .w_full()
                .min_h(40.0)
                .px(6.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    tx.instant();
                    let pane = s.kb.active_pane;
                    let action = if tx.mods().cmd || tx.mods().ctrl {
                        super::links::Action::Beside
                    } else {
                        super::links::Action::NewTab
                    };
                    let kind = if missing_file {
                        pigcode_kb::LinkKind::External
                    } else {
                        pigcode_kb::LinkKind::Wikilink
                    };
                    s.kb_follow_note_link(&kid, &raw_target, pane, kind, action);
                })
                .child(
                    icon(
                        if is_ghost && !missing_file {
                            &icons::PLUS
                        } else {
                            &icons::FILE_TEXT
                        },
                        12.5,
                    )
                    .color(t.text_muted)
                    .a11y_hidden(),
                )
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(1.0)
                        .child(
                            text(label)
                                .font(t.ty_ui_medium)
                                .color(if is_ghost {
                                    t.text_secondary
                                } else {
                                    t.text_primary
                                })
                                .truncate(),
                        )
                        .child(
                            text(path_label.clone())
                                .help_when_truncated(path_label)
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .truncate(),
                        ),
                )
                .children((count > 1).then(|| {
                    text(format!("{count} 处"))
                        .font(t.ty_small)
                        .color(t.text_secondary)
                }))
                .children(is_ghost.then(|| {
                    text(if missing_file {
                        "未找到"
                    } else {
                        "待创建"
                    })
                    .font(t.ty_small)
                    .color(t.text_muted)
                })),
        ));
    }
    list
}

// ============================================================================
// 3. Interactive Outline (click to jump + up/down section reorder)
// ============================================================================

fn build_outline_view(state: &DesktopState, t: &PigcodeTheme) -> El {
    let Some(tab) = state.kb.focused_tab() else {
        return el();
    };
    let ed = &tab.editor;
    let headings: Vec<_> = ed
        .doc
        .blocks()
        .iter()
        .enumerate()
        .filter_map(|(index, b)| {
            let pigcode_kb::BlockKind::Heading {
                level,
                marker_range,
                ..
            } = &b.kind
            else {
                return None;
            };
            let title = b.raw.get(marker_range.end..).unwrap_or(&b.raw).trim();
            Some((
                index,
                *level,
                pigcode_kb::split_trailing_block_id(title).map_or(title, |(name, _)| name),
            ))
        })
        .collect();

    if headings.is_empty() {
        return inspector_empty(
            "暂无大纲标题",
            "在正文中使用 `# ` ~ `###### ` 标题后，可在此快速跳转并上下调整章节顺序。",
            t,
        );
    }

    let cursor = t.interactive_cursor();
    let editable = ed.view_mode != pigcode_kb::ViewMode::Reading;
    let top = ed.first_visible_content();
    let current = headings
        .partition_point(|(index, _, _)| *index <= top)
        .saturating_sub(1);
    let base_level = headings
        .iter()
        .map(|(_, level, _)| *level)
        .min()
        .unwrap_or(1);
    let mut list = col()
        .key("kb-inspector-outline")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .padding(8.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    for (ord, &(_, level, label)) in headings.iter().enumerate() {
        let indent = 7. + f32::from(level.saturating_sub(base_level)) * 12.;
        let can_up = editable
            && headings[..ord]
                .iter()
                .rev()
                .find(|(_, lv, _)| *lv <= level)
                .is_some_and(|(_, lv, _)| *lv == level);
        let can_down = editable
            && headings[ord + 1..]
                .iter()
                .find(|(_, lv, _)| *lv <= level)
                .is_some_and(|(_, lv, _)| *lv == level);
        let selected = current == ord;
        list = list.child(
            row()
                .key(format!("kb-outline-item-{ord}"))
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
                })),
        );
    }

    list
}

// ============================================================================
// 4. Version History Timeline (`kb.history.{list,diff,restore}`)
// ============================================================================

fn build_history_view(state: &DesktopState, t: &PigcodeTheme) -> El {
    let Some(tab) = state.kb.focused_tab() else {
        return el();
    };
    let kb_id = tab.kb_id.clone();
    let snaps = &state.kb.inspector.history;
    let selected_diff = state.kb.inspector.selected_snapshot_diff.as_ref();

    if snaps.is_empty() {
        return inspector_empty(
            "暂无历史快照",
            "修改、重命名或删除前会保留历史版本，可查看差异并恢复。",
            t,
        );
    }

    let cursor = t.interactive_cursor();
    let mut list = col()
        .key("kb-inspector-history")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(12.0)
        .py(8.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    for (idx, snap) in snaps.iter().enumerate() {
        if idx > 0 {
            list = list.child(hairline(t.hairline).w_full().a11y_hidden());
        }
        let is_selected = selected_diff.is_some_and(|d| d.snapshot.id == snap.id);
        let reason_label = match snap.reason {
            KbSnapshotReason::Periodic => "自动快照",
            KbSnapshotReason::Manual => "手动保存",
            KbSnapshotReason::RenameRefactor => "重命名及引用更新",
            KbSnapshotReason::AgentWrite => "Agent 写入",
            KbSnapshotReason::PreDelete => "删除前备份",
        };
        let kid_diff = kb_id.clone();
        let sid_diff = snap.id.clone();
        let request = HistoryRestore {
            kb_id: kb_id.clone(),
            tab_id: tab.id.clone(),
            revision: tab.revision,
            path: tab.rel_path.clone(),
            snapshot: snap.clone(),
            batch: false,
        };
        let group_request = snap.batch_group_id.as_ref().map(|_| HistoryRestore {
            batch: true,
            ..request.clone()
        });

        let mut row_block = col()
            .key(format!("kb-hist-snap-{}", snap.id.0))
            .w_full()
            .px(6.0)
            .py(10.0)
            .gap(4.0)
            .radius(6.0)
            .fill(if is_selected {
                t.selected
            } else {
                Color::TRANSPARENT
            });

        let header = row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(
                text(format!("版本 {} · {reason_label}", snap.revision))
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
            .child(
                text(format_relative_timestamp(&snap.created_at))
                    .font(t.ty_small)
                    .color(t.text_muted),
            );

        let actor_label = format_snapshot_actor(&snap.actor);
        let meta = text(format!("{actor_label} · {} B", snap.byte_size))
            .font(t.ty_small)
            .color(t.text_muted)
            .w_full()
            .truncate();

        let mut actions = row()
            .w_full()
            .flex_wrap()
            .gap(6.0)
            .pt(4.0)
            .child(instant_interactive(
                el().key(format!("kb-hist-diff-btn-{}", snap.id.0))
                    .role("button")
                    .label(format!("查看版本 rev.{} 差异", snap.revision))
                    .cursor(cursor)
                    .h(22.0)
                    .px(8.0)
                    .radius(11.0)
                    .center()
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .on_press(move |s: &mut DesktopState| {
                        s.kb_load_history_diff(kid_diff.clone(), sid_diff.clone());
                    })
                    .child(text("看差异").font(t.ty_small).color(t.text_secondary)),
            ))
            .child(instant_interactive(
                el().key(format!("kb-hist-restore-btn-{}", snap.id.0))
                    .role("button")
                    .label(format!("回滚到版本 rev.{}", snap.revision))
                    .cursor(cursor)
                    .h(22.0)
                    .px(8.0)
                    .radius(11.0)
                    .center()
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .on_press(move |s: &mut DesktopState| {
                        s.kb.manage_modal =
                            Some(KbManageModal::RestoreHistory(Box::new(request.clone())));
                    })
                    .child(text("回滚").font(t.ty_small).color(t.text_primary)),
            ));

        if let Some(group) = group_request {
            actions = actions.child(instant_interactive(
                el().key(format!("kb-hist-batch-btn-{}", snap.id.0))
                    .role("button")
                    .label(format!("恢复版本 {} 所在的整组修改", snap.revision))
                    .cursor(cursor)
                    .h(22.0)
                    .px(8.0)
                    .radius(11.0)
                    .center()
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .on_press(move |s: &mut DesktopState| {
                        s.kb.manage_modal =
                            Some(KbManageModal::RestoreHistory(Box::new(group.clone())));
                    })
                    .child(text("整组回滚").font(t.ty_small).color(t.text_secondary)),
            ));
        }

        row_block = row_block.child(header).child(meta).child(actions);

        if is_selected && let Some(diff_res) = selected_diff {
            let moved = snap.rel_path != tab.rel_path;
            if moved {
                row_block = row_block.child(path_change(&tab.rel_path, &snap.rel_path, t));
            }
            let preview = if moved && diff_res.unified_diff.trim().is_empty() {
                text("文件路径不同，内容相同。")
                    .font(t.ty_caption)
                    .color(t.text_secondary)
            } else {
                build_unified_diff_block(&diff_res.unified_diff, t)
            };
            row_block = row_block.child(el().pt(4.).w_full().child(preview));
        }

        list = list.child(row_block);
    }

    list
}

fn path_change(from: &str, to: &str, t: &PigcodeTheme) -> El {
    col()
        .w_full()
        .gap(4.)
        .child(
            text(format!("当前　{from}"))
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap_anywhere(),
        )
        .child(
            text(format!("恢复后　{to}"))
                .font(t.ty_caption)
                .color(t.text_primary)
                .wrap_anywhere(),
        )
}

pub(super) fn restore_prompt(request: HistoryRestore, t: &PigcodeTheme) -> El {
    use crate::ui::settings::{pill_primary_btn, pill_secondary_btn};
    let label = if request.batch {
        "恢复整组"
    } else {
        "恢复此版本"
    };
    let explanation = if request.batch {
        "将恢复同一批次涉及的全部文件，可能同时改变其他笔记的内容、路径和引用。"
    } else {
        "只恢复这篇笔记。其他笔记中的引用不会跟着回滚。"
    };
    let mut body = col()
        .w_full()
        .gap(12.)
        .child(
            text(format!("{label}？"))
                .font(t.ty_page_title)
                .color(t.text_primary),
        )
        .child(
            text(format!(
                "版本 {} · {}",
                request.snapshot.revision,
                format_relative_timestamp(&request.snapshot.created_at)
            ))
            .font(t.ty_ui_medium)
            .color(t.text_primary),
        );
    if request.path == request.snapshot.rel_path {
        body = body.child(
            text(request.path.clone())
                .font(t.ty_ui)
                .color(t.text_primary)
                .wrap_anywhere(),
        );
    } else {
        body = body.child(path_change(&request.path, &request.snapshot.rel_path, t));
    }
    body.child(
        text(explanation)
            .font(t.ty_ui)
            .color(t.text_secondary)
            .wrap(),
    )
    .child(
        row()
            .w_full()
            .center_y()
            .gap(8.)
            .pt(6.)
            .child(el().grow(1.))
            .child(
                pill_secondary_btn("kb-history-cancel", "取消", None, false, t, |s| {
                    s.kb.manage_modal = None
                })
                .focusable(true)
                .on_mount(|_: &mut DesktopState, tx| tx.focus("kb-history-cancel", false)),
            )
            .child(pill_primary_btn("kb-history-confirm", label, t, move |s| {
                s.kb.manage_modal = None;
                if !s.kb.focused_tab().is_some_and(|tab| {
                    tab.id == request.tab_id
                        && tab.kb_id == request.kb_id
                        && tab.revision == request.revision
                        && tab.rel_path == request.path
                }) || !s
                    .kb
                    .inspector
                    .history
                    .iter()
                    .any(|snap| snap.id == request.snapshot.id)
                {
                    s.show_toast("笔记或历史版本已变更，请重新查看差异");
                    return;
                }
                if s.kb.tabs.iter().any(|tab| {
                    tab.kb_id == request.kb_id
                        && (request.batch
                            || tab.rel_path == request.path
                            || tab.rel_path == request.snapshot.rel_path)
                        && tab.has_pending_changes()
                }) {
                    s.show_toast("仍有修改未保存，请保存后再恢复历史版本");
                    return;
                }
                if request.batch {
                    if let Some(group) = &request.snapshot.batch_group_id {
                        s.kb_restore_history_snapshot(
                            request.kb_id.clone(),
                            None,
                            Some(group.clone()),
                        );
                    }
                } else {
                    s.kb_restore_history_snapshot(
                        request.kb_id.clone(),
                        Some(request.snapshot.id.clone()),
                        None,
                    );
                }
            })),
    )
}

/// Renders compact unified diff lines inside History Diff or Conflict Resolution banner.
pub fn build_unified_diff_block(diff_text: &str, t: &PigcodeTheme) -> El {
    let mut box_col = col()
        .w_full()
        .max_h(300.0)
        .padding(8.0)
        .gap(2.0)
        .radius(6.0)
        .fill(t.cv_code_block_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if diff_text.trim().is_empty() {
        return box_col.child(
            text("（与当前内容无差异）")
                .font(t.ty_small)
                .color(t.text_muted),
        );
    }

    for line in diff_text.lines().take(120) {
        let is_file_hdr = line.starts_with("--- ") || line.starts_with("+++ ");
        let color = if line.starts_with('+') && !line.starts_with("+++") {
            t.success
        } else if line.starts_with('-') && !line.starts_with("---") {
            t.danger
        } else if line.starts_with("@@") {
            t.text_secondary
        } else {
            t.text_muted
        };
        let row_txt = text(line.to_owned())
            .font(t.ty_cv_mono_sm)
            .color(color)
            .w_full();
        box_col = box_col.child(if is_file_hdr {
            row_txt.truncate()
        } else {
            row_txt.wrap()
        });
    }
    box_col
}

fn format_snapshot_actor(raw: &str) -> String {
    match raw {
        "user_desktop" => "桌面端".into(),
        "user_mobile" => "手机端".into(),
        "external_fs" => "外部文件".into(),
        other => {
            if let Some(run_id) = other.strip_prefix("agent:run_") {
                let short: String = run_id.chars().take(8).collect();
                format!("Agent · {short}")
            } else if let Some(rest) = other.strip_prefix("agent:") {
                let short: String = rest.chars().take(12).collect();
                format!("Agent · {short}")
            } else {
                other.to_owned()
            }
        }
    }
}

fn inspector_empty(title: &'static str, desc: &'static str, t: &PigcodeTheme) -> El {
    col()
        .w_full()
        .grow(1.0)
        .px(16.0)
        .py(28.0)
        .gap(6.0)
        .child(text(title).font(t.ty_ui_medium).color(t.text_primary))
        .child(text(desc).font(t.ty_caption).color(t.text_muted).wrap())
}
