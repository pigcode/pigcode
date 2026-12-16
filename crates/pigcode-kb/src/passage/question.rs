//! Passage ranking for a single, already authorized library. Search keeps a
//! single hit per note, but an answer may need two passages from one note.
use super::*;
use crate::index::sha256_hex;
use crate::retrieval::{Question, matching_terms};
use std::collections::HashSet;

#[derive(Debug)]
pub struct EvidenceBlock {
    pub note_key: String,
    pub digest: String,
    pub position: SearchPassage,
    pub excerpt: String,
    pub truncated: bool,
    pub score: f64,
    pub terms: Vec<String>,
}

fn window(raw: &str, terms: &[String]) -> String {
    let text = raw.trim();
    const MAX: usize = 920;
    if text.len() <= MAX {
        return text.to_owned();
    }
    let lower = text.to_lowercase();
    let at = terms
        .iter()
        .filter_map(|t| lower.find(t))
        .min()
        .unwrap_or(0);
    let start = text.floor_char_boundary(at.saturating_sub(MAX / 3).min(text.len() - MAX));
    text[start..text.floor_char_boundary(start + MAX)].to_owned()
}

/// Only unique author IDs or a unique unchanged block may locate a revision
/// for comparison. Never fall back to the old ordinal or the first heading.
pub fn compare_current_block(
    body: &str,
    digest: &str,
    anchor: &str,
    block_hash: &str,
) -> Option<(SearchPassage, String, bool)> {
    let blocks = parse_body_blocks(body);
    let mut found = blocks.iter().enumerate().filter(|(_, b)| {
        if let Some(id) = anchor.strip_prefix('^') {
            block_id(b) == Some(id)
        } else {
            sha256_hex(b.raw.as_bytes()) == block_hash
        }
    });
    let (index, b) = found.next()?;
    if found.next().is_some() {
        return None;
    }
    let excerpt = window(&b.raw, &[]);
    let truncated = excerpt.len() < b.raw.trim().len();
    Some((describe(&blocks, index, digest, &[])?, excerpt, truncated))
}

