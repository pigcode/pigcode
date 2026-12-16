//! A section is pinned to its heading when the user limits a search.
//! A missing heading must never turn a limited replacement into a global one.
use super::*;
use pigcode_kb::{BlockId, BlockKind};

#[derive(Debug)]
pub(super) struct Section {
    heading: Option<BlockId>,
    level: u8,
    rows: Range<usize>,
}

fn heading_at(doc: &DocumentBuffer, index: usize) -> Option<usize> {
    let headings = doc.heading_indices();
    headings
        .partition_point(|i| *i <= index)
        .checked_sub(1)
        .map(|i| headings[i])
}

impl Section {
    pub(super) fn start_row(&self) -> usize {
        self.rows.start
    }

    pub(super) fn starting_at(doc: &DocumentBuffer, start: usize) -> Option<Self> {
        let heading = doc.block_by_index(start)?;
        let BlockKind::Heading { level, .. } = heading.kind else {
            return None;
        };
        let mut section = Self {
            heading: Some(heading.id),
            level,
            rows: 0..0,
        };
        section.refresh(doc);
        Some(section)
    }

    pub(super) fn refresh(&mut self, doc: &DocumentBuffer) {
        self.rows = 0..0;
        let Some(start) = self.heading.and_then(|id| doc.block_index(id)) else {
            return;
        };
        if !matches!(doc.blocks()[start].kind, BlockKind::Heading {level,..} if level==self.level) {
            return;
        }
        let headings = doc.heading_indices();
        let next = headings.partition_point(|&i| i <= start);
        let end = headings[next..].iter().copied().find(|&i| {
            matches!(doc.blocks()[i].kind, BlockKind::Heading { level, .. } if level <= self.level)
        }).unwrap_or(doc.block_count());
        self.rows = start..end;
    }

    pub(super) fn invalidate(&mut self) {
        // IDs restart on a reload. Do not bind to a new, unrelated heading.
        self.heading = None;
        self.rows = 0..0;
    }

    pub(super) fn affected(
        &self,
        doc: &DocumentBuffer,
        old: &Range<usize>,
        new: &Range<usize>,
    ) -> bool {
        // A normal keystroke never walks the heading index. Only a changed
        // boundary, a newly introduced heading or a splice can alter scope.
        old != new
            || old.len() != 1
            || old.start == self.rows.start
            || old.start == self.rows.end
            || matches!(doc.blocks()[new.start].kind, BlockKind::Heading { .. })
    }

    pub(super) fn title<'a>(&self, doc: &'a DocumentBuffer) -> Option<&'a str> {
        if self.rows.is_empty() {
            return None;
        }
        let block = doc.block(self.heading?)?;
        let BlockKind::Heading { marker_range, .. } = block.kind else {
            return None;
        };
        Some(block.raw[marker_range.end..].trim())
    }
}

impl NoteFind {
    pub(super) fn search_rows(&self, doc: &DocumentBuffer) -> Range<usize> {
        self.section
            .as_ref()
            .map_or(0..doc.block_count(), |s| s.rows.clone())
    }

    pub(super) fn section_target(&self, doc: &DocumentBuffer) -> Option<usize> {
        let anchor = self
            .origin
            .as_ref()
            .and_then(|a| doc.block_index(a.pos.block_id))?;
        heading_at(doc, anchor)
    }

    pub(super) fn toggle_section(&mut self, doc: &DocumentBuffer) {
        if self.section.take().is_none()
            && let Some(index) = self.section_target(doc)
        {
            self.section = Section::starting_at(doc, index);
        }
    }
}
