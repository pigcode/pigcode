//! Pure Live Preview projection engine (`project_block`).
//!
//! Converts a parsed `BlockNode`, an optional active selection range inside that block,
//! and a `ViewMode` into a deterministic `BlockProjection` consumed by both Desktop (Rune)
//! and Mobile (Flutter) renderers and locked down by shared JSON golden fixtures.

use serde::{Deserialize, Serialize};

use crate::model::{BlockKind, BlockNode, ByteRange, EmbedKind, InlineNode, ListMarker, ViewMode};

/// Visual widget category for a projected block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetKind {
    Text,
    Table,
    Callout,
    EmbedImage,
    EmbedNote,
    MathBlock,
    MermaidBlock,
    ThematicBreak,
}

/// Semantic inline text styling token applied over a UTF-8 byte range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpanStyle {
    #[serde(rename = "heading_1")]
    Heading1,
    #[serde(rename = "heading_2")]
    Heading2,
    #[serde(rename = "heading_3")]
    Heading3,
    #[serde(rename = "heading_4")]
    Heading4,
    #[serde(rename = "heading_5")]
    Heading5,
    #[serde(rename = "heading_6")]
    Heading6,
    Bold,
    Italic,
    Strikethrough,
    Highlight,
    InlineCode,
    InlineMath,
    MathBlock,
    CodeBlock,
    CodeFenceMarker,
    Wikilink,
    WikilinkRaw,
    Embed,
    EmbedRaw,
    Link,
    Tag,
    SyntaxMarker,
    ListMarker,
    TaskCheckbox,
    TaskDone,
    Blockquote,
    CalloutHeader,
    CalloutTitle,
    TableHeader,
    TableDelimiter,
}

impl SpanStyle {
    pub const fn heading(level: u8) -> Self {
        match level {
            1 => Self::Heading1,
            2 => Self::Heading2,
            3 => Self::Heading3,
            4 => Self::Heading4,
            5 => Self::Heading5,
            _ => Self::Heading6,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Heading1 => "heading_1",
            Self::Heading2 => "heading_2",
            Self::Heading3 => "heading_3",
            Self::Heading4 => "heading_4",
            Self::Heading5 => "heading_5",
            Self::Heading6 => "heading_6",
            Self::Bold => "bold",
            Self::Italic => "italic",
            Self::Strikethrough => "strikethrough",
            Self::Highlight => "highlight",
            Self::InlineCode => "inline_code",
            Self::InlineMath => "inline_math",
            Self::MathBlock => "math_block",
            Self::CodeBlock => "code_block",
            Self::CodeFenceMarker => "code_fence_marker",
            Self::Wikilink => "wikilink",
            Self::WikilinkRaw => "wikilink_raw",
            Self::Embed => "embed",
            Self::EmbedRaw => "embed_raw",
            Self::Link => "link",
            Self::Tag => "tag",
            Self::SyntaxMarker => "syntax_marker",
            Self::ListMarker => "list_marker",
            Self::TaskCheckbox => "task_checkbox",
            Self::TaskDone => "task_done",
            Self::Blockquote => "blockquote",
            Self::CalloutHeader => "callout_header",
            Self::CalloutTitle => "callout_title",
            Self::TableHeader => "table_header",
            Self::TableDelimiter => "table_delimiter",
        }
    }
}

/// A styled UTF-8 byte range within `block.raw`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SpanRange {
    pub range: ByteRange,
    pub style: SpanStyle,
}

/// Classification of atomic display replacements (`El::replace_ranges` / Dart `OffsetMap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplacementKind {
    WikilinkAlias,
    EmbedImage,
    EmbedNote,
    TaskUnchecked,
    TaskChecked,
    Bullet,
}

/// An atomic display text replacement for a source UTF-8 byte range.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Replacement {
    pub range: ByteRange,
    pub display: String,
    pub kind: ReplacementKind,
}

/// Line-level background fill or left accent bar decoration (`El::line_fills`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LineFillKind {
    QuoteBar { depth: u8 },
    CalloutBar { callout_type: String },
    CodeBlock,
    MathBlock,
}

/// A line-level decoration applied to a UTF-8 byte range within `block.raw`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LineFill {
    pub range: ByteRange,
    pub kind: LineFillKind,
}

/// Clickable / hoverable link target kind (`El::link` / `on_link_hover`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    Wikilink,
    Embed,
    External,
    Tag,
}

impl LinkKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wikilink => "wikilink",
            Self::Embed => "embed",
            Self::External => "external",
            Self::Tag => "tag",
        }
    }
}

/// A clickable/hoverable link range within `block.raw`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LinkRange {
    pub range: ByteRange,
    pub target: String,
    pub kind: LinkKind,
}

