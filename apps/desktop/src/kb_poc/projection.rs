//! Adapts `pigcode_kb::BlockProjection` into Rune native text primitives:
//! `El::spans`, `El::conceal`, `El::replace_ranges`, `El::line_fills`, `El::strikes`, `El::link`,
//! plus syntax-highlighted spans for `CodeFence` blocks and `DisplayMapper` for single-frame
//! inactive-block click hit-testing.

use std::ops::Range;

use pigcode_kb::{
    BlockKind, BlockNode, BlockProjection, LineFillKind, LinkKind, ReplacementKind, SpanStyle,
    ViewMode,
};
use rune::{Color, LineFill, Link, Span, TextStyle};
use rune_kit::syntax::highlight as syntax_highlight;

use crate::kb_poc::display_map::DisplayMapper;
use crate::kb_poc::style::KbTheme;
use crate::ui::theme::PigcodeTheme;

/// Native interactive checkbox metadata extracted when a task list item's `- [ ] ` / `- [x] `
/// prefix is collapsed in `LivePreview` or `Reading` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskCheckboxDecor {
    pub checked: bool,
    pub depth: u8,
}

/// Complete Rune rendering decorations for a single `BlockNode`.
#[derive(Debug, Clone)]
pub struct RuneBlockDecorations {
    pub base_style: TextStyle,
    pub base_color: Color,
    pub spans: Vec<Span>,
    pub concealed: Vec<Range<usize>>,
    pub replacements: Vec<(Range<usize>, String)>,
    pub strikes: Vec<(usize, usize, Option<Color>)>,
    pub line_fills: Vec<LineFill>,
    pub links: Vec<Link>,
    pub task_checkbox: Option<TaskCheckboxDecor>,
    pub display_mapper: DisplayMapper,
}

/// Converts a `pigcode_kb::BlockProjection` into Rune native decorations.
#[must_use]
pub fn to_rune_decorations(
    block: &BlockNode,
    proj: &BlockProjection,
    mode: ViewMode,
    t: &KbTheme,
    pt: &PigcodeTheme,
) -> RuneBlockDecorations {
    let (base_style, base_color) = block_base_typography(block, mode, t);

    let mut concealed: Vec<Range<usize>> = proj
        .concealed
        .iter()
        .map(|r| r.start..r.end)
        .collect();

    let mut replacements: Vec<(Range<usize>, String)> = Vec::with_capacity(proj.replacements.len());
    let mut task_checkbox: Option<TaskCheckboxDecor> = None;

    // If this is a task list item with a collapsed checkbox replacement, promote it to a
    // clickable native checkbox widget in the row gutter and conceal the leading `- [ ] ` / `- [x] `
    // prefix from the text element so there is no duplicate glyph.
    let task_prefix_to_conceal = match (&block.kind, mode) {
        (
            BlockKind::ListItem {
                depth,
                prefix_range,
                task: Some(task_meta),
                ..
            },
            ViewMode::LivePreview | ViewMode::Reading,
        ) => {
            let has_collapsed_task = proj.replacements.iter().any(|r| {
                matches!(
                    r.kind,
                    ReplacementKind::TaskChecked | ReplacementKind::TaskUnchecked
                )
            });
            if has_collapsed_task {
                task_checkbox = Some(TaskCheckboxDecor {
                    checked: task_meta.checked,
                    depth: *depth,
                });
                Some(0..prefix_range.end)
            } else {
                None
            }
        }
        _ => None,
    };

    if let Some(prefix_r) = &task_prefix_to_conceal {
        concealed.push(prefix_r.clone());
    }

    for rep in &proj.replacements {
        if task_prefix_to_conceal.is_some()
            && matches!(
                rep.kind,
                ReplacementKind::TaskChecked | ReplacementKind::TaskUnchecked
            )
        {
            continue;
        }
        replacements.push((rep.range.start..rep.range.end, rep.display.clone()));
    }

    // Order spans broadest-first so narrower inline styles & dimmed syntax markers always win.
    let mut ordered_spans: Vec<&pigcode_kb::SpanRange> = proj.spans.iter().collect();
    ordered_spans.sort_by_key(|s| span_layer_priority(s.style));

    let mut spans: Vec<Span> = Vec::with_capacity(ordered_spans.len() + 8);
    for sr in ordered_spans {
        if let Some(span) = map_span_style(sr.range.start, sr.range.end, sr.style, mode, t) {
            spans.push(span);
        }
    }

    // Layer 13-token syntax highlighting inside fenced code blocks (preserving fence markers).
    if let BlockKind::CodeFence {
        language,
        opening_line_range,
        closing_line_range,
        ..
    } = &block.kind
        && !language.is_empty()
    {
        let body_start = (opening_line_range.end + 1).min(block.raw.len());
        let body_end = closing_line_range
            .map_or(block.raw.len(), |r| r.start)
            .min(block.raw.len());
        if body_start < body_end
            && block.raw.is_char_boundary(body_start)
            && block.raw.is_char_boundary(body_end)
        {
            let code_body = &block.raw[body_start..body_end];
            let highlights = syntax_highlight(Some(language), code_body);
            if !highlights.is_empty() {
                let syntax_theme = pt.syntax_theme();
                spans.extend(syntax_theme.spans(&highlights, body_start));
            }
        }
    }

    let strikes: Vec<(usize, usize, Option<Color>)> = proj
        .strikes
        .iter()
        .map(|r| (r.start, r.end, Some(t.text_muted)))
        .collect();

    let line_fills: Vec<LineFill> = proj
        .line_fills
        .iter()
        .map(|lf| map_line_fill(lf.range.start, lf.range.end, &lf.kind, t))
        .collect();

    let links: Vec<Link> = proj
        .links
        .iter()
        .filter(|lk| lk.range.start < lk.range.end)
        .map(|lk| {
            let mut link = Link::new(lk.range.start..lk.range.end, lk.target.clone());
            if lk.kind == LinkKind::External {
                link = link.href(lk.target.clone());
            }
            link
        })
        .collect();

    let display_mapper = DisplayMapper::build(&block.raw, &concealed, &replacements);

    RuneBlockDecorations {
        base_style,
        base_color,
        spans,
        concealed,
        replacements,
        strikes,
        line_fills,
        links,
        task_checkbox,
        display_mapper,
    }
}

