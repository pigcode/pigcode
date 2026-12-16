//! Confirm a saved body without allocating another serialized copy. A
//! read-only follower can also accept one paragraph change without losing
//! unrelated block IDs, section filters or its position in a long document.
use super::*;

/// The unmatched tail starts at a block boundary. A separator belongs to
/// the preceding block, so a trailing newline is significant.
fn mismatch<'a>(blocks: &[BlockNode], mut body: &'a str) -> Option<(usize, &'a str)> {
    for (i, block) in blocks.iter().enumerate() {
        let Some(after) = body.strip_prefix(&block.raw) else {
            return Some((i, body));
        };
        if i + 1 == blocks.len() {
            return (!after.is_empty()).then_some((i, body));
        }
        let Some(rest) = after.strip_prefix('\n') else {
            return Some((i, body));
        };
        body = rest;
    }
    (!body.is_empty()).then_some((blocks.len(), body))
}

impl DocumentBuffer {
    /// Compare against a host acknowledgement byte for byte, including
    /// trailing Markdown hard breaks and empty lines.
    pub fn body_matches(&self, body: &str) -> bool {
        self.body_byte_len() == body.len() && mismatch(&self.blocks, body).is_none()
    }

    /// Apply a saved, non-structural paragraph edit to a clean reader.
    /// Returns the changed block ID, or None without mutation if a full
    /// reload is required. Never makes a host update undoable as local input.
    pub fn try_reload_paragraph(&mut self, markdown: &str) -> Option<BlockId> {
        if self.can_undo() || self.can_redo() || self.undo_stack.in_transaction() {
            return None;
        }
        let header = extract_frontmatter(markdown);
        let body = &markdown[header.as_ref().map_or(0, |fm| fm.body_start)..];
        let (index, remaining) = mismatch(&self.blocks, body)?;
        let old = self.blocks.get(index)?;
        if !matches!(old.kind, BlockKind::Paragraph) || block_is_local_multiline_neighbor(old) {
            return None;
        }
        let next = if index + 1 == self.blocks.len() {
            if remaining.contains('\n') {
                return None;
            }
            remaining
        } else {
            let (line, rest) = remaining.split_once('\n')?;
            if mismatch(&self.blocks[index + 1..], rest).is_some() {
                return None;
            }
            line
        };
        // A plain line cannot open a fence, extend a table or join a
        // neighbouring quote. Parse its inline Markdown exactly as on load.
        if !next.starts_with(char::is_alphabetic) || contains_unescaped_pipe(next) {
            return None;
        }
        let parsed = parse_body_blocks(next);
        if !matches!(parsed.as_slice(), [p] if matches!(p.kind,BlockKind::Paragraph) && p.raw==next)
        {
            return None;
        }
        let (start, before, after) = diff_utf8_bounds(&old.raw, next);
        let id = old.id;
        self.splice_reparse_window(index, index, parsed);
        self.lookup.splice = Some(BlockSplice {
            index,
            start,
            removed: before - start,
            inserted: after - start,
        });
        self.version += 1;
        (self.frontmatter, self.frontmatter_separator) = header.map_or_else(
            || (None, String::new()),
            |h| (Some(h.frontmatter), h.separator),
        );
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_ack_does_not_ignore_line_endings_headers_or_whitespace() {
        for sample in [
            "",
            "\n",
            "  ",
            "原稿\r\n正文  \r\n",
            "a\nb\n\n",
            "## 节\n~~~md\nhello\n~~~\n",
            "| a | b |\n|--|--|\n|1|2|",
        ] {
            let doc = DocumentBuffer::from_markdown(sample);
            assert!(doc.body_matches(sample));
            assert!(!doc.body_matches(&format!("{sample}\n")));
            for i in 0..sample.len() {
                if sample.is_char_boundary(i) {
                    assert!(!doc.body_matches(&sample[..i]));
                }
            }
        }
        let doc = DocumentBuffer::from_markdown("---\ntags: [a]\n---\n正文");
        assert!(doc.body_matches("正文"));
        assert!(!doc.body_matches("条目"));
    }

    #[test]
    fn follower_keeps_other_ids_and_matches_a_full_parse() {
        let before = "# 交接\n\n开始写。\n\n~~~md\n嵌入的换行\n~~~\n\n## 收尾\n核对。";
        let mut doc = DocumentBuffer::from_markdown(before);
        let ids: Vec<_> = doc.blocks().iter().map(|b| b.id).collect();
        for changed in [
            before.replace("写。", "写**记录**。"),
            format!(
                "---\ntags: [地铁]\n---\n{}",
                before.replace("写。", "写[[链接]]。")
            ),
            before.to_owned(),
            before.replace("核对。", "重复核对。"),
        ] {
            let previous = doc.version();
            let id = doc.try_reload_paragraph(&changed).unwrap();
            let parsed = DocumentBuffer::from_markdown(&changed);
            assert_eq!(doc.to_markdown(), changed);
            assert_eq!(doc.block_count(), parsed.block_count());
            assert_eq!(doc.source_line_count(), parsed.source_line_count());
            assert_eq!(doc.heading_indices(), parsed.heading_indices());
            assert_eq!(doc.single_block_edit_since(previous), doc.block_index(id));
            assert!(!doc.can_undo() && !doc.can_redo());
            for (i, (block, other)) in doc.blocks().iter().zip(parsed.blocks()).enumerate() {
                assert_eq!(block.id, ids[i]);
                assert_eq!(block.kind, other.kind);
                assert_eq!(block.inline, other.inline);
                assert_eq!(
                    doc.source_line(DocPos::new(block.id, 0)),
                    parsed.source_line(DocPos::new(other.id, 0))
                );
            }
        }
    }

    #[test]
    fn follower_rejects_ambiguous_changes_without_partial_mutation() {
        let original = "正文一\n正文二\n\n# 章节\n\n尾行";
        let mut doc = DocumentBuffer::from_markdown(original);
        let version = doc.version();
        for candidate in [
            original.replace("正文", "原稿"),
            original.replace("正文一", "新行\n原稿"),
            original.replace("正文二", "## 新章节"),
            original.replace("正文一", "表格 | 内容"),
            original.replace("正文二", "> 引用"),
            original.replace("章节", "改标题"),
            original.replace("正文二", "~~~rust"),
            format!("{original}\n"),
            original.to_owned(),
        ] {
            assert_eq!(doc.try_reload_paragraph(&candidate), None);
            assert_eq!(doc.to_markdown(), original);
            assert_eq!(doc.version(), version);
        }
        let id = doc.blocks()[0].id;
        doc.replace_block_raw(id, "临时写作", None).unwrap();
        assert_eq!(doc.try_reload_paragraph(original), None);
        doc.undo();
        assert!(doc.can_redo());
        assert_eq!(
            doc.try_reload_paragraph(&original.replace("尾行", "最后")),
            None
        );
        assert!(doc.can_redo());
    }
}
