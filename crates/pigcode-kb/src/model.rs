//! Core data model for Pigcode Knowledge Base Live Preview documents.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned by `DocumentBuffer` mutations and lookups.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum KbError {
    #[error("block {0:?} not found in document")]
    BlockNotFound(BlockId),

    #[error("invalid UTF-8 offset {offset} for block {block_id:?} of byte length {len}")]
    InvalidUtf8Offset {
        block_id: BlockId,
        offset: usize,
        len: usize,
    },

    #[error("block {0:?} is not a task list item")]
    NotATaskListItem(BlockId),

    #[error("block {0:?} is not a GFM table")]
    NotATable(BlockId),

    #[error("table cell out of bounds in block {block_id:?} (row={row:?}, col={col})")]
    TableCellOutOfBounds {
        block_id: BlockId,
        row: Option<usize>,
        col: usize,
    },
}

/// Stable, monotonically increasing identifier for a top-level document block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BlockId(pub u64);

/// UTF-8 byte range `[start, end)` relative to a block's `raw` source string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ByteRange {
    pub start: usize,
    pub end: usize,
}

impl ByteRange {
    /// Creates a new `ByteRange`. Panics in debug mode if `start > end`.
    #[inline]
    pub const fn new(start: usize, end: usize) -> Self {
        debug_assert!(start <= end);
        Self { start, end }
    }

    /// Creates a normalized `ByteRange` with `min(a, b)..max(a, b)`.
    #[inline]
    pub const fn normalized(a: usize, b: usize) -> Self {
        if a <= b {
            Self { start: a, end: b }
        } else {
            Self { start: b, end: a }
        }
    }

    #[inline]
    pub const fn len(self) -> usize {
        self.end - self.start
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.start == self.end
    }

    /// Closed-interval intersection: `[self.start, self.end] ∩ [other.start, other.end] != ∅`.
    /// Used by inline Live Preview expand/collapse rules (both endpoints trigger expansion).
    #[inline]
    pub const fn intersects_closed(self, other: Self) -> bool {
        self.start <= other.end && other.start <= self.end
    }

    /// Closed-interval containment: `self.start <= offset <= self.end`.
    #[inline]
    pub const fn contains_closed(self, offset: usize) -> bool {
        self.start <= offset && offset <= self.end
    }

    /// Half-open overlap: `[self.start, self.end) ∩ [other.start, other.end) != ∅`.
    #[inline]
    pub const fn overlaps_half_open(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }

    /// Shifts both endpoints forward by `delta` bytes.
    #[inline]
    pub const fn shift(self, delta: usize) -> Self {
        Self {
            start: self.start + delta,
            end: self.end + delta,
        }
    }

    /// Converts to a 2-element array `[start, end]` for compact fixture JSON serialization.
    #[inline]
    pub const fn to_pair(self) -> [usize; 2] {
        [self.start, self.end]
    }
}

impl From<[usize; 2]> for ByteRange {
    #[inline]
    fn from(pair: [usize; 2]) -> Self {
        Self::normalized(pair[0], pair[1])
    }
}

/// Logical document cursor position addressing a UTF-8 byte offset within a specific block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DocPos {
    pub block_id: BlockId,
    pub utf8_offset: usize,
}

impl DocPos {
    #[inline]
    pub const fn new(block_id: BlockId, utf8_offset: usize) -> Self {
        Self {
            block_id,
            utf8_offset,
        }
    }
}

/// Logical document selection spanning from `anchor` to `focus` (possibly across blocks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DocSelection {
    pub anchor: DocPos,
    pub focus: DocPos,
}

impl DocSelection {
    #[inline]
    pub const fn new(anchor: DocPos, focus: DocPos) -> Self {
        Self { anchor, focus }
    }

    #[inline]
    pub const fn collapsed(pos: DocPos) -> Self {
        Self {
            anchor: pos,
            focus: pos,
        }
    }

    #[inline]
    pub fn is_collapsed(&self) -> bool {
        self.anchor == self.focus
    }
}

/// Three-state rendering mode for Live Preview editors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ViewMode {
    #[default]
    LivePreview,
    Source,
    Reading,
}

/// Isolated top-of-file YAML frontmatter block (excluded from body `blocks`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frontmatter {
    /// Exact raw source including opening and closing `---` / `...` delimiter lines (no trailing separator).
    pub raw: String,
    /// Inner YAML content between the delimiter lines.
    pub yaml: String,
    /// Number of lines in `raw` (including opening and closing delimiter lines).
    pub line_count: usize,
}

/// List item marker type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ListMarker {
    Unordered { bullet: char },
    Ordered { number: u32, delimiter: char },
}