fn block_base_typography(block: &BlockNode, mode: ViewMode, t: &KbTheme) -> (TextStyle, Color) {
    if mode == ViewMode::Source {
        return (t.ty_source, t.text_body);
    }
    match &block.kind {
        BlockKind::Heading { level, .. } => (t.heading_style(*level), t.text_primary),
        BlockKind::CodeFence { .. } | BlockKind::MermaidBlock { .. } | BlockKind::MathBlock { .. } => {
            (t.ty_code, t.text_primary)
        }
        BlockKind::Blockquote { .. } => (t.ty_body, t.quote_fg),
        _ => (t.ty_body, t.text_body),
    }
}

const fn span_layer_priority(style: SpanStyle) -> u8 {
    match style {
        SpanStyle::Heading1
        | SpanStyle::Heading2
        | SpanStyle::Heading3
        | SpanStyle::Heading4
        | SpanStyle::Heading5
        | SpanStyle::Heading6
        | SpanStyle::Blockquote
        | SpanStyle::CodeBlock
        | SpanStyle::MathBlock
        | SpanStyle::TaskDone => 0,
        SpanStyle::Bold
        | SpanStyle::Italic
        | SpanStyle::Strikethrough
        | SpanStyle::Highlight
        | SpanStyle::CalloutTitle
        | SpanStyle::TableHeader => 1,
        SpanStyle::Wikilink
        | SpanStyle::WikilinkRaw
        | SpanStyle::Embed
        | SpanStyle::EmbedRaw
        | SpanStyle::Link
        | SpanStyle::Tag
        | SpanStyle::InlineCode
        | SpanStyle::InlineMath => 2,
        SpanStyle::ListMarker
        | SpanStyle::TaskCheckbox
        | SpanStyle::CalloutHeader
        | SpanStyle::CodeFenceMarker
        | SpanStyle::TableDelimiter
        | SpanStyle::SyntaxMarker => 3,
    }
}

