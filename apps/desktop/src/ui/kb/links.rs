//! Resolve links against the whole tree. Search pages are a shortcut for
//! aliases, never proof that a file is absent.

use std::collections::BTreeSet;

use pigcode_kb::{BlockId, BlockKind, DocumentBuffer};
use pigcode_protocol::kb::{KbTreeNode, KbTreeNodeKind};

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

pub(super) fn resolve(cache: &KbDataCache, target: &str) -> Target {
    let target = strip_md_ext(target.trim_start_matches("./"));
    let folded = target.to_lowercase();
    let mut paths = BTreeSet::new();
    let mut titles = BTreeSet::new();
    let mut aliases = BTreeSet::new();
    let mut consider = |path: &str, key: Option<&str>| {
        let stem = strip_md_ext(path);
        if key == Some(target) || stem.to_lowercase() == folded {
            paths.insert(path.to_owned());
        } else if !target.contains('/')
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
        if note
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
            let title = title
                .rsplit_once(" ^")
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