/// Task checkbox metadata on a list item (`- [ ] ` / `- [x] `).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskMeta {
    pub checked: bool,
    /// Byte range of `[ ]` or `[x]` inside `block.raw`.
    pub checkbox_range: ByteRange,
    /// Byte range of marker + space + checkbox (e.g. `- [ ]`) inside `block.raw`.
    pub marker_and_checkbox_range: ByteRange,
}

/// Per-line metadata inside a `Blockquote` or `Callout` block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuoteLineMeta {
    /// Full line byte range inside `block.raw` (excluding trailing `\n`).
    pub line_range: ByteRange,
    /// Leading quote marker range (e.g. `> ` or `> > `) inside `block.raw`.
    pub marker_range: ByteRange,
    /// Line content after quote markers (`marker_range.end..line_range.end`).
    pub content_range: ByteRange,
    /// Number of nested `>` markers on this line (>= 1).
    pub depth: u8,
}

/// Fold state indicator on a Callout header (`> [!type]+` / `> [!type]-` / `> [!type]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CalloutFold {
    #[default]
    None,
    Expanded,
    Collapsed,
}

/// Embed asset classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbedKind {
    Image,
    Note,
}

/// Column alignment in a GFM table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ColumnAlign {
    #[default]
    None,
    Left,
    Center,
    Right,
}

/// A single cell in a parsed GFM table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableCell {
    /// Trimmed raw cell content byte range inside `block.raw`.
    pub raw_range: ByteRange,
    /// Full cell byte range between pipe delimiters (including inner spaces) inside `block.raw`.
    pub outer_range: ByteRange,
    /// Display text with table-escaped `\|` unescaped to `|`.
    pub text: String,
    /// Inline AST nodes parsed from this cell with byte ranges relative to `block.raw`.
    pub inline: Vec<InlineNode>,
}

/// Parsed structure of a GFM table block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GfmTable {
    pub alignments: Vec<ColumnAlign>,
    pub header: Vec<TableCell>,
    pub rows: Vec<Vec<TableCell>>,
    /// Byte range of the separator line (`| --- | :---: |`) inside `block.raw`.
    pub delimiter_line_range: ByteRange,
}

/// Structural classification and metadata of a top-level Markdown block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BlockKind {
    Paragraph,
    Heading {
        /// Heading level 1..=6.
        level: u8,
        /// Byte range of leading `#... ` marker (including optional leading spaces and trailing space).
        marker_range: ByteRange,
    },
    ListItem {
        /// Byte length of leading indentation before list marker.
        indent_bytes: usize,
        /// Visual nesting depth (0-based).
        depth: u8,
        marker: ListMarker,
        /// Byte range of the marker token itself (e.g. `-` or `1.`).
        marker_range: ByteRange,
        /// Full prefix range from byte 0 through the space following the marker (and task checkbox if any).
        prefix_range: ByteRange,
        task: Option<TaskMeta>,
    },
    Blockquote {
        lines: Vec<QuoteLineMeta>,
    },
    Callout {
        /// Lowercase callout type identifier (e.g. `"warning"`, `"note"`, `"tip"`).
        callout_type: String,
        fold: CalloutFold,
        /// Explicit title text on line 0 (may be empty).
        title: String,
        /// Byte range of `[!type]` + optional `+`/`-` + trailing space on line 0.
        tag_range: ByteRange,
        /// Byte range of `> [!type]+ ` full header prefix concealed when inactive.
        header_prefix_range: ByteRange,
        /// Byte range of explicit title text on line 0 (empty range if no title).
        title_range: ByteRange,
        /// Byte range of line 0 inside `block.raw`.
        header_line_range: ByteRange,
        lines: Vec<QuoteLineMeta>,
    },
    CodeFence {
        fence_char: char,
        fence_len: usize,
        /// First whitespace-delimited token of the info string (trimmed).
        language: String,
        /// Full trimmed info string after opening fence.
        info_string: String,
        closed: bool,
        opening_line_range: ByteRange,
        closing_line_range: Option<ByteRange>,
    },
    MermaidBlock {
        fence_char: char,
        fence_len: usize,
        closed: bool,
        opening_line_range: ByteRange,
        closing_line_range: Option<ByteRange>,
    },
    Table {
        table: GfmTable,
    },
    MathBlock {
        closed: bool,
        single_line: bool,
        opening_range: ByteRange,
        closing_range: Option<ByteRange>,
        content_range: ByteRange,
    },
    EmbedBlock {
        target: String,
        note_path: String,
        heading: Option<String>,
        block_ref: Option<String>,
        alias: Option<String>,
        embed_kind: EmbedKind,
        raw_range: ByteRange,
        open_range: ByteRange,
        target_range: ByteRange,
        pipe_range: Option<ByteRange>,
        alias_range: Option<ByteRange>,
        close_range: ByteRange,
    },
    ThematicBreak,
}