/// Deterministic projection output for a single `BlockNode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockProjection {
    pub widget_kind: WidgetKind,
    pub active: bool,
    pub concealed: Vec<ByteRange>,
    pub replacements: Vec<Replacement>,
    pub spans: Vec<SpanRange>,
    pub strikes: Vec<ByteRange>,
    pub line_fills: Vec<LineFill>,
    pub links: Vec<LinkRange>,
}

impl BlockProjection {
    /// Verifies projection invariants against `block_raw`:
    /// - All byte offsets lie on valid UTF-8 char boundaries within `0..=block_raw.len()`.
    /// - All ranges are non-empty (`start < end`).
    /// - `concealed` and `replacements` are sorted ascending and strictly non-overlapping with
    ///   each other and among themselves.
    pub fn validate(&self, block_raw: &str) -> Result<(), String> {
        let len = block_raw.len();
        let check_range = |label: &str, r: ByteRange| -> Result<(), String> {
            if r.start >= r.end {
                return Err(format!("{label}: empty or inverted range {r:?}"));
            }
            if r.end > len {
                return Err(format!("{label}: range {r:?} exceeds block len {len}"));
            }
            if !block_raw.is_char_boundary(r.start) || !block_raw.is_char_boundary(r.end) {
                return Err(format!("{label}: range {r:?} splits UTF-8 char boundary"));
            }
            Ok(())
        };

        for &r in &self.concealed {
            check_range("concealed", r)?;
        }
        for rep in &self.replacements {
            check_range("replacement", rep.range)?;
        }
        for sp in &self.spans {
            check_range("span", sp.range)?;
        }
        for &st in &self.strikes {
            check_range("strike", st)?;
        }
        for lf in &self.line_fills {
            check_range("line_fill", lf.range)?;
        }
        for lk in &self.links {
            check_range("link", lk.range)?;
        }

        // Verify concealed & replacement ranges are mutually disjoint and sorted.
        let mut combined: Vec<(ByteRange, &'static str)> = Vec::new();
        for &r in &self.concealed {
            combined.push((r, "concealed"));
        }
        for rep in &self.replacements {
            combined.push((rep.range, "replacement"));
        }
        combined.sort_by_key(|(r, _)| (r.start, r.end));
        for pair in combined.windows(2) {
            let (a, la) = pair[0];
            let (b, lb) = pair[1];
            if a.overlaps_half_open(b) {
                return Err(format!(
                    "overlapping display edits: {la} {a:?} overlaps {lb} {b:?}"
                ));
            }
        }
        Ok(())
    }

    fn normalize(&mut self) {
        self.concealed.retain(|r| !r.is_empty());
        self.concealed.sort_by_key(|r| (r.start, r.end));
        self.concealed.dedup();

        self.replacements.retain(|r| !r.range.is_empty());
        self.replacements
            .sort_by_key(|r| (r.range.start, r.range.end));

        self.spans.retain(|s| !s.range.is_empty());
        self.spans
            .sort_by_key(|s| (s.range.start, s.range.end, s.style.as_str()));
        self.spans.dedup();

        self.strikes.retain(|r| !r.is_empty());
        self.strikes.sort_by_key(|r| (r.start, r.end));
        self.strikes.dedup();

        self.line_fills.retain(|lf| !lf.range.is_empty());
        self.line_fills.sort_by(|a, b| {
            (a.range.start, a.range.end)
                .cmp(&(b.range.start, b.range.end))
                .then_with(|| a.kind.cmp(&b.kind))
        });
        self.line_fills.dedup();

        self.links.retain(|lk| !lk.range.is_empty());
        self.links.sort_by(|a, b| {
            (a.range.start, a.range.end, a.kind.as_str())
                .cmp(&(b.range.start, b.range.end, b.kind.as_str()))
                .then_with(|| a.target.cmp(&b.target))
        });
        self.links.dedup();
    }
}

/// Pure Live Preview projection function.
///
/// `active_selection` is the normalized UTF-8 byte range of the active selection inside `block`
/// (or `None` when the cursor/selection does not intersect this block).
pub fn project_block(
    block: &BlockNode,
    active_selection: Option<ByteRange>,
    mode: ViewMode,
) -> BlockProjection {
    let raw_len = block.raw.len();
    let active = active_selection.is_some();
    let mut proj = BlockProjection {
        widget_kind: WidgetKind::Text,
        active,
        concealed: Vec::new(),
        replacements: Vec::new(),
        spans: Vec::new(),
        strikes: Vec::new(),
        line_fills: Vec::new(),
        links: Vec::new(),
    };

    match &block.kind {
        BlockKind::Paragraph => {
            proj.widget_kind = WidgetKind::Text;
            project_inline_nodes(&block.inline, active_selection, mode, &mut proj);
        }

        BlockKind::Heading {
            level,
            marker_range,
        } => {
            proj.widget_kind = WidgetKind::Text;
            let heading_style = SpanStyle::heading(*level);
            let content_range = ByteRange::new(marker_range.end, raw_len);
            let show_marker = match mode {
                ViewMode::Source => true,
                ViewMode::Reading => false,
                ViewMode::LivePreview => active,
            };
            if show_marker {
                if raw_len > 0 {
                    proj.spans.push(SpanRange {
                        range: ByteRange::new(0, raw_len),
                        style: heading_style,
                    });
                }
                if !marker_range.is_empty() {
                    proj.spans.push(SpanRange {
                        range: *marker_range,
                        style: SpanStyle::SyntaxMarker,
                    });
                }
            } else {
                if !marker_range.is_empty() {
                    proj.concealed.push(*marker_range);
                }
                if !content_range.is_empty() {
                    proj.spans.push(SpanRange {
                        range: content_range,
                        style: heading_style,
                    });
                }
            }
            project_inline_nodes(&block.inline, active_selection, mode, &mut proj);
        }

        BlockKind::ListItem {
            indent_bytes,
            marker,
            marker_range,
            prefix_range,
            task,
            ..
        } => {
            proj.widget_kind = WidgetKind::Text;
            let prefix_hot = ByteRange::new(*indent_bytes, prefix_range.end);
            let marker_expanded = match mode {
                ViewMode::Source => true,
                ViewMode::Reading => false,
                ViewMode::LivePreview => {
                    active_selection.is_some_and(|sel| sel.intersects_closed(prefix_hot))
                }
            };

            if let Some(task_meta) = task {
                if marker_expanded {
                    proj.spans.push(SpanRange {
                        range: task_meta.marker_and_checkbox_range,
                        style: SpanStyle::SyntaxMarker,
                    });
                } else {
                    let (display, kind) = if task_meta.checked {
                        ("☑", ReplacementKind::TaskChecked)
                    } else {
                        ("☐", ReplacementKind::TaskUnchecked)
                    };
                    proj.replacements.push(Replacement {
                        range: task_meta.marker_and_checkbox_range,
                        display: display.to_string(),
                        kind,
                    });
                    proj.spans.push(SpanRange {
                        range: task_meta.marker_and_checkbox_range,
                        style: SpanStyle::TaskCheckbox,
                    });
                }
                if task_meta.checked && prefix_range.end < raw_len {
                    proj.spans.push(SpanRange {
                        range: ByteRange::new(prefix_range.end, raw_len),
                        style: SpanStyle::TaskDone,
                    });
                }
            } else {
                match marker {
                    ListMarker::Unordered { .. } => {
                        if marker_expanded {
                            proj.spans.push(SpanRange {
                                range: *marker_range,
                                style: SpanStyle::SyntaxMarker,
                            });
                        } else {
                            proj.replacements.push(Replacement {
                                range: *marker_range,
                                display: "•".to_string(),
                                kind: ReplacementKind::Bullet,
                            });
                            proj.spans.push(SpanRange {
                                range: *marker_range,
                                style: SpanStyle::ListMarker,
                            });
                        }
                    }
                    ListMarker::Ordered { .. } => {
                        proj.spans.push(SpanRange {
                            range: *marker_range,
                            style: if marker_expanded {
                                SpanStyle::SyntaxMarker
                            } else {
                                SpanStyle::ListMarker
                            },
                        });
                    }
                }
            }

            project_inline_nodes(&block.inline, active_selection, mode, &mut proj);
        }

        BlockKind::Blockquote { lines } => {
            proj.widget_kind = WidgetKind::Text;
            for ql in lines {
                if mode != ViewMode::Source && !ql.line_range.is_empty() {
                    proj.line_fills.push(LineFill {
                        range: ql.line_range,
                        kind: LineFillKind::QuoteBar { depth: ql.depth },
                    });
                }
                let line_active = match mode {
                    ViewMode::Source => true,
                    ViewMode::Reading => false,
                    ViewMode::LivePreview => {
                        active_selection.is_some_and(|sel| sel.intersects_closed(ql.line_range))
                    }
                };
                if line_active {
                    if !ql.marker_range.is_empty() {
                        proj.spans.push(SpanRange {
                            range: ql.marker_range,
                            style: SpanStyle::SyntaxMarker,
                        });
                    }
                } else if !ql.marker_range.is_empty() {
                    proj.concealed.push(ql.marker_range);
                }
                if !ql.content_range.is_empty() {
                    proj.spans.push(SpanRange {
                        range: ql.content_range,
                        style: SpanStyle::Blockquote,
                    });
                }
            }
            project_inline_nodes(&block.inline, active_selection, mode, &mut proj);
        }

        BlockKind::Callout {
            callout_type,
            tag_range,
            header_prefix_range,
            title_range,
            header_line_range,
            lines,
            ..
        } => {
            proj.widget_kind = match mode {
                ViewMode::Source => WidgetKind::Text,
                ViewMode::LivePreview | ViewMode::Reading => WidgetKind::Callout,
            };
            if mode != ViewMode::Source && raw_len > 0 {
                proj.line_fills.push(LineFill {
                    range: ByteRange::new(0, raw_len),
                    kind: LineFillKind::CalloutBar {
                        callout_type: callout_type.clone(),
                    },
                });
            }

            // Line 0: Callout header (`> [!type]+/- title`)
            let header_active = match mode {
                ViewMode::Source => true,
                ViewMode::Reading => false,
                ViewMode::LivePreview => {
                    active_selection.is_some_and(|sel| sel.intersects_closed(*header_line_range))
                }
            };
            if let Some(first_line) = lines.first() {
                if header_active {
                    if !first_line.marker_range.is_empty() {
                        proj.spans.push(SpanRange {
                            range: first_line.marker_range,
                            style: SpanStyle::SyntaxMarker,
                        });
                    }
                    if !tag_range.is_empty() {
                        proj.spans.push(SpanRange {
                            range: *tag_range,
                            style: SpanStyle::CalloutHeader,
                        });
                    }
                } else if !header_prefix_range.is_empty() {
                    proj.concealed.push(*header_prefix_range);
                }
                if !title_range.is_empty() {
                    proj.spans.push(SpanRange {
                        range: *title_range,
                        style: SpanStyle::CalloutTitle,
                    });
                }
            }

            // Lines 1..N: Callout body lines
            for ql in lines.iter().skip(1) {
                let line_active = match mode {
                    ViewMode::Source => true,
                    ViewMode::Reading => false,
                    ViewMode::LivePreview => {
                        active_selection.is_some_and(|sel| sel.intersects_closed(ql.line_range))
                    }
                };
                if line_active {
                    if !ql.marker_range.is_empty() {
                        proj.spans.push(SpanRange {
                            range: ql.marker_range,
                            style: SpanStyle::SyntaxMarker,
                        });
                    }
                } else if !ql.marker_range.is_empty() {
                    proj.concealed.push(ql.marker_range);
                }
            }

            project_inline_nodes(&block.inline, active_selection, mode, &mut proj);
        }

        BlockKind::CodeFence {
            closed,
            opening_line_range,
            closing_line_range,
            ..
        } => {
            proj.widget_kind = WidgetKind::Text;
            if mode != ViewMode::Source && raw_len > 0 {
                proj.line_fills.push(LineFill {
                    range: ByteRange::new(0, raw_len),
                    kind: LineFillKind::CodeBlock,
                });
            }
            let show_fences = match mode {
                ViewMode::Source => true,
                ViewMode::Reading => false,
                ViewMode::LivePreview => active || !closed,
            };
            project_fenced_block_ranges(
                raw_len,
                *opening_line_range,
                *closing_line_range,
                show_fences,
                SpanStyle::CodeFenceMarker,
                SpanStyle::CodeBlock,
                &mut proj,
            );
        }

        BlockKind::MermaidBlock {
            closed,
            opening_line_range,
            closing_line_range,
            ..
        } => {
            let show_source = match mode {
                ViewMode::Source => true,
                ViewMode::Reading => false,
                ViewMode::LivePreview => active || !closed,
            };
            proj.widget_kind = if show_source {
                WidgetKind::Text
            } else {
                WidgetKind::MermaidBlock
            };
            if mode != ViewMode::Source && raw_len > 0 {
                proj.line_fills.push(LineFill {
                    range: ByteRange::new(0, raw_len),
                    kind: LineFillKind::CodeBlock,
                });
            }
            project_fenced_block_ranges(
                raw_len,
                *opening_line_range,
                *closing_line_range,
                show_source,
                SpanStyle::CodeFenceMarker,
                SpanStyle::CodeBlock,
                &mut proj,
            );
        }

        BlockKind::MathBlock {
            closed,
            single_line,
            opening_range,
            closing_range,
            content_range,
        } => {
            let show_source = match mode {
                ViewMode::Source => true,
                ViewMode::Reading => false,
                ViewMode::LivePreview => active || !closed,
            };
            proj.widget_kind = if show_source {
                WidgetKind::Text
            } else {
                WidgetKind::MathBlock
            };
            if mode != ViewMode::Source && raw_len > 0 {
                proj.line_fills.push(LineFill {
                    range: ByteRange::new(0, raw_len),
                    kind: LineFillKind::MathBlock,
                });
            }
            if show_source {
                if !opening_range.is_empty() {
                    proj.spans.push(SpanRange {
                        range: *opening_range,
                        style: SpanStyle::SyntaxMarker,
                    });
                }
                if !content_range.is_empty() {
                    proj.spans.push(SpanRange {
                        range: *content_range,
                        style: SpanStyle::MathBlock,
                    });
                }
                if let Some(close) = closing_range
                    && !close.is_empty()
                {
                    proj.spans.push(SpanRange {
                        range: *close,
                        style: SpanStyle::SyntaxMarker,
                    });
                }
            } else if *single_line {
                if !opening_range.is_empty() {
                    proj.concealed.push(*opening_range);
                }
                if !content_range.is_empty() {
                    proj.spans.push(SpanRange {
                        range: *content_range,
                        style: SpanStyle::MathBlock,
                    });
                }
                if let Some(close) = closing_range
                    && !close.is_empty()
                {
                    proj.concealed.push(*close);
                }
            } else {
                project_fenced_block_ranges(
                    raw_len,
                    *opening_range,
                    *closing_range,
                    false,
                    SpanStyle::SyntaxMarker,
                    SpanStyle::MathBlock,
                    &mut proj,
                );
            }
        }

        BlockKind::Table { table } => {
            proj.widget_kind = match mode {
                ViewMode::Source => WidgetKind::Text,
                ViewMode::LivePreview | ViewMode::Reading => WidgetKind::Table,
            };
            for cell in &table.header {
                if !cell.raw_range.is_empty() {
                    proj.spans.push(SpanRange {
                        range: cell.raw_range,
                        style: SpanStyle::TableHeader,
                    });
                }
                project_inline_nodes(&cell.inline, active_selection, mode, &mut proj);
            }
            if !table.delimiter_line_range.is_empty() {
                proj.spans.push(SpanRange {
                    range: table.delimiter_line_range,
                    style: SpanStyle::TableDelimiter,
                });
            }
            for row in &table.rows {
                for cell in row {
                    project_inline_nodes(&cell.inline, active_selection, mode, &mut proj);
                }
            }
        }

        BlockKind::EmbedBlock {
            target,
            embed_kind,
            raw_range,
            open_range,
            target_range,
            pipe_range,
            alias_range,
            close_range,
            ..
        } => {
            let show_source = match mode {
                ViewMode::Source => true,
                ViewMode::Reading => false,
                ViewMode::LivePreview => active,
            };
            proj.widget_kind = if show_source {
                WidgetKind::Text
            } else {
                match embed_kind {
                    EmbedKind::Image => WidgetKind::EmbedImage,
                    EmbedKind::Note => WidgetKind::EmbedNote,
                }
            };
            if show_source {
                proj.spans.push(SpanRange {
                    range: *open_range,
                    style: SpanStyle::SyntaxMarker,
                });
                if !target_range.is_empty() {
                    proj.spans.push(SpanRange {
                        range: *target_range,
                        style: SpanStyle::EmbedRaw,
                    });
                }
                if let Some(pr) = pipe_range {
                    proj.spans.push(SpanRange {
                        range: *pr,
                        style: SpanStyle::SyntaxMarker,
                    });
                }
                if let Some(ar) = alias_range
                    && !ar.is_empty()
                {
                    proj.spans.push(SpanRange {
                        range: *ar,
                        style: SpanStyle::Embed,
                    });
                }
                proj.spans.push(SpanRange {
                    range: *close_range,
                    style: SpanStyle::SyntaxMarker,
                });
            } else {
                proj.spans.push(SpanRange {
                    range: *raw_range,
                    style: SpanStyle::Embed,
                });
            }
            proj.links.push(LinkRange {
                range: *raw_range,
                target: target.clone(),
                kind: LinkKind::Embed,
            });
        }

        BlockKind::ThematicBreak => {
            proj.widget_kind = match mode {
                ViewMode::Source => WidgetKind::Text,
                ViewMode::Reading => WidgetKind::ThematicBreak,
                ViewMode::LivePreview => {
                    if active {
                        WidgetKind::Text
                    } else {
                        WidgetKind::ThematicBreak
                    }
                }
            };
            if raw_len > 0 {
                proj.spans.push(SpanRange {
                    range: ByteRange::new(0, raw_len),
                    style: SpanStyle::SyntaxMarker,
                });
            }
        }
    }

    // IDs are metadata. Uncover them when editing the block, just like
    // other Markdown syntax. The ranges must remain disjoint from any
    // list or quote marker at the start of an otherwise empty paragraph.
    if (mode == ViewMode::Reading || (mode == ViewMode::LivePreview && !active))
        && matches!(
            block.kind,
            BlockKind::Paragraph
                | BlockKind::Heading { .. }
                | BlockKind::ListItem { .. }
                | BlockKind::Blockquote { .. }
        )
        && let Some((body, _)) = crate::parser::split_trailing_block_id(&block.raw)
        && !body.is_empty()
        && proj.concealed.iter().all(|r| r.end <= body.len())
        && proj.replacements.iter().all(|r| r.range.end <= body.len())
    {
        proj.concealed.push(ByteRange::new(body.len(), raw_len));
    }

    proj.normalize();
    proj
}

fn project_fenced_block_ranges(
    raw_len: usize,
    opening_line_range: ByteRange,
    closing_line_range: Option<ByteRange>,
    show_fences: bool,
    marker_style: SpanStyle,
    body_style: SpanStyle,
    proj: &mut BlockProjection,
) {
    let body_start = if opening_line_range.end < raw_len {
        opening_line_range.end + 1
    } else {
        raw_len
    };
    let body_end = match closing_line_range {
        Some(close) => close.start.saturating_sub(1),
        None => raw_len,
    };

    if show_fences {
        if !opening_line_range.is_empty() {
            proj.spans.push(SpanRange {
                range: opening_line_range,
                style: marker_style,
            });
        }
        if body_start < body_end {
            proj.spans.push(SpanRange {
                range: ByteRange::new(body_start, body_end),
                style: body_style,
            });
        }
        if let Some(close) = closing_line_range
            && !close.is_empty()
        {
            proj.spans.push(SpanRange {
                range: close,
                style: marker_style,
            });
        }
    } else {
        if let Some(close) = closing_line_range {
            if body_start <= body_end {
                // Non-empty body: conceal opening fence + '\n' and '\n' + closing fence.
                if body_start > 0 {
                    proj.concealed.push(ByteRange::new(0, body_start));
                }
                if body_start < body_end {
                    proj.spans.push(SpanRange {
                        range: ByteRange::new(body_start, body_end),
                        style: body_style,
                    });
                }
                if body_end < close.end {
                    proj.concealed.push(ByteRange::new(body_end, close.end));
                }
            } else {
                // Empty body (` ```lang\n``` `): conceal opening and closing lines separately.
                if !opening_line_range.is_empty() {
                    proj.concealed.push(opening_line_range);
                }
                if !close.is_empty() {
                    proj.concealed.push(close);
                }
            }
        } else {
            // Unclosed block in Reading mode: conceal opening line (+ '\n' if body exists).
            if body_start < raw_len {
                proj.concealed.push(ByteRange::new(0, body_start));
                proj.spans.push(SpanRange {
                    range: ByteRange::new(body_start, raw_len),
                    style: body_style,
                });
            } else if !opening_line_range.is_empty() {
                proj.concealed.push(opening_line_range);
            }
        }
    }
}

fn node_is_expanded(
    node_range: ByteRange,
    active_selection: Option<ByteRange>,
    mode: ViewMode,
) -> bool {
    match mode {
        ViewMode::Source => true,
        ViewMode::Reading => false,
        ViewMode::LivePreview => {
            active_selection.is_some_and(|sel| sel.intersects_closed(node_range))
        }
    }
}

fn project_inline_nodes(
    nodes: &[InlineNode],
    active_selection: Option<ByteRange>,
    mode: ViewMode,
    proj: &mut BlockProjection,
) {
    for node in nodes {
        project_inline_node(node, active_selection, mode, proj);
    }
}

fn project_inline_node(
    node: &InlineNode,
    active_selection: Option<ByteRange>,
    mode: ViewMode,
    proj: &mut BlockProjection,
) {
    match node {
        InlineNode::Bold {
            range,
            open_range,
            content_range,
            close_range,
            children,
        } => {
            let expanded = node_is_expanded(*range, active_selection, mode);
            if expanded {
                proj.spans.push(SpanRange {
                    range: *open_range,
                    style: SpanStyle::SyntaxMarker,
                });
                proj.spans.push(SpanRange {
                    range: *close_range,
                    style: SpanStyle::SyntaxMarker,
                });
            } else {
                proj.concealed.push(*open_range);
                proj.concealed.push(*close_range);
            }
            if !content_range.is_empty() {
                proj.spans.push(SpanRange {
                    range: *content_range,
                    style: SpanStyle::Bold,
                });
            }
            project_inline_nodes(children, active_selection, mode, proj);
        }

        InlineNode::Italic {
            range,
            open_range,
            content_range,
            close_range,
            children,
            ..
        } => {
            let expanded = node_is_expanded(*range, active_selection, mode);
            if expanded {
                proj.spans.push(SpanRange {
                    range: *open_range,
                    style: SpanStyle::SyntaxMarker,
                });
                proj.spans.push(SpanRange {
                    range: *close_range,
                    style: SpanStyle::SyntaxMarker,
                });
            } else {
                proj.concealed.push(*open_range);
                proj.concealed.push(*close_range);
            }
            if !content_range.is_empty() {
                proj.spans.push(SpanRange {
                    range: *content_range,
                    style: SpanStyle::Italic,
                });
            }
            project_inline_nodes(children, active_selection, mode, proj);
        }

        InlineNode::Strikethrough {
            range,
            open_range,
            content_range,
            close_range,
            children,
        } => {
            let expanded = node_is_expanded(*range, active_selection, mode);
            if expanded {
                proj.spans.push(SpanRange {
                    range: *open_range,
                    style: SpanStyle::SyntaxMarker,
                });
                proj.spans.push(SpanRange {
                    range: *close_range,
                    style: SpanStyle::SyntaxMarker,
                });
            } else {
                proj.concealed.push(*open_range);
                proj.concealed.push(*close_range);
            }
            if !content_range.is_empty() {
                proj.spans.push(SpanRange {
                    range: *content_range,
                    style: SpanStyle::Strikethrough,
                });
                proj.strikes.push(*content_range);
            }
            project_inline_nodes(children, active_selection, mode, proj);
        }

        InlineNode::Highlight {
            range,
            open_range,
            content_range,
            close_range,
            children,
        } => {
            let expanded = node_is_expanded(*range, active_selection, mode);
            if expanded {
                proj.spans.push(SpanRange {
                    range: *open_range,
                    style: SpanStyle::SyntaxMarker,
                });
                proj.spans.push(SpanRange {
                    range: *close_range,
                    style: SpanStyle::SyntaxMarker,
                });
            } else {
                proj.concealed.push(*open_range);
                proj.concealed.push(*close_range);
            }
            if !content_range.is_empty() {
                proj.spans.push(SpanRange {
                    range: *content_range,
                    style: SpanStyle::Highlight,
                });
            }
            project_inline_nodes(children, active_selection, mode, proj);
        }

        InlineNode::InlineCode {
            range,
            open_range,
            content_range,
            close_range,
        } => {
            let expanded = node_is_expanded(*range, active_selection, mode);
            if expanded {
                proj.spans.push(SpanRange {
                    range: *open_range,
                    style: SpanStyle::SyntaxMarker,
                });
                proj.spans.push(SpanRange {
                    range: *close_range,
                    style: SpanStyle::SyntaxMarker,
                });
            } else {
                proj.concealed.push(*open_range);
                proj.concealed.push(*close_range);
            }
            if !content_range.is_empty() {
                proj.spans.push(SpanRange {
                    range: *content_range,
                    style: SpanStyle::InlineCode,
                });
            }
        }

        InlineNode::InlineMath {
            range,
            open_range,
            content_range,
            close_range,
        } => {
            let expanded = node_is_expanded(*range, active_selection, mode);
            if expanded {
                proj.spans.push(SpanRange {
                    range: *open_range,
                    style: SpanStyle::SyntaxMarker,
                });
                proj.spans.push(SpanRange {
                    range: *close_range,
                    style: SpanStyle::SyntaxMarker,
                });
            } else {
                proj.concealed.push(*open_range);
                proj.concealed.push(*close_range);
            }
            if !content_range.is_empty() {
                proj.spans.push(SpanRange {
                    range: *content_range,
                    style: SpanStyle::InlineMath,
                });
            }
        }

        InlineNode::Wikilink {
            range,
            open_range,
            target_range,
            pipe_range,
            alias_range,
            close_range,
            target,
            alias,
            ..
        } => {
            let expanded = node_is_expanded(*range, active_selection, mode);
            if expanded {
                proj.spans.push(SpanRange {
                    range: *open_range,
                    style: SpanStyle::SyntaxMarker,
                });
                if !target_range.is_empty() {
                    proj.spans.push(SpanRange {
                        range: *target_range,
                        style: SpanStyle::WikilinkRaw,
                    });
                }
                if let Some(pr) = pipe_range {
                    proj.spans.push(SpanRange {
                        range: *pr,
                        style: SpanStyle::SyntaxMarker,
                    });
                }
                if let Some(ar) = alias_range
                    && !ar.is_empty()
                {
                    proj.spans.push(SpanRange {
                        range: *ar,
                        style: SpanStyle::Wikilink,
                    });
                }
                proj.spans.push(SpanRange {
                    range: *close_range,
                    style: SpanStyle::SyntaxMarker,
                });
                proj.links.push(LinkRange {
                    range: *range,
                    target: target.clone(),
                    kind: LinkKind::Wikilink,
                });
            } else if let Some(alias_text) = alias {
                // Aliased wikilink collapses via atomic replacement `[[target|alias]]` -> `alias`.
                proj.replacements.push(Replacement {
                    range: *range,
                    display: alias_text.clone(),
                    kind: ReplacementKind::WikilinkAlias,
                });
                proj.spans.push(SpanRange {
                    range: *range,
                    style: SpanStyle::Wikilink,
                });
                proj.links.push(LinkRange {
                    range: *range,
                    target: target.clone(),
                    kind: LinkKind::Wikilink,
                });
            } else {
                // Non-aliased wikilink conceals `[[` and `]]` so target stays directly editable.
                proj.concealed.push(*open_range);
                proj.concealed.push(*close_range);
                if !target_range.is_empty() {
                    proj.spans.push(SpanRange {
                        range: *target_range,
                        style: SpanStyle::Wikilink,
                    });
                    proj.links.push(LinkRange {
                        range: *target_range,
                        target: target.clone(),
                        kind: LinkKind::Wikilink,
                    });
                }
            }
        }

        InlineNode::Embed {
            range,
            open_range,
            target_range,
            pipe_range,
            alias_range,
            close_range,
            target,
            alias,
            embed_kind,
            ..
        } => {
            let expanded = node_is_expanded(*range, active_selection, mode);
            if expanded {
                proj.spans.push(SpanRange {
                    range: *open_range,
                    style: SpanStyle::SyntaxMarker,
                });
                if !target_range.is_empty() {
                    proj.spans.push(SpanRange {
                        range: *target_range,
                        style: SpanStyle::EmbedRaw,
                    });
                }
                if let Some(pr) = pipe_range {
                    proj.spans.push(SpanRange {
                        range: *pr,
                        style: SpanStyle::SyntaxMarker,
                    });
                }
                if let Some(ar) = alias_range
                    && !ar.is_empty()
                {
                    proj.spans.push(SpanRange {
                        range: *ar,
                        style: SpanStyle::Embed,
                    });
                }
                proj.spans.push(SpanRange {
                    range: *close_range,
                    style: SpanStyle::SyntaxMarker,
                });
                proj.links.push(LinkRange {
                    range: *range,
                    target: target.clone(),
                    kind: LinkKind::Embed,
                });
            } else {
                let display = alias.clone().unwrap_or_else(|| target.clone());
                let kind = match embed_kind {
                    EmbedKind::Image => ReplacementKind::EmbedImage,
                    EmbedKind::Note => ReplacementKind::EmbedNote,
                };
                proj.replacements.push(Replacement {
                    range: *range,
                    display,
                    kind,
                });
                proj.spans.push(SpanRange {
                    range: *range,
                    style: SpanStyle::Embed,
                });
                proj.links.push(LinkRange {
                    range: *range,
                    target: target.clone(),
                    kind: LinkKind::Embed,
                });
            }
        }

        InlineNode::Link {
            range,
            open_range,
            label_range,
            close_range,
            url,
            children,
        } => {
            let expanded = node_is_expanded(*range, active_selection, mode);
            if expanded {
                proj.spans.push(SpanRange {
                    range: *open_range,
                    style: SpanStyle::SyntaxMarker,
                });
                proj.spans.push(SpanRange {
                    range: *close_range,
                    style: SpanStyle::SyntaxMarker,
                });
                proj.links.push(LinkRange {
                    range: *range,
                    target: url.clone(),
                    kind: LinkKind::External,
                });
            } else {
                proj.concealed.push(*open_range);
                proj.concealed.push(*close_range);
                proj.links.push(LinkRange {
                    range: *label_range,
                    target: url.clone(),
                    kind: LinkKind::External,
                });
            }
            if !label_range.is_empty() {
                proj.spans.push(SpanRange {
                    range: *label_range,
                    style: SpanStyle::Link,
                });
            }
            project_inline_nodes(children, active_selection, mode, proj);
        }

        InlineNode::AutoLink { range, url } => {
            proj.spans.push(SpanRange {
                range: *range,
                style: SpanStyle::Link,
            });
            proj.links.push(LinkRange {
                range: *range,
                target: url.clone(),
                kind: LinkKind::External,
            });
        }

        InlineNode::Tag { range, name } => {
            proj.spans.push(SpanRange {
                range: *range,
                style: SpanStyle::Tag,
            });
            proj.links.push(LinkRange {
                range: *range,
                target: name.clone(),
                kind: LinkKind::Tag,
            });
        }

        InlineNode::EscapedChar { range, .. } => {
            let expanded = node_is_expanded(*range, active_selection, mode);
            let backslash_range = ByteRange::new(range.start, range.start + 1);
            if expanded {
                proj.spans.push(SpanRange {
                    range: backslash_range,
                    style: SpanStyle::SyntaxMarker,
                });
            } else {
                proj.concealed.push(backslash_range);
            }
        }
    }
}
