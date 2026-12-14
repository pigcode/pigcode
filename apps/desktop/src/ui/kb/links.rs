//! Resolve links against the whole tree. Search pages are a shortcut for
//! aliases, never proof that a file is absent.

use std::collections::BTreeSet;

use super::state::KbTabState;
use crate::state::DesktopState;
use crate::ui::{icons, theme::PigcodeTheme};
use pigcode_kb::{BlockId, BlockKind, DocumentBuffer, LinkKind, LinkRange};
use pigcode_protocol::kb::{KbTreeNode, KbTreeNodeKind};
use rune::{El, Link};
use rune_kit::{Menu, MenuItem};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Preview,
    Follow,
    NewTab,
    Beside,
}

pub(super) struct LinkMenu {
    pane: usize,
    tab_id: String,
    span: LinkRange,
    point: rune::PointerPress,
}

pub(super) fn show_menu(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let Some(ctx) = state.kb.link_menu.as_ref() else {
        return;
    };
    let pane = ctx.pane;
    let Some(tab) = state
        .kb
        .pane_active_tab(pane)
        .filter(|tab| tab.id == ctx.tab_id)
    else {
        return;
    };
    let span = &ctx.span;
    let local = span.kind != LinkKind::Tag
        && !span.target.starts_with("//")
        && (span.target.starts_with("path:") || url::Url::parse(&span.target).is_err());
    let mut menu = Menu::new("kb-link-menu")
        .at(ctx.point.x, ctx.point.y)
        .open(true)
        .min_width(170.);
    let kb = tab.kb_id.clone();
    let open = |label: &'static str, icon: &'static rune::Icon, action: Action| {
        let kb = kb.clone();
        let link = span.clone();
        MenuItem::new(label)
            .icon(icon)
            .on_select_tx(move |s: &mut DesktopState, tx| {
                s.kb.link_menu = None;
                tx.instant();
                s.kb_follow_note_link(&kb, &link.target, pane, link.kind, action);
            })
    };
    if local {
        menu = menu.item(open("在另一侧打开", &super::ICON_SPLIT_H, Action::Beside));
    }
    let (label, icon) = if span.kind == LinkKind::Tag {
        ("搜索标签", &icons::SEARCH)
    } else if local {
        ("在当前窗格打开", &icons::FILE_TEXT)
    } else {
        ("打开链接", &icons::ARROW_UP)
    };
    let target = span.target.clone();
    let _ = menu
        .item(open(label, icon, Action::Follow))
        .separator()
        .item(
            MenuItem::new("复制链接目标")
                .icon(&icons::COPY)
                .on_select_tx(move |s: &mut DesktopState, tx| {
                    s.kb.link_menu = None;
                    tx.copy(target.clone());
                }),
        )
        .on_close(|s: &mut DesktopState| s.kb.link_menu = None)
        .build(&t.kit, layer);
}

use super::editor::strip_md_ext;
use super::state::KbDataCache;

#[derive(Debug, PartialEq)]
pub(super) enum Target {
    Unique(String),
    Ambiguous,
    Missing,
}

fn visit<'a>(nodes: &'a [KbTreeNode], visitor: &mut impl FnMut(&'a KbTreeNode)) {
    for node in nodes {
        if node.kind == KbTreeNodeKind::Note {
            visitor(node);
        } else if node.kind == KbTreeNodeKind::Folder {
            visit(&node.children, visitor);
        }
    }
}

/// Markdown paths are relative to the source note. A file in a sibling
/// folder with the same stem must never shadow an exact relative path.
pub(super) fn resolve_markdown(cache: &KbDataCache, source: &str, path: &str) -> Target {
    let folder = if path.starts_with('/') {
        ""
    } else {
        source.rsplit_once('/').map_or("", |(dir, _)| dir)
    };
    let Some(relative) = pigcode_kb::index::resolve_relative_posix(folder, path) else {
        return Target::Missing;
    };
    resolve_in_cache(cache, &relative, false)
}

pub(super) fn resolve(cache: &KbDataCache, target: &str) -> Target {
    resolve_in_cache(cache, target, true)
}

fn resolve_in_cache(cache: &KbDataCache, target: &str, wiki: bool) -> Target {
    let target = strip_md_ext(target.trim_start_matches("./"));
    let folded = target.to_lowercase();
    let mut paths = BTreeSet::new();
    let mut titles = BTreeSet::new();
    let mut aliases = BTreeSet::new();
    let mut consider = |path: &str, key: Option<&str>| {
        let stem = strip_md_ext(path);
        if (wiki && key == Some(target)) || stem.to_lowercase() == folded {
            paths.insert(path.to_owned());
        } else if wiki
            && !target.contains('/')
            && stem
                .rsplit('/')
                .next()
                .is_some_and(|t| t.to_lowercase() == folded)
        {
            titles.insert(path.to_owned());
        }
    };
    visit(&cache.tree, &mut |node| {
        consider(&node.rel_path, node.note_key.as_deref())
    });
    for note in &cache.note_summaries {
        consider(&note.rel_path, Some(&note.note_key));
        if wiki
            && note
                .aliases
                .iter()
                .any(|alias| alias.to_lowercase() == folded)
        {
            aliases.insert(note.rel_path.clone());
        }
    }
    for candidates in [paths, titles, aliases] {
        if candidates.len() > 1 {
            return Target::Ambiguous;
        }
        if let Some(path) = candidates.into_iter().next() {
            return Target::Unique(path);
        }
    }
    Target::Missing
}