impl BlockKind {
    /// Returns the canonical snake_case block kind identifier used by cross-language fixtures.
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Paragraph => "paragraph",
            Self::Heading { .. } => "heading",
            Self::ListItem { .. } => "list_item",
            Self::Blockquote { .. } => "blockquote",
            Self::Callout { .. } => "callout",
            Self::CodeFence { .. } => "code_fence",
            Self::MermaidBlock { .. } => "mermaid_block",
            Self::Table { .. } => "table",
            Self::MathBlock { .. } => "math_block",
            Self::EmbedBlock { .. } => "embed_block",
            Self::ThematicBreak => "thematic_break",
        }
    }
}

/// Inline syntax AST node with UTF-8 byte ranges relative to its owning block's `raw` string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InlineNode {
    Bold {
        range: ByteRange,
        open_range: ByteRange,
        content_range: ByteRange,
        close_range: ByteRange,
        children: Vec<InlineNode>,
    },
    Italic {
        range: ByteRange,
        open_range: ByteRange,
        content_range: ByteRange,
        close_range: ByteRange,
        delimiter: char,
        children: Vec<InlineNode>,
    },
    Strikethrough {
        range: ByteRange,
        open_range: ByteRange,
        content_range: ByteRange,
        close_range: ByteRange,
        children: Vec<InlineNode>,
    },
    Highlight {
        range: ByteRange,
        open_range: ByteRange,
        content_range: ByteRange,
        close_range: ByteRange,
        children: Vec<InlineNode>,
    },
    InlineCode {
        range: ByteRange,
        open_range: ByteRange,
        content_range: ByteRange,
        close_range: ByteRange,
    },
    InlineMath {
        range: ByteRange,
        open_range: ByteRange,
        content_range: ByteRange,
        close_range: ByteRange,
    },
    Wikilink {
        range: ByteRange,
        open_range: ByteRange,
        target_range: ByteRange,
        pipe_range: Option<ByteRange>,
        alias_range: Option<ByteRange>,
        close_range: ByteRange,
        target: String,
        note_path: String,
        heading: Option<String>,
        block_ref: Option<String>,
        alias: Option<String>,
    },
    Embed {
        range: ByteRange,
        open_range: ByteRange,
        target_range: ByteRange,
        pipe_range: Option<ByteRange>,
        alias_range: Option<ByteRange>,
        close_range: ByteRange,
        target: String,
        note_path: String,
        heading: Option<String>,
        block_ref: Option<String>,
        alias: Option<String>,
        embed_kind: EmbedKind,
    },
    Link {
        range: ByteRange,
        open_range: ByteRange,
        label_range: ByteRange,
        close_range: ByteRange,
        url: String,
        children: Vec<InlineNode>,
    },
    AutoLink {
        range: ByteRange,
        url: String,
    },
    Tag {
        range: ByteRange,
        name: String,
    },
    EscapedChar {
        range: ByteRange,
        char_range: ByteRange,
        ch: char,
    },
}

impl InlineNode {
    /// Returns the full outer source byte range of this inline node.
    pub const fn range(&self) -> ByteRange {
        match self {
            Self::Bold { range, .. }
            | Self::Italic { range, .. }
            | Self::Strikethrough { range, .. }
            | Self::Highlight { range, .. }
            | Self::InlineCode { range, .. }
            | Self::InlineMath { range, .. }
            | Self::Wikilink { range, .. }
            | Self::Embed { range, .. }
            | Self::Link { range, .. }
            | Self::AutoLink { range, .. }
            | Self::Tag { range, .. }
            | Self::EscapedChar { range, .. } => *range,
        }
    }
}

/// A single top-level block node inside a `DocumentBuffer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockNode {
    pub id: BlockId,
    pub revision: u64,
    pub kind: BlockKind,
    pub raw: String,
    pub inline: Vec<InlineNode>,
}

/// Trigger kind for inline completion popups (`[[` wikilink or `/` slash command).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionKind {
    Wikilink,
    Slash,
}

/// Active completion trigger context at a cursor position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionTrigger {
    pub kind: CompletionKind,
    /// Byte range inside the block to replace when accepting a candidate (including `[[` or `/`).
    pub replace_range: ByteRange,
    /// Query text typed after the trigger marker.
    pub query: String,
}

/// Clamps `offset` to the nearest valid UTF-8 char boundary at or before `offset` (and `<= s.len()`).
#[inline]
pub fn clamp_to_char_boundary(s: &str, offset: usize) -> usize {
    let mut off = offset.min(s.len());
    while off > 0 && !s.is_char_boundary(off) {
        off -= 1;
    }
    off
}

/// Clamps `offset` to the nearest valid UTF-8 char boundary at or after `offset` (and `<= s.len()`).
#[inline]
pub fn ceil_to_char_boundary(s: &str, offset: usize) -> usize {
    let mut off = offset.min(s.len());
    while off < s.len() && !s.is_char_boundary(off) {
        off += 1;
    }
    off
}
