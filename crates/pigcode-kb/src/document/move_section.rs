//! Move an entire heading subtree without serializing the rest of the
//! document. Keep whitespace that separates sections in its original slot.
use super::{BlockKind, DocPos, DocSelection, DocumentBuffer, TextSplice, unclosed};

impl DocumentBuffer {
    /// Insertion point for typing straight after navigating to a section.
    /// Leave the prefix, optional closing hashes, ID and line ending intact.
    pub fn heading_caret(&self, ordinal: usize) -> Option<DocPos> {
        let block = &self.blocks[*self.heading_indices().get(ordinal)?];
        let BlockKind::Heading { marker_range, .. } = block.kind else {
            return None;
        };
        let raw = block.raw.trim_end();
        let label = crate::parser::split_trailing_block_id(raw).map_or(raw, |(title, _)| title);
        let unmarked = label.trim_end_matches('#');
        let end = if unmarked.ends_with([' ', '\t']) {
            unmarked.trim_end().len()
        } else {
            label.len()
        };
        Some(DocPos::new(block.id, end.max(marker_range.end)))
    }

    /// Swap a heading and its children with the adjacent sibling. Returns
    /// a caret inside the relocated heading. A missing peer, an open fence
    /// or two identical sections leave both the buffer and history intact.
    pub fn move_heading_section(&mut self, ordinal: usize, up: bool) -> Option<DocPos> {
        let headings = self.heading_indices();
        let level = |i: usize| match self.blocks[*headings.get(i)?].kind {
            BlockKind::Heading { level, .. } => Some(level),
            _ => None,
        };
        let depth = level(ordinal)?;
        let boundary = |i: usize| level(i).is_some_and(|n| n <= depth);
        let (a, b) = if up {
            ((0..ordinal).rev().find(|&i| boundary(i))?, ordinal)
        } else {
            (
                ordinal,
                (ordinal + 1..headings.len()).find(|&i| boundary(i))?,
            )
        };
        if level(a)? != depth || level(b)? != depth {
            return None;
        }
        let first = headings[a];
        let second = headings[b];
        let limit = (b + 1..headings.len())
            .find(|&i| boundary(i))
            .map_or(self.blocks.len(), |i| headings[i]);
        // Moving an unclosed fence earlier would absorb the next heading.
        if self.blocks[second..limit]
            .iter()
            .any(|block| unclosed(&block.kind))
        {
            return None;
        }

        let start = |i: usize| DocPos::new(self.blocks[i].id, 0);
        let content_end = |limit: usize| {
            let i = (0..limit)
                .rev()
                .find(|&i| !self.blocks[i].raw.trim().is_empty())?;
            let last = &self.blocks[i];
            // The final CR belongs to the following LF, even when the
            // other section ends at EOF without a final newline.
            let n = last.raw.strip_suffix('\r').unwrap_or(&last.raw).len();
            Some(DocPos::new(last.id, n))
        };
        let from = start(first);
        let left_end = content_end(second)?;
        let to = content_end(limit)?;
        let body_start = self.block_body_start(first);
        let middle = self.block_body_start(second) - body_start;
        let separator = self.doc_pos_to_body_offset(left_end)? - body_start;
        let deleted = self.extract_markdown(DocSelection::new(from, to))?;
        let (before, tail) = deleted.split_at(separator);
        let (gap, after) = tail.split_at(middle - separator);
        if before == after {
            return None;
        }
        let inserted = [after, gap, before].concat();
        let caret = self.heading_caret(ordinal)?.utf8_offset;
        let old = if up { body_start + middle } else { body_start } + caret;
        let new = if up {
            body_start
        } else {
            body_start + after.len() + gap.len()
        } + caret;
        let edit = TextSplice {
            body_start,
            deleted,
            inserted,
        };
        self.apply_splice(&edit);
        self.undo_stack
            .record("move section", edit, Some((old, old)), Some((new, new)));
        Some(self.body_offset_to_doc_pos(new))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_depth_move_preserves_separators_and_tracks_the_heading_through_undo() {
        for eol in ["\n", "\r\n"] {
            for suffix in ["", "\n", "\n\n"] {
                let first = "## 第一版\n\n- 第一项\n- 第二项\n\n#### 子节\n甲";
                let last = "## 第二版\n\n🚇 地铁续写";
                let make = |a: &str, b: &str| {
                    format!("---\nteam: QA\n---\n# 手册\n\n{a}\n \n\n{b}{suffix}")
                        .replace('\n', eol)
                };
                let source = make(first, last);
                let mut doc = DocumentBuffer::from_markdown(&source);
                assert!(doc.move_heading_section(1, true).is_none());
                assert!(doc.move_heading_section(2, false).is_none());
                assert!(!doc.can_undo());
                let moved = doc.move_heading_section(1, false).unwrap();
                assert_eq!(doc.to_markdown(), make(last, first));
                assert!(
                    doc.block(moved.block_id)
                        .unwrap()
                        .raw
                        .starts_with("## 第一版")
                );
                assert_eq!(doc.undo_len(), 1);
                let restored = doc.undo().unwrap();
                assert_eq!(restored.anchor, restored.focus);
                assert_eq!(doc.to_markdown(), source);
                assert!(
                    doc.block(restored.focus.block_id)
                        .unwrap()
                        .raw
                        .starts_with("## 第一版")
                );
                let redone = doc.redo().unwrap();
                assert!(
                    doc.block(redone.focus.block_id)
                        .unwrap()
                        .raw
                        .starts_with("## 第一版")
                );
                doc.move_heading_section(2, true).unwrap();
                assert_eq!(doc.to_markdown(), source);
            }
        }
    }

    #[test]
    fn move_is_local_and_does_not_hide_a_sibling_in_an_unclosed_fence() {
        let mut doc =
            DocumentBuffer::from_markdown("# A\none\n# B\ntwo\n# C\nthree\n# D\n```\nend");
        assert!(doc.move_heading_section(3, true).is_none());
        let last = doc.blocks().last().unwrap().id;
        doc.move_heading_section(1, false).unwrap();
        assert_eq!(doc.blocks().last().unwrap().id, last);
        let splice = &doc.undo_stack.undo.back().unwrap().splices[0];
        assert_eq!(splice.deleted, "# B\ntwo\n# C\nthree");
        assert_eq!(splice.inserted, "# C\nthree\n# B\ntwo");
    }
}