impl KbIndex {
    pub fn answer_passages(
        &self,
        question: &str,
        folder: Option<&str>,
        note: Option<&str>,
    ) -> Result<Vec<EvidenceBlock>, EngineError> {
        let (words, _) = crate::index::split_search_text(question);
        if words.trim().is_empty() {
            return Ok(vec![]);
        }
        // Accept telegraphic questions as well as grammatically complete ones.
        let plain = words.trim_end_matches(['?', '？']).trim();
        let phrase = format!("{plain}？");
        let plan = Question::parse(&phrase);
        let mut terms = plan
            .as_ref()
            .map(|q| q.terms.clone())
            .unwrap_or_else(|| crate::index::split_query_terms(plain));
        terms.retain(|w| !w.is_empty());
        terms.truncate(56);
        for term in &mut terms {
            *term = term.to_lowercase();
        }
        let accepted = note.map(|k| HashSet::from([k.to_owned()]));
        let query = SearchQuery {
            text: if plan.is_some() {
                phrase
            } else {
                plain.to_owned()
            },
            folder_prefix: folder.map(str::to_owned),
            tags: crate::index::split_search_text(question).1,
            match_all: false,
            expand_graph_hops: 0,
            limit: 32,
            ..Default::default()
        };
        let mut candidates = self.search_in_scope(&query, accepted.as_ref())?;
        // A unique noun in a telegraphic Chinese question can be the only
        // overlap with a procedure. Retry literal pairs in the *same* scope.
        // Never drop an identifier (error code, file name or version).
        if candidates.is_empty()
            && plan.is_some()
            && !plain.chars().any(|c| c.is_ascii_alphanumeric())
        {
            let pairs = terms
                .iter()
                .filter(|w| w.chars().count() == 2 && plain.contains(w.as_str()))
                .take(8)
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            if !pairs.is_empty() {
                candidates = self.search_in_scope(
                    &SearchQuery {
                        text: pairs,
                        ..query
                    },
                    accepted.as_ref(),
                )?;
            }
        }
        if candidates.is_empty() {
            return Ok(vec![]);
        }
        let bind = std::iter::repeat_n("?", candidates.len())
            .collect::<Vec<_>>()
            .join(",");
        let mut stmt = self.conn().prepare(&format!(
            "SELECT f.note_key, f.body, n.content_sha256, n.title, f.aliases
             FROM notes_fts f JOIN notes n ON f.note_key=n.note_key WHERE f.note_key IN ({bind})"
        ))?;
        let mut rows = stmt.query(rusqlite::params_from_iter(
            candidates.iter().map(|h| &h.note_key),
        ))?;
        let mut out = Vec::new();
        let lower = plain.to_lowercase();
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            let body: String = row.get(1)?;
            let digest: String = row.get(2)?;
            let title =
                format!("{} {}", row.get::<_, String>(3)?, row.get::<_, String>(4)?).to_lowercase();
            let blocks = parse_body_blocks(&body);
            let mut headings = Vec::<(u8, String)>::new();
            let mut ranked = Vec::new();
            for (index, b) in blocks.iter().enumerate() {
                if let Some((level, name)) = heading(b) {
                    headings.retain(|(n, _)| *n < level);
                    headings.push((level, name.to_lowercase()));
                    continue;
                }
                if b.raw.trim().is_empty() || matches!(b.kind, BlockKind::ThematicBreak) {
                    continue;
                }
                let raw = b.raw.to_lowercase();
                let mut matches = Vec::new();
                let mut lexical = 0.;
                let mut contextual = 0.;
                for term in &terms {
                    let weight = if lower.contains(term) { 1.0 } else { 0.36 };
                    let points = weight * (term.chars().count().min(8) as f64);
                    if raw.contains(term) {
                        lexical += points;
                        matches.push(term.clone());
                    }
                    if headings.iter().any(|(_, h)| h.contains(term)) {
                        contextual += points * 0.65;
                    }
                    if title.contains(term) {
                        contextual += points * 0.38;
                    }
                }
                let why = ["为什么", "为何", "原因", "怎么回事"]
                    .iter()
                    .any(|w| lower.contains(w));
                let explanation = why
                    && headings.iter().any(|(_, h)| {
                        ["原因", "根因", "成因", "分析", "诊断"]
                            .iter()
                            .any(|w| h.contains(w))
                    });
                if lexical == 0. && contextual < 1.2 && !(explanation && contextual > 0.) {
                    continue;
                }
                let mut score = lexical + contextual;
                // A symptom often repeats the query more closely than its
                // explanation. Prefer substantive content in a matching section.
                if explanation {
                    score += 14.;
                }
                if why
                    && ["因为", "导致", "根因", "由于"]
                        .iter()
                        .any(|w| raw.contains(w))
                {
                    score += 4.;
                }
                if ["哪里", "在哪", "哪儿", "位置"]
                    .iter()
                    .any(|w| lower.contains(w))
                    && ["目录", "路径", "菜单", "侧栏", "位于", "面板", "文件夹"]
                        .iter()
                        .any(|w| raw.contains(w))
                {
                    score += 5.;
                }
                if ["验收", "预期", "判断", "确认"]
                    .iter()
                    .any(|w| lower.contains(w))
                    && ["应该", "应当", "必须", "才算", "预期", "代表"]
                        .iter()
                        .any(|w| raw.contains(w))
                {
                    score += 7.;
                }
                if raw.contains(&lower) {
                    score += 24.;
                }
                if block_id(b).is_some() {
                    score += 0.25;
                }
                if raw.starts_with("[[") && raw.ends_with("]]") {
                    score *= 0.25;
                }
                ranked.push((score, index, matches));
            }
            // A manual's verification steps often repeat the symptoms more
            // literally than its conclusion. Use the adjacent supporting
            // fields as context, but never include their text in the quoted
            // block. A field-specific lookup retains the original ordering.
            if !["依据", "适用版本", "复测步骤", "修复提交", "回归测试"]
                .iter()
                .any(|k| lower.contains(k))
            {
                let mut conclusion = None;
                let mut support = 0.0_f64;
                for (score, index, terms) in ranked.iter_mut().rev() {
                    let raw = blocks[*index].raw.trim();
                    if crate::manual::supporting_field(raw) {
                        support = support.max(*score);
                        conclusion = Some(*index);
                    } else {
                        if let Some(field) = conclusion
                            && !terms.is_empty()
                            && blocks[*index + 1..field].iter().all(|b| {
                                b.raw.trim().is_empty() || crate::manual::supporting_field(&b.raw)
                            })
                        {
                            *score += support * 0.55;
                        }
                        support = 0.;
                        conclusion = None;
                    }
                }
            }
            ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            for (score, index, matches) in ranked.into_iter().take(3) {
                let raw = &blocks[index].raw;
                let quote = window(raw, &matches);
                let matched = matching_terms(&lower, &quote.to_lowercase(), &matches, true);
                let Some(position) = describe(&blocks, index, &digest, &matches) else {
                    continue;
                };
                out.push(EvidenceBlock {
                    note_key: key.clone(),
                    digest: digest.clone(),
                    position,
                    truncated: quote.len() < raw.trim().len(),
                    excerpt: quote,
                    score,
                    terms: matched.into_iter().take(8).collect(),
                });
            }
        }
        out.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.note_key.cmp(&b.note_key))
                .then_with(|| a.position.block_index.cmp(&b.position.block_index))
        });
        out.truncate(8);
        Ok(out)
    }
}
