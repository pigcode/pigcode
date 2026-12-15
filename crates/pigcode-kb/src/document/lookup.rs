//! Body byte positions use sparse prefix sums. Character input only changes
//! one run of bytes and the starts of subsequent groups, never every block.
use crate::{BlockId, BlockKind, BlockNode};
use std::collections::HashMap;

pub(super) const CHUNK: usize = 128;

#[derive(Debug, Clone, Default)]
pub(super) struct Lookup {
    pub positions: HashMap<BlockId, usize>,
    pub starts: Vec<usize>,
    /// One-based offsets within the body, including internal fence/table lines.
    pub lines: Vec<usize>,
    pub last_line: usize,
    pub change: Option<(usize, usize, usize)>,
    pub headings: Vec<usize>,
    pub embeds: Vec<usize>,
    pub len: usize,
    pub edited: Option<usize>,
    plain_tip: Option<usize>,
    pub splice: Option<super::BlockSplice>,
}
impl Lookup {
    pub fn build(blocks: &[BlockNode]) -> Self {
        let mut result = Self {
            positions: HashMap::with_capacity(blocks.len()),
            starts: Vec::with_capacity(blocks.len().div_ceil(CHUNK)),
            lines: Vec::with_capacity(blocks.len()),
            ..Self::default()
        };
        let mut bytes = 0usize;
        for (i, b) in blocks.iter().enumerate() {
            if i % CHUNK == 0 {
                result.starts.push(bytes);
            }
            result.lines.push(result.last_line + 1);
            result.last_line += block_lines(&b.raw);
            result.positions.insert(b.id, i);
            match b.kind {
                BlockKind::Heading { .. } => result.headings.push(i),
                BlockKind::EmbedBlock { .. } => result.embeds.push(i),
                _ => {}
            }
            bytes += b.raw.len() + 1;
        }
        result.len = bytes.saturating_sub(1);
        result
    }
    /// Only in-place edits preserving heading ordinals and embed sources
    /// are safe to publish as one changed block to dependent views.
    pub fn update_one(&mut self, index: usize, old: &BlockNode, new: &BlockNode) -> bool {
        let is_heading = |b: &BlockNode| matches!(b.kind, BlockKind::Heading { .. });
        let is_embed = |b: &BlockNode| matches!(b.kind, BlockKind::EmbedBlock { .. });
        if old.id != new.id || is_embed(old) || is_embed(new) || is_heading(old) != is_heading(new)
        {
            return false;
        }
        self.plain_tip = None;
        self.update_sizes(
            index,
            new.raw.len() as isize - old.raw.len() as isize,
            block_lines(&new.raw) as isize - block_lines(&old.raw) as isize,
        );
        true
    }

    /// Continue a proven single-line paragraph without reparsing its
    /// entire prefix. The first character rules out lists and block
    /// markers. No pipes, escapes, links, tags or delimiters can span the
    /// edit. Any other edit goes through the parser and invalidates the tip
    /// in update_one or a rebuilt Lookup.
    pub fn append_prose(
        &mut self,
        index: usize,
        block: &mut BlockNode,
        offset: usize,
        extra: &str,
    ) -> bool {
        let plain = |text: &str| {
            text.bytes().all(|b| {
                !b.is_ascii()
                    || b.is_ascii_alphanumeric()
                    || matches!(b, b' ' | b',' | b'.' | b'?' | b'!' | b'-')
            })
        };
        if offset != block.raw.len() || extra.is_empty() || !plain(extra) {
            return false;
        }
        if self.plain_tip != Some(index)
            && (!matches!(block.kind, BlockKind::Paragraph)
                || !block.inline.is_empty()
                || !block.raw.starts_with(char::is_alphabetic)
                || !plain(&block.raw))
        {
            return false;
        }
        block.raw.push_str(extra);
        block.revision += 1;
        self.plain_tip = Some(index);
        self.update_sizes(index, extra.len() as isize, 0);
        self.splice = Some(super::BlockSplice {
            index,
            start: offset,
            removed: 0,
            inserted: extra.len(),
        });
        true
    }

    fn update_sizes(&mut self, index: usize, delta: isize, line_delta: isize) {
        if delta != 0 {
            self.len = self.len.saturating_add_signed(delta);
            for pos in &mut self.starts[index / CHUNK + 1..] {
                *pos = pos.saturating_add_signed(delta);
            }
        }
        if line_delta != 0 {
            for line in &mut self.lines[index + 1..] {
                *line = line.saturating_add_signed(line_delta);
            }
            self.last_line = self.last_line.saturating_add_signed(line_delta);
        }
        self.change = Some((index, 1, 1));
        self.edited = Some(index);
    }
}

fn block_lines(source: &str) -> usize {
    if source.contains('\n') {
        source.matches('\n').count() + 1
    } else {
        1
    }
}
