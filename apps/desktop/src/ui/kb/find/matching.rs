//! Search raw Markdown in block order. Literal edits can keep the
//! unaffected prefix. Folded Unicode matches retain source byte ranges.
use super::*;
use crate::workspace_fs::find_matches_in_line;

impl NoteFind {
    fn match_ranges<'a>(
        raw: &'a str,
        query: &'a str,
        fold: bool,
    ) -> impl Iterator<Item = Range<usize>> + 'a {
        // The searchable buffer already stores the original bytes. Literal
        // matches (including CJK) can stream straight into the shared index.
        let literal = (!fold && !query.is_empty())
            .then(|| raw.match_indices(query).map(|(i, s)| i..i + s.len()));
        let insensitive = fold.then(|| {
            find_matches_in_line(raw, query)
                .into_iter()
                .map(|(start, end)| start..end)
        });
        literal
            .into_iter()
            .flatten()
            .chain(insensitive.into_iter().flatten())
    }

    fn pattern(text: &str, match_case: bool) -> (std::borrow::Cow<'_, str>, bool) {
        let fold = !match_case && text.chars().any(|c| c.is_uppercase() || c.is_lowercase());
        if fold {
            (text.to_lowercase().into(), true)
        } else {
            (text.into(), false)
        }
    }

    pub(crate) fn refresh(&mut self, doc: &DocumentBuffer) {
        self.cancel_confirmation();
        self.line_mark = None;
        self.matches.clear();
        if let Some(section) = &mut self.section {
            section.refresh(doc);
        }
        if !self.open || self.query.text.is_empty() {
            self.active = 0;
            self.show_list = false;
            return;
        }
        let (query, fold) = Self::pattern(&self.query.text, self.match_case);
        let rows = self.search_rows(doc);
        let mut add = |index: usize| {
            let raw = &doc.blocks()[index].raw;
            let hits = Self::match_ranges(raw, &query, fold);
            self.matches.extend(hits.map(|r| (index, r)));
        };
        if self.headings_only {
            let headings = doc.heading_indices();
            let start = headings.partition_point(|&i| i < rows.start);
            for &i in headings[start..].iter().take_while(|&&i| i < rows.end) {
                add(i);
            }
        } else {
            for index in rows {
                add(index);
            }
        }
        self.active = self.active.min(self.matches.len().saturating_sub(1));
        if self.matches.is_empty() {
            self.show_list = false;
        }
    }

    /// Splice only the edited rows. Inserting or removing rows before the
    /// active result changes its ordinal, but should keep the same paragraph.
    pub(in crate::ui::kb) fn update(&mut self, doc: &DocumentBuffer, previous: u64) {
        self.cancel_confirmation();
        self.line_mark = None;
        if !self.open {
            return;
        }
        let Some((old, new)) = doc.changed_blocks_since(previous) else {
            self.refresh(doc);
            return;
        };
        if let Some(scope) = &self.section {
            if scope.affected(doc, &old, &new) {
                self.refresh(doc);
                return;
            }
            if !self.search_rows(doc).contains(&new.start) {
                return;
            }
        }
        if self.query.text.is_empty() {
            return;
        }
        let mut first = self.matches.partition_point(|(i, _)| *i < old.start);
        let end = self.matches.partition_point(|(i, _)| *i < old.end);
        let (query, fold) = Self::pattern(&self.query.text, self.match_case);
        let mut scan_from = 0;
        let mut keep_at = None;
        if let Some(edit) = doc.single_block_splice_since(previous) {
            if let Some((row, hit)) = self.matches.get(self.active)
                && *row == edit.index
                && hit.start >= edit.start + edit.removed
            {
                keep_at = Some(hit.start - edit.removed + edit.inserted);
            }
            // Literal matches are non-overlapping and have a fixed byte
            // length. Keep the unchanged prefix, resuming just far enough
            // back for a new match to straddle the edit. Case folding can
            // expand a character, so recheck the whole row in that case.
            if !fold {
                let kept =
                    self.matches[first..end].partition_point(|(_, hit)| hit.end <= edit.start);
                let after_kept = if kept == 0 {
                    0
                } else {
                    self.matches[first + kept - 1].1.end
                };
                first += kept;
                let raw = &doc.blocks()[edit.index].raw;
                scan_from = raw
                    .ceil_char_boundary(edit.start.saturating_sub(query.len() - 1).max(after_kept));
            }
        }
        let hits = || {
            new.clone().flat_map(|index| {
                let block = &doc.blocks()[index];
                let raw = if self.headings_only
                    && !matches!(block.kind, pigcode_kb::BlockKind::Heading { .. })
                {
                    ""
                } else {
                    &block.raw[scan_from..]
                };
                Self::match_ranges(raw, &query, fold)
                    .map(move |hit| (index, hit.start + scan_from..hit.end + scan_from))
            })
        };
        // The common case is typing without changing any matches.
        if old == new && hits().eq(self.matches[first..end].iter().cloned()) {
            return;
        }
        let updated: Vec<_> = hits().collect();
        if old.len() != new.len() {
            for (index, _) in &mut self.matches[end..] {
                *index = *index - old.len() + new.len();
            }
        }
        if !self.matches.is_empty() && self.active >= end {
            self.active = self.active - (end - first) + updated.len();
        } else if self.active >= first && self.active < end {
            let same_hit = keep_at.and_then(|byte| {
                updated
                    .binary_search_by_key(&byte, |(_, hit)| hit.start)
                    .ok()
            });
            self.active = first
                + same_hit
                    .unwrap_or_else(|| (self.active - first).min(updated.len().saturating_sub(1)));
        }
        self.matches.splice(first..end, updated);
        if self.matches.is_empty() {
            self.show_list = false;
        }
        self.active = self.active.min(self.matches.len().saturating_sub(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_a_heading_keeps_the_filtered_results_live() {
        let mut doc = DocumentBuffer::from_markdown("# 概览\n\n发布\n\n## 发布");
        let mut find = NoteFind {
            open: true,
            headings_only: true,
            ..Default::default()
        };
        find.query.replace_text("发布");
        find.refresh(&doc);
        assert_eq!(find.matches.len(), 1);
        let v = doc.version();
        doc.replace_block_raw(doc.blocks()[0].id, "# 发布概览", None)
            .unwrap();
        assert!(doc.single_block_edit_since(v).is_some());
        find.update(&doc, v);
        assert_eq!(find.matches.len(), 2);
        assert_eq!(find.active, 1);
        assert_eq!(find.matches[1].0, *doc.heading_indices().last().unwrap());
    }

    #[test]
    fn incremental_search_tracks_edits_before_the_current_hit_and_undo() {
        let mut doc = DocumentBuffer::from_markdown("# 计划\n\nAPI 🚀\n\n校对\n\n检查 api");
        let mut find = NoteFind {
            open: true,
            ..Default::default()
        };
        find.query.replace_text("API");
        find.refresh(&doc);
        assert_eq!(find.matches.len(), 2);
        find.step(true);
        let chosen = find.matches[1].clone();
        let id = doc
            .blocks()
            .iter()
            .find(|b| b.raw.starts_with("校对"))
            .map(|b| b.id)
            .unwrap();
        let check = |doc: &DocumentBuffer, find: &NoteFind| {
            let mut fresh = NoteFind {
                open: true,
                ..Default::default()
            };
            fresh.query.replace_text("API");
            fresh.refresh(doc);
            assert_eq!(find.matches, fresh.matches);
            assert_eq!(find.matches[find.active], chosen);
        };
        for replacement in ["校对 Api-api 🚀", "无", "API", "接口 API api API"] {
            doc.replace_block_raw(id, replacement, None).unwrap();
            find.update(&doc, doc.version() - 1);
            check(&doc, &find);
        }
        doc.undo();
        find.update(&doc, doc.version() - 1);
        check(&doc, &find);
        doc.redo();
        find.update(&doc, doc.version() - 1);
        check(&doc, &find);
        let last = chosen.0;
        doc.replace_block_raw(doc.blocks()[last].id, "已删除命中", None)
            .unwrap();
        find.update(&doc, doc.version() - 1);
        assert_eq!(find.active + 1, find.matches.len());
    }

    #[test]
    fn unicode_ranges_wrap_in_both_directions_and_follow_reloads() {
        let doc = DocumentBuffer::from_markdown("🌿 笔记 与 笔记\n\n# 笔记");
        let mut find = NoteFind {
            open: true,
            ..Default::default()
        };
        find.query.replace_text("笔记");
        find.refresh(&doc);
        assert_eq!(find.matches.len(), 3);
        for (index, range) in &find.matches {
            assert_eq!(&doc.blocks()[*index].raw[range.clone()], "笔记");
        }
        find.step(true);
        assert_eq!(find.active, 2);
        find.step(false);
        assert_eq!(find.active, 0);
        assert_eq!(
            find.ranges(0).map(|(_, active)| active).collect::<Vec<_>>(),
            [true, false]
        );
        find.refresh(&DocumentBuffer::from_markdown("空白"));
        assert!(find.matches.is_empty());
        find.close();
        assert!(!find.open);
    }

    #[test]
    fn inline_edits_keep_the_same_hit_when_earlier_matches_are_inserted_or_deleted() {
        let raw = "甲核对，乙核对，丙核对";
        let mut doc = DocumentBuffer::from_markdown(raw);
        let mut find = NoteFind {
            open: true,
            ..Default::default()
        };
        find.query.replace_text("核对");
        find.refresh(&doc);
        find.step(false);
        for line in [
            "核对🌿 甲核对，乙核对，丙核对",
            "仅剩乙核对，丙核对",
            "乙核对，丙核对🌱",
        ] {
            let v = doc.version();
            doc.replace_block_raw(doc.blocks()[0].id, line, None)
                .unwrap();
            find.update(&doc, v);
            let hit = &find.matches[find.active].1;
            assert!(line[..hit.start].ends_with('乙'), "{line}: {hit:?}");
        }
    }

    #[test]
    fn incremental_text_matches_equal_full_scans_across_unicode_overlap_and_history() {
        for query in ["核对", "aaaa", "aba", "🌱", "αβ", "X", "验收 123"] {
            let mut doc = DocumentBuffer::from_markdown(
                "📔核对🌱验收 123 aaaaaababa αβ x核对ababa \n固定段落核对🌱验收 123 aaaaaababa αβ x",
            );
            let mut find = NoteFind {
                open: true,
                ..Default::default()
            };
            find.query.replace_text(query);
            find.refresh(&doc);
            let check = |find: &NoteFind, doc: &DocumentBuffer| {
                let mut expected = NoteFind {
                    open: true,
                    ..Default::default()
                };
                expected.query.replace_text(query);
                expected.refresh(doc);
                assert_eq!(
                    find.matches,
                    expected.matches,
                    "{query} @ {}",
                    doc.version()
                );
                assert!(find.active < find.matches.len() || find.matches.is_empty());
            };
            let mut seed = 31271u64;
            for step in 0..150 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let text = &doc.blocks()[0].raw;
                let offsets: Vec<_> = text
                    .char_indices()
                    .map(|(i, _)| i)
                    .chain([text.len()])
                    .collect();
                let at = seed as usize % offsets.len();
                let end = (at + ((seed >> 40) as usize % 4)).min(offsets.len() - 1);
                let value = [
                    "核", "对", "🌱", "a", "aa", "aba", "X", "αΒ", "aaaaa", "", query,
                ][step % 11];
                let v = doc.version();
                let next = format!("{}{}{}", &text[..offsets[at]], value, &text[offsets[end]..]);
                doc.replace_block_raw(doc.blocks()[0].id, &next, None)
                    .unwrap();
                find.update(&doc, v);
                check(&find, &doc);
                if step % 12 == 0 {
                    let v = doc.version();
                    doc.undo();
                    find.update(&doc, v);
                    check(&find, &doc);
                    let v = doc.version();
                    doc.redo();
                    find.update(&doc, v);
                    check(&find, &doc);
                }
            }
        }
    }
}
