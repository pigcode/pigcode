//! Body byte positions use sparse prefix sums. Character input only changes
//! one run of bytes and the starts of subsequent groups, never every block.
use crate::{BlockId, BlockKind, BlockNode};
use std::collections::HashMap;

pub(super) const CHUNK: usize = 128;

#[derive(Debug, Clone, Default)]
pub(super) struct Lookup {
    pub positions: HashMap<BlockId, usize>,
    pub starts: Vec<usize>,
    pub headings: Vec<usize>,
    pub embeds: Vec<usize>,
    pub len: usize,
    pub edited: Option<usize>,
}
impl Lookup {
    pub fn build(blocks: &[BlockNode]) -> Self {
        let mut result = Self {
            positions: HashMap::with_capacity(blocks.len()),
            starts: Vec::with_capacity(blocks.len().div_ceil(CHUNK)),
            ..Self::default()
        };
        let mut bytes = 0usize;
        for (i, b) in blocks.iter().enumerate() {
            if i % CHUNK == 0 {
                result.starts.push(bytes);
            }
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
        self.edited = Some(index);
        true
    }
}
