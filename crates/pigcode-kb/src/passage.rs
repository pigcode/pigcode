//! Search locations refer to the same parsed Markdown blocks as the editors.
//! They are valid only for the indexed file version. Never add IDs to a file.
use crate::{
    BlockKind, EngineError, KbIndex, SearchHit, SearchQuery, parse_body_blocks,
    parser::ParsedBlock, split_trailing_block_id,
};
use std::collections::HashMap;
mod question;
pub use question::{EvidenceBlock, compare_current_block};

#[derive(Debug, Default)]
pub struct SearchExplanation {
    pub fields: Vec<String>,
    pub terms: Vec<String>,
    pub passage: Option<SearchPassage>,
}

#[derive(Debug)]
pub struct SearchPassage {
    pub anchor: String,
    pub section_anchor: Option<String>,
    pub block_index: u32,
    pub headings: Vec<String>,
    pub block_sha256: String,
    pub snippet: String,
}

fn block_id(block: &ParsedBlock) -> Option<&str> {
    if matches!(
        block.kind,
        BlockKind::CodeFence { .. } | BlockKind::MermaidBlock { .. } | BlockKind::Table { .. }
    ) {
        return None;
    }
    split_trailing_block_id(&block.raw).map(|(_, id)| id)
}

pub(crate) fn heading(block: &ParsedBlock) -> Option<(u8, &str)> {
    let BlockKind::Heading {
        level,
        marker_range,
    } = &block.kind
    else {
        return None;
    };
    let raw = block.raw[marker_range.end..].trim();
    Some((*level, split_trailing_block_id(raw).map_or(raw, |(s, _)| s)))
}

/// Resolve against one immutable read. Duplicate author-supplied anchors
/// cannot silently select the first occurrence.
pub fn excerpt(body: &str, digest: &str, anchor: &str) -> Result<String, EngineError> {
    let anchor = anchor.trim();
    let blocks = parse_body_blocks(body);
    let missing = || EngineError::NotFound("未找到指定段落，请重新搜索。".into());
    if let Some(position) = anchor.strip_prefix("block:") {
        let (index, expected) = position.split_once('@').ok_or_else(missing)?;
        if expected != digest || expected.is_empty() {
            return Err(EngineError::InvalidQuery(
                "原文已更新，请重新搜索并选择段落。".into(),
            ));
        }
        let index = index.parse::<usize>().map_err(|_| missing())?;
        return blocks.get(index).map(|b| b.raw.clone()).ok_or_else(missing);
    }
    let key = anchor.strip_prefix('#').unwrap_or(anchor).trim();
    if key.is_empty() {
        return Err(missing());
    }
    let id = key.strip_prefix('^');
    let title = key.to_lowercase();
    let mut matches = blocks.iter().enumerate().filter(|(_, b)| {
        if let Some(id) = id {
            block_id(b) == Some(id)
        } else {
            heading(b).is_some_and(|(_, h)| h.to_lowercase() == title)
        }
    });
    let (start, block) = matches.next().ok_or_else(missing)?;
    if matches.next().is_some() {
        return Err(EngineError::InvalidQuery(
            "找到多个同名标题或块，请在搜索结果中选择具体段落。".into(),
        ));
    }
    if id.is_some() {
        return Ok(block.raw.clone());
    }
    let (level, _) = heading(block).ok_or_else(missing)?;
    let end = blocks
        .iter()
        .enumerate()
        .skip(start + 1)
        .find(|(_, b)| heading(b).is_some_and(|(l, _)| l <= level))
        .map_or(blocks.len(), |(i, _)| i);
    Ok(blocks[start..end]
        .iter()
        .map(|b| b.raw.as_str())
        .collect::<Vec<_>>()
        .join("\n"))
}

fn locate(body: &str, digest: &str, terms: &[String], query: &str) -> Option<SearchPassage> {
    if terms.is_empty() {
        return None;
    }
    let blocks = parse_body_blocks(body);
    let mut best = None;
    let mut highest = 0;
    for (index, block) in blocks.iter().enumerate() {
        let text = block.raw.to_lowercase();
        let score = terms
            .iter()
            .filter(|s| text.contains(s.as_str()))
            // Two weaker synonyms elsewhere must not outrank the original
            // words at the actual point of use.
            .map(|s| s.chars().count().min(12) * if query.contains(s.as_str()) { 4 } else { 1 })
            .sum::<usize>();
        if score > highest {
            best = Some(index);
            highest = score;
        }
    }
    describe(&blocks, best?, digest, terms)
}