/// Keep the projected link type and source range. Rune otherwise reports only
/// the displayed target, and a tag and a wiki link may share that target.
pub(super) fn bind_links(
    mut element: El,
    pane: usize,
    tab: &KbTabState,
    block: BlockId,
    projected: Vec<LinkRange>,
    decorated: Vec<Link>,
) -> El {
    if decorated.is_empty() {
        return element;
    }
    let mut by_id = std::collections::HashMap::new();
    for (mut link, span) in decorated
        .into_iter()
        .zip(projected.into_iter().filter(|l| !l.range.is_empty()))
    {
        if by_id.contains_key(&link.id) {
            link.id = format!("kb-inline-{pane}-{}-{}", block.0, span.range.start);
        }
        if span.kind == LinkKind::Tag {
            link = link.help("搜索带有此标签的笔记");
        }
        by_id.insert(link.id.clone(), span);
        element = element.link(link);
    }
    let clicks = std::rc::Rc::new(by_id);
    let hover = clicks.clone();
    let context = clicks.clone();
    let context_id = tab.id.clone();
    let id = tab.id.clone();
    let hover_id = id.clone();
    element
        .on_link(move |s: &mut DesktopState, key, tx| {
            if let Some(span) = clicks.get(key) {
                s.kb_editor_on_link_click(pane, &id, block, span, tx);
            }
        })
        .on_link_secondary(move |s: &mut DesktopState, key, point, tx| {
            if let Some(link) = context.get(key) {
                s.kb_focus_pane(pane);
                s.kb.link_menu = Some(LinkMenu {
                    pane,
                    tab_id: context_id.clone(),
                    span: link.clone(),
                    point,
                });
                tx.instant();
            }
        })
        .on_link_hover(move |s: &mut DesktopState, key, rect, tx| {
            if let Some(tb) = s.kb.tab_by_id_mut(&hover_id) {
                tb.editor.hovered_link = if tx.pressing() {
                    None
                } else {
                    key.and_then(|k| hover.get(k).cloned()).zip(rect)
                };
            }
        })
}

/// Find the authored reference in its source without following a missing
/// target. Prefer parsed links so an example in a code fence can't win.
pub(super) fn reference_block(doc: &DocumentBuffer, raw: &str) -> Option<BlockId> {
    fn key(value: &str) -> String {
        let path = value
            .split(['#', '|'])
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches("./");
        path.strip_suffix(".md").unwrap_or(path).to_lowercase()
    }
    let target = key(raw);
    if target.is_empty() {
        return None;
    }
    doc.blocks().iter().find_map(|block| {
        if !block.raw.contains('[') {
            return None;
        }
        let proj = pigcode_kb::project_block(block, None, pigcode_kb::ViewMode::Reading);
        proj.links
            .iter()
            .any(|link| key(&link.target) == target)
            .then_some(block.id)
    })
}

pub(super) fn anchor_block(doc: &DocumentBuffer, anchor: &str) -> Option<BlockId> {
    let anchor = anchor.trim().trim_start_matches('#').trim();
    if anchor.is_empty() {
        return None;
    }
    let lower = anchor.to_lowercase();
    doc.blocks().iter().find_map(|block| {
        let matches = if anchor.starts_with('^') {
            !matches!(
                block.kind,
                BlockKind::CodeFence { .. } | BlockKind::MermaidBlock { .. }
            ) && block.raw.split_whitespace().next_back() == Some(anchor)
        } else if let BlockKind::Heading { marker_range, .. } = block.kind {
            let title = block.raw[marker_range.end..].trim();
            let title = pigcode_kb::split_trailing_block_id(title)
                .map_or(title, |(heading, _)| heading)
                .trim()
                .to_lowercase();
            title == lower || title.replace(' ', "-") == lower
        } else {
            false
        };
        matches.then_some(block.id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_use_the_exact_heading_or_block_including_non_ascii_text() {
        let doc =
            DocumentBuffer::from_markdown("# 保存设置\n\n## 保存\n\n段落 ^item\n\n### 新 标题");
        for (link, expected) in [
            ("#保存", "## 保存"),
            ("#^item", "段落 ^item"),
            ("新-标题", "### 新 标题"),
        ] {
            assert_eq!(
                doc.block(anchor_block(&doc, link).unwrap()).unwrap().raw,
                expected
            );
        }
        assert_eq!(anchor_block(&doc, "#缺少"), None);
    }
}