fn map_span_style(
    start: usize,
    end: usize,
    style: SpanStyle,
    mode: ViewMode,
    t: &KbTheme,
) -> Option<Span> {
    if start >= end {
        return None;
    }
    let s = Span::new(start, end);
    let mapped = match style {
        SpanStyle::Heading1 => {
            if mode == ViewMode::Source {
                s.weight(650.0).color(t.text_primary)
            } else {
                s.size(24.0).weight(650.0).color(t.text_primary)
            }
        }
        SpanStyle::Heading2 => {
            if mode == ViewMode::Source {
                s.weight(620.0).color(t.text_primary)
            } else {
                s.size(19.5).weight(620.0).color(t.text_primary)
            }
        }
        SpanStyle::Heading3 => {
            if mode == ViewMode::Source {
                s.weight(600.0).color(t.text_primary)
            } else {
                s.size(16.5).weight(600.0).color(t.text_primary)
            }
        }
        SpanStyle::Heading4 => s.size(15.0).weight(580.0).color(t.text_primary),
        SpanStyle::Heading5 => s.size(14.5).weight(560.0).color(t.text_primary),
        SpanStyle::Heading6 => s.size(14.0).weight(540.0).color(t.text_secondary),
        SpanStyle::Bold => s.weight(650.0).color(t.text_primary),
        SpanStyle::Italic => s.italic(),
        SpanStyle::Strikethrough => s.color(t.text_muted),
        SpanStyle::Highlight => s.bg(t.highlight_bg, 2.0).color(t.text_primary),
        SpanStyle::InlineCode => s
            .mono()
            .weight(530.0)
            .color(t.inline_code_fg)
            .bg(t.inline_code_bg, 3.0),
        SpanStyle::InlineMath | SpanStyle::MathBlock => {
            s.mono().color(t.text_primary).bg(t.inline_code_bg, 2.5)
        }
        SpanStyle::CodeBlock => s.mono().color(t.text_primary),
        SpanStyle::CodeFenceMarker | SpanStyle::SyntaxMarker | SpanStyle::TableDelimiter => {
            s.color(t.syntax_marker)
        }
        SpanStyle::Wikilink => s
            .weight(520.0)
            .color(t.wikilink_fg)
            .underline(t.wikilink_underline),
        SpanStyle::WikilinkRaw | SpanStyle::EmbedRaw => s.color(t.wikilink_fg),
        SpanStyle::Embed => s
            .weight(520.0)
            .color(t.wikilink_fg)
            .bg(t.surface_subtle, 2.0),
        SpanStyle::Link => s
            .color(t.external_link_fg)
            .underline(t.external_link_fg.alpha(0.55)),
        SpanStyle::Tag => s.weight(500.0).color(t.tag_fg).bg(t.tag_bg, 3.5),
        SpanStyle::ListMarker | SpanStyle::TaskCheckbox => s.color(t.text_secondary),
        SpanStyle::TaskDone => s.color(t.text_muted),
        SpanStyle::Blockquote => s.color(t.quote_fg),
        SpanStyle::CalloutHeader => s.weight(600.0).color(t.text_secondary),
        SpanStyle::CalloutTitle | SpanStyle::TableHeader => s.weight(600.0).color(t.text_primary),
    };
    Some(mapped)
}

fn map_line_fill(start: usize, end: usize, kind: &LineFillKind, t: &KbTheme) -> LineFill {
    match kind {
        LineFillKind::QuoteBar { .. } => {
            LineFill::new(start, end)
                .bg(t.surface_subtle.alpha(0.32))
                .radius(4.0)
        }
        LineFillKind::CalloutBar { callout_type } => {
            let (bar, bg, _) = t.callout_colors(callout_type);
            LineFill::new(start, end)
                .left_bar(3.0, bar)
                .bg(bg)
                .radius(6.0)
        }
        LineFillKind::CodeBlock | LineFillKind::MathBlock => {
            LineFill::new(start, end).bg(t.code_bg).radius(6.0)
        }
    }
}