fn describe(
    blocks: &[ParsedBlock],
    index: usize,
    digest: &str,
    terms: &[String],
) -> Option<SearchPassage> {
    let selected = &blocks[index];
    let mut path = Vec::<(u8, String)>::new();
    for block in &blocks[..=index] {
        if let Some((level, name)) = heading(block) {
            path.retain(|(l, _)| *l < level);
            path.push((level, name.chars().take(96).collect()));
        }
    }
    let section_anchor = path.last().and_then(|(_, title)| {
        let lower = title.to_lowercase();
        let count = blocks
            .iter()
            .filter(|b| heading(b).is_some_and(|(_, h)| h.to_lowercase() == lower))
            .count();
        (count == 1 && !title.starts_with('^') && !title.is_empty() && title.chars().count() < 96)
            .then(|| format!("#{title}"))
    });
    let anchor = block_id(selected)
        .filter(|id| blocks.iter().filter(|b| block_id(b) == Some(id)).count() == 1)
        .map_or_else(|| format!("block:{index}@{digest}"), |id| format!("^{id}"));
    Some(SearchPassage {
        anchor,
        section_anchor,
        block_index: index as u32,
        headings: path.into_iter().map(|(_, label)| label).collect(),
        block_sha256: crate::index::sha256_hex(selected.raw.as_bytes()),
        snippet: crate::preview::search(&selected.raw, "", terms),
    })
}

impl KbIndex {
    /// Hydrate only the page shown to the caller, using the same indexed
    /// snapshot as the ranking pass. No filesystem reads or edits.
    pub fn explain_search_page(
        &self,
        query: &SearchQuery,
        hits: &[SearchHit],
    ) -> Result<HashMap<String, SearchExplanation>, EngineError> {
        let (text, _) = crate::index::split_search_text(&query.text);
        let mut out = HashMap::new();
        if text.is_empty() {
            return Ok(out);
        }
        let question = crate::retrieval::Question::parse(&text);
        let (terms, interpreted) = if let Some(literal) = crate::retrieval::verbatim(&text) {
            (vec![literal.to_lowercase()], false)
        } else if let Some(plan) = question {
            (plan.terms, true)
        } else if query.match_all {
            (
                text.split_whitespace().map(str::to_lowercase).collect(),
                false,
            )
        } else {
            (
                crate::index::split_query_terms(&text)
                    .into_iter()
                    .map(|t| t.to_lowercase())
                    .collect(),
                false,
            )
        };
        let folded = text.to_lowercase();
        let keys = hits
            .iter()
            .filter(|h| !h.matched_via_graph)
            .map(|h| h.note_key.as_str())
            .collect::<Vec<_>>();
        for page in keys.chunks(500) {
            let bind = std::iter::repeat_n("?", page.len())
                .collect::<Vec<_>>()
                .join(",");
            let mut stmt = self.conn().prepare(&format!(
                "SELECT f.note_key,f.title,f.aliases,f.tags,f.body,n.rel_path,n.content_sha256
                 FROM notes_fts f JOIN notes n ON n.note_key=f.note_key WHERE f.note_key IN ({bind})"
            ))?;
            let mut rows = stmt.query(rusqlite::params_from_iter(page))?;
            while let Some(row) = rows.next()? {
                let body: String = row.get(4)?;
                let mut evidence = SearchExplanation::default();
                let mut body_terms = Vec::new();
                for (name, value) in [
                    ("title", row.get::<_, String>(1)?.as_str()),
                    ("aliases", row.get::<_, String>(2)?.as_str()),
                    ("path", row.get::<_, String>(5)?.as_str()),
                    ("tags", row.get::<_, String>(3)?.as_str()),
                    ("body", body.as_str()),
                ] {
                    let value = value.to_lowercase();
                    let mut matched = false;
                    for term in
                        &crate::retrieval::matching_terms(&folded, &value, &terms, interpreted)
                    {
                        matched = true;
                        if name == "body" {
                            body_terms.push(term.clone());
                        }
                        if !evidence.terms.iter().any(|s| s.contains(term.as_str())) {
                            evidence.terms.retain(|s| !term.contains(s.as_str()));
                            evidence.terms.push(term.clone());
                        }
                    }
                    if matched {
                        evidence.fields.push(name.into());
                    }
                }
                if interpreted {
                    evidence.fields.push("question".into());
                    evidence
                        .terms
                        .sort_by_key(|word| folded.find(word.as_str()).unwrap_or(usize::MAX));
                }
                evidence.terms.truncate(8);
                evidence.passage = locate(&body, &row.get::<_, String>(6)?, &body_terms, &folded);
                out.insert(row.get(0)?, evidence);
            }
        }
        Ok(out)
    }
}
