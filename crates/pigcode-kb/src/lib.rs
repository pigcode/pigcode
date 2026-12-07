//! `pigcode-kb` — Pigcode Knowledge Base Live Preview Core.
//!
//! Provides:
//! - [`DocumentBuffer`]: stable `BlockId` block-stream document model, lossless Markdown
//!   serialization, incremental re-parsing, cross-block selection/edit operations, and unified
//!   cross-block Undo/Redo command stack.
//! - [`parser`]: normalized Pigcode Markdown block & inline parser (YAML frontmatter isolation,
//!   headings, inline styles, wikilinks/embeds, standard links, nested `#tags`, lists/tasks,
//!   blockquotes/callouts, fenced code, GFM tables, inline/block LaTeX math, Mermaid blocks).
//! - [`project_block`]: pure deterministic Live Preview projection engine emitting UTF-8 byte
//!   ranges for `spans`, `concealed`, `replacements`, `strikes`, `line_fills`, `links`, and
//!   `widget_kind` across `ViewMode::{LivePreview, Source, Reading}`.
//! - [`benchmark`]: standardized 10,000-line (~500 KB) mixed CJK/English stress document generator.
//! - [`fixtures`]: shared cross-language golden JSON fixture schema types.

pub mod benchmark;
pub mod document;
pub mod fixtures;
pub mod model;
pub mod parser;
pub mod projection;

pub use benchmark::{StressDoc, StressDocStats, generate_stress_document, generate_stress_document_10k};
pub use document::{DocumentBuffer, TextSplice, UndoEntry, UndoStack};
pub use fixtures::{
    ExpectedBlock, ExpectedFrontmatter, ExpectedLineFill, ExpectedLink, ExpectedReplacement,
    ExpectedSpan, FixtureCase, FixturePos, FixtureSelection, GoldenFixture,
};
pub use model::{
    BlockId, BlockKind, BlockNode, ByteRange, CalloutFold, ColumnAlign, CompletionKind,
    CompletionTrigger, DocPos, DocSelection, EmbedKind, Frontmatter, GfmTable, InlineNode, KbError,
    ListMarker, QuoteLineMeta, TableCell, TaskMeta, ViewMode, ceil_to_char_boundary,
    clamp_to_char_boundary,
};
pub use parser::{
    ExtractedFrontmatter, ParsedBlock, escape_table_pipes, extract_frontmatter, parse_body_blocks,
    parse_inline, unescape_table_pipes,
};
pub use projection::{
    BlockProjection, LineFill, LineFillKind, LinkKind, LinkRange, Replacement, ReplacementKind,
    SpanRange, SpanStyle, WidgetKind, project_block,
};
