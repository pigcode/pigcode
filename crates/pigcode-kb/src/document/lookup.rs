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
        let delta = new.raw.len() as isize - old.raw.len() as isize;
        if delta != 0 {
            self.len = self.len.saturating_add_signed(delta);
            for pos in &mut self.starts[index / CHUNK + 1..] {
                *pos = pos.saturating_add_signed(delta);
            }
        }
        let line_delta = block_lines(&new.raw) as isize - block_lines(&old.raw) as isize;
        if line_delta != 0 {
            for line in &mut self.lines[index + 1..] {
                *line = line.saturating_add_signed(line_delta);
            }
            self.last_line = self.last_line.saturating_add_signed(line_delta);
        }
        self.change = Some((index, 1, 1));
        self.edited = Some(index);
        true
    }
}

fn block_lines(source: &str) -> usize {
    if source.contains('\n') {
        source.matches('\n').count() + 1
    } else {
        1
    }
}
