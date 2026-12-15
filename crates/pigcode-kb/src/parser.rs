//! Incremental normalized Markdown block and inline parser for Pigcode Knowledge Base.
//!
//! All byte ranges produced by this parser are UTF-8 byte offsets relative to the owning
//! block's `raw` string, guaranteed to lie on valid UTF-8 character boundaries.

use crate::model::{
    BlockKind, ByteRange, CalloutFold, ColumnAlign, EmbedKind, Frontmatter, GfmTable, InlineNode,
    ListMarker, QuoteLineMeta, TableCell, TaskMeta,
};

/// Split an explicit trailing Markdown block identifier from its body.
/// The result borrows the source, leaving the authored Markdown unchanged.
#[must_use]
pub fn split_trailing_block_id(s: &str) -> Option<(&str, &str)> {
    let trimmed = s.trim_end();
    let idx = trimmed.rfind(" ^")?;
    let id = &trimmed[idx + 2..];
    if !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        Some((trimmed[..idx].trim_end(), id))
    } else {
        None
    }
}

/// Result of extracting top-of-file YAML frontmatter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedFrontmatter {
    pub frontmatter: Frontmatter,
    /// Exact newline/blank-line separator between `frontmatter.raw` and the first body block.
    pub separator: String,
    /// Byte offset in the original Markdown string where body blocks begin.
    pub body_start: usize,
}

/// Intermediate parsed block before `BlockId` and `revision` assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedBlock {
    pub kind: BlockKind,
    pub raw: String,
    pub inline: Vec<InlineNode>,
}

/// Image file extensions recognized for `EmbedKind::Image`.
const IMAGE_EXTENSIONS: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".avif", ".bmp", ".ico",
];

const MAX_INLINE_DEPTH: usize = 8;

/// Splits `text` on `'\n'`, returning `(start, end)` UTF-8 byte ranges for every line
/// (excluding the `'\n'` byte itself). Always returns at least 1 line.
pub(crate) fn split_lines_with_ranges(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            lines.push((start, idx));
            start = idx + 1;
        }
    }
    lines.push((start, bytes.len()));
    lines
}

#[inline]
fn strip_cr(s: &str) -> &str {
    s.strip_suffix('\r').unwrap_or(s)
}

#[inline]
fn is_frontmatter_open(line: &str) -> bool {
    let s = strip_cr(line);
    s.starts_with("---") && s[3..].bytes().all(|b| b == b' ' || b == b'\t')
}

#[inline]
fn is_frontmatter_close(line: &str) -> bool {
    let s = strip_cr(line);
    (s.starts_with("---") || s.starts_with("..."))
        && s[3..].bytes().all(|b| b == b' ' || b == b'\t')
}

/// Extracts isolated YAML frontmatter if the document starts with a closed `---` block.
pub fn extract_frontmatter(markdown: &str) -> Option<ExtractedFrontmatter> {
    // Also called on every save acknowledgement. A body can contain
    // thousands of paragraphs and is irrelevant to the header scan.
    let mut lines = markdown.split('\n');
    let first = lines.next()?;
    if !is_frontmatter_open(first) {
        return None;
    }
    let start = first.len() + 1;
    let mut close = start;
    let mut line_count = 1;
    let closing = lines.find(|line| {
        line_count += 1;
        if is_frontmatter_close(line) {
            true
        } else {
            close += line.len() + 1;
            false
        }
    })?;
    let raw_end = close + closing.len();
    let raw = markdown[..raw_end].to_owned();
    let yaml = markdown[start..close]
        .strip_suffix('\n')
        .unwrap_or_default()
        .to_owned();

    // Consume only the single newline terminating the closing fence so incremental body edits
    // never alter frontmatter boundaries and Rust/Dart implementations stay trivially identical.
    let (separator, body_start) = if raw_end == markdown.len() {
        (String::new(), markdown.len())
    } else {
        let body_start = raw_end + 1;
        (markdown[raw_end..body_start].to_string(), body_start)
    };

    Some(ExtractedFrontmatter {
        frontmatter: Frontmatter {
            raw,
            yaml,
            line_count,
        },
        separator,
        body_start,
    })
}

/// Parses the Markdown body (excluding top-of-file YAML frontmatter) into top-level blocks.
pub fn parse_body_blocks(body: &str) -> Vec<ParsedBlock> {
    let lines = split_lines_with_ranges(body);
    let mut blocks = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let (ls, le) = lines[i];
        let line = &body[ls..le];

        // 1. Fenced code block or Mermaid block (``` or ~~~)
        if let Some((fence_char, fence_len, info_string, language)) = parse_fence_open(line) {
            let mut end_idx = lines.len() - 1;
            let mut closed = false;
            for (j, &(j_start, j_end)) in lines.iter().enumerate().skip(i + 1) {
                if is_fence_close(&body[j_start..j_end], fence_char, fence_len) {
                    end_idx = j;
                    closed = true;
                    break;
                }
            }
            let block_start = lines[i].0;
            let block_end = lines[end_idx].1;
            let raw = body[block_start..block_end].to_string();
            let opening_line_range = ByteRange::new(0, le - block_start);
            let closing_line_range = if closed {
                Some(ByteRange::new(
                    lines[end_idx].0 - block_start,
                    lines[end_idx].1 - block_start,
                ))
            } else {
                None
            };
            let kind = if language.eq_ignore_ascii_case("mermaid") {
                BlockKind::MermaidBlock {
                    fence_char,
                    fence_len,
                    closed,
                    opening_line_range,
                    closing_line_range,
                }
            } else {
                BlockKind::CodeFence {
                    fence_char,
                    fence_len,
                    language,
                    info_string,
                    closed,
                    opening_line_range,
                    closing_line_range,
                }
            };
            blocks.push(ParsedBlock {
                kind,
                raw,
                inline: Vec::new(),
            });
            i = end_idx + 1;
            continue;
        }

        // 2. Block LaTeX math ($$...$$ single-line or multi-line)
        if let Some((block, next_i)) = try_parse_math_block(body, &lines, i) {
            blocks.push(block);
            i = next_i;
            continue;
        }

        // 3. GFM table (header row + delimiter row + 0..N body rows)
        if let Some((block, next_i)) = try_parse_gfm_table(body, &lines, i) {
            blocks.push(block);
            i = next_i;
            continue;
        }

        // 4. Blockquote or Callout (consecutive lines starting with `>`)
        if is_quote_line(line) {
            let (block, next_i) = parse_quote_or_callout(body, &lines, i);
            blocks.push(block);
            i = next_i;
            continue;
        }

        // 5. ATX heading (# .. ######)
        if let Some((level, marker_range)) = parse_heading(line) {
            let raw = line.to_string();
            let content_range = ByteRange::new(marker_range.end, raw.len());
            let inline = parse_inline(&raw, content_range);
            blocks.push(ParsedBlock {
                kind: BlockKind::Heading {
                    level,
                    marker_range,
                },
                raw,
                inline,
            });
            i += 1;
            continue;
        }

        // 6. Thematic break (---, ***, ___)
        if is_thematic_break(line) {
            blocks.push(ParsedBlock {
                kind: BlockKind::ThematicBreak,
                raw: line.to_string(),
                inline: Vec::new(),
            });
            i += 1;
            continue;
        }

        // 7. Unordered / ordered / task list item
        if let Some(kind) = parse_list_item(line) {
            let raw = line.to_string();
            let prefix_end = match &kind {
                BlockKind::ListItem { prefix_range, .. } => prefix_range.end,
                _ => 0,
            };
            let inline = parse_inline(&raw, ByteRange::new(prefix_end, raw.len()));
            blocks.push(ParsedBlock { kind, raw, inline });
            i += 1;
            continue;
        }

        // 8. Standalone embed block (![[asset]] or ![[note#sec]])
        if let Some(kind) = parse_standalone_embed(line) {
            blocks.push(ParsedBlock {
                kind,
                raw: line.to_string(),
                inline: Vec::new(),
            });
            i += 1;
            continue;
        }

        // 9. Paragraph (default, including blank lines)
        let raw = line.to_string();
        let inline = if raw.is_empty() {
            Vec::new()
        } else {
            parse_inline(&raw, ByteRange::new(0, raw.len()))
        };
        blocks.push(ParsedBlock {
            kind: BlockKind::Paragraph,
            raw,
            inline,
        });
        i += 1;
    }

    blocks
}

/// Checks if a single line opens a fenced code block (``` or ~~~).
pub(crate) fn parse_fence_open(line: &str) -> Option<(char, usize, String, String)> {
    let s = strip_cr(line);
    let indent = count_leading_spaces(s, 3);
    let rest = &s[indent..];
    let first = rest.as_bytes().first().copied()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let fence_len = rest.bytes().take_while(|&b| b == first).count();
    if fence_len < 3 {
        return None;
    }
    let after = &rest[fence_len..];
    if first == b'`' && after.contains('`') {
        return None;
    }
    let info_string = after.trim().to_string();
    let language = info_string
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    Some((first as char, fence_len, info_string, language))
}

fn is_fence_close(line: &str, fence_char: char, min_len: usize) -> bool {
    let s = strip_cr(line);
    let indent = count_leading_spaces(s, 3);
    let rest = &s[indent..];
    let target = fence_char as u8;
    let count = rest.bytes().take_while(|&b| b == target).count();
    count >= min_len && rest[count..].bytes().all(|b| b == b' ' || b == b'\t')
}

fn try_parse_math_block(
    body: &str,
    lines: &[(usize, usize)],
    start_idx: usize,
) -> Option<(ParsedBlock, usize)> {
    let (ls, le) = lines[start_idx];
    let line = &body[ls..le];
    let s = strip_cr(line);
    let indent = count_leading_spaces(s, 3);
    let rest = &s[indent..];
    if !rest.starts_with("$$") {
        return None;
    }
    let after_open = &rest[2..];
    let after_open_trimmed = after_open.trim_end_matches([' ', '\t']);

    // Case 1: single-line `$$ expr $$`
    if !after_open_trimmed.is_empty() && after_open_trimmed.ends_with("$$") {
        let close_start_in_after = after_open_trimmed.len() - 2;
        if close_start_in_after > 0 {
            let open_start = indent;
            let open_end = indent + 2;
            let close_start = open_end + close_start_in_after;
            let close_end = close_start + 2;
            let raw = line.to_string();
            return Some((
                ParsedBlock {
                    kind: BlockKind::MathBlock {
                        closed: true,
                        single_line: true,
                        opening_range: ByteRange::new(open_start, open_end),
                        closing_range: Some(ByteRange::new(close_start, close_end)),
                        content_range: ByteRange::new(open_end, close_start),
                    },
                    raw,
                    inline: Vec::new(),
                },
                start_idx + 1,
            ));
        }
    }

    // Case 2: multi-line math block starting with standalone `$$`
    if !after_open_trimmed.is_empty() {
        return None;
    }

    let mut end_idx = lines.len() - 1;
    let mut closed = false;
    for (j, &(js, je)) in lines.iter().enumerate().skip(start_idx + 1) {
        let jline = strip_cr(&body[js..je]);
        let j_indent = count_leading_spaces(jline, 3);
        let j_rest = &jline[j_indent..];
        if j_rest.starts_with("$$") && j_rest[2..].bytes().all(|b| b == b' ' || b == b'\t') {
            end_idx = j;
            closed = true;
            break;
        }
    }

    let block_start = lines[start_idx].0;
    let block_end = lines[end_idx].1;
    let raw = body[block_start..block_end].to_string();
    let opening_range = ByteRange::new(0, le - block_start);
    let (closing_range, content_range) = if closed {
        let close_start = lines[end_idx].0 - block_start;
        let close_end = lines[end_idx].1 - block_start;
        let content_start = (opening_range.end + 1).min(close_start);
        let content_end = if end_idx > start_idx + 1 {
            close_start - 1
        } else {
            content_start
        };
        (
            Some(ByteRange::new(close_start, close_end)),
            ByteRange::new(content_start, content_end),
        )
    } else {
        let content_start = if start_idx + 1 < lines.len() {
            lines[start_idx + 1].0 - block_start
        } else {
            raw.len()
        };
        (None, ByteRange::new(content_start, raw.len()))
    };

    Some((
        ParsedBlock {
            kind: BlockKind::MathBlock {
                closed,
                single_line: false,
                opening_range,
                closing_range,
                content_range,
            },
            raw,
            inline: Vec::new(),
        },
        end_idx + 1,
    ))
}

fn try_parse_gfm_table(
    body: &str,
    lines: &[(usize, usize)],
    start_idx: usize,
) -> Option<(ParsedBlock, usize)> {
    if start_idx + 1 >= lines.len() {
        return None;
    }
    let (h_start, h_end) = lines[start_idx];
    let (d_start, d_end) = lines[start_idx + 1];
    let header_line = strip_cr(&body[h_start..h_end]);
    let delim_line = strip_cr(&body[d_start..d_end]);

    if !contains_unescaped_pipe(header_line) || !contains_unescaped_pipe(delim_line) {
        return None;
    }

    let header_spans = split_table_row_cells(header_line);
    let delim_spans = split_table_row_cells(delim_line);
    if header_spans.is_empty() || header_spans.len() != delim_spans.len() {
        return None;
    }

    let mut alignments = Vec::with_capacity(delim_spans.len());
    for &(cs, ce) in &delim_spans {
        let cell = delim_line[cs..ce].trim();
        let align = parse_table_alignment_cell(cell)?;
        alignments.push(align);
    }

    let col_count = alignments.len();
    let mut end_idx = start_idx + 1;
    for (j, &(js, je)) in lines.iter().enumerate().skip(start_idx + 2) {
        let jline = &body[js..je];
        let trimmed = strip_cr(jline).trim();
        if trimmed.is_empty()
            || !contains_unescaped_pipe(trimmed)
            || parse_fence_open(jline).is_some()
            || parse_heading(jline).is_some()
            || is_quote_line(jline)
            || is_thematic_break(jline)
        {
            break;
        }
        end_idx = j;
    }

    let block_start = h_start;
    let block_end = lines[end_idx].1;
    let raw = body[block_start..block_end].to_string();

    let header = build_table_cells(&raw, 0, header_line, &header_spans, col_count);
    let delimiter_line_range = ByteRange::new(d_start - block_start, d_end - block_start);

    let mut rows = Vec::new();
    for &(rs, re) in &lines[start_idx + 2..=end_idx] {
        let row_offset = rs - block_start;
        let row_line = strip_cr(&body[rs..re]);
        let row_spans = split_table_row_cells(row_line);
        rows.push(build_table_cells(
            &raw, row_offset, row_line, &row_spans, col_count,
        ));
    }

    Some((
        ParsedBlock {
            kind: BlockKind::Table {
                table: GfmTable {
                    alignments,
                    header,
                    rows,
                    delimiter_line_range,
                },
            },
            raw,
            inline: Vec::new(),
        },
        end_idx + 1,
    ))
}

fn build_table_cells(
    block_raw: &str,
    line_offset: usize,
    line: &str,
    cell_spans: &[(usize, usize)],
    col_count: usize,
) -> Vec<TableCell> {
    let mut cells = Vec::with_capacity(col_count);
    for col in 0..col_count {
        if let Some(&(cs, ce)) = cell_spans.get(col) {
            let slice = &line[cs..ce];
            let trim_start = slice.len() - slice.trim_start_matches([' ', '\t']).len();
            let trim_end = slice.trim_end_matches([' ', '\t']).len().max(trim_start);
            let raw_range =
                ByteRange::new(line_offset + cs + trim_start, line_offset + cs + trim_end);
            let outer_range = ByteRange::new(line_offset + cs, line_offset + ce);
            let trimmed = &block_raw[raw_range.start..raw_range.end];
            let text = unescape_table_pipes(trimmed);
            let inline = if raw_range.is_empty() {
                Vec::new()
            } else {
                parse_inline(block_raw, raw_range)
            };
            cells.push(TableCell {
                raw_range,
                outer_range,
                text,
                inline,
            });
        } else {
            let end_pos = line_offset + line.len();
            let empty = ByteRange::new(end_pos, end_pos);
            cells.push(TableCell {
                raw_range: empty,
                outer_range: empty,
                text: String::new(),
                inline: Vec::new(),
            });
        }
    }
    cells
}

/// Unescapes `\|` -> `|` inside a GFM table cell display text.
pub fn unescape_table_pipes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'|') {
            chars.next();
            out.push('|');
        } else {
            out.push(c);
        }
    }
    out
}

/// Escapes unescaped `|` -> `\|` for writing a cell value back into a GFM table row.
pub fn escape_table_pipes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_backslashes = 0usize;
    for c in s.chars() {
        if c == '|' && prev_backslashes.is_multiple_of(2) {
            out.push('\\');
            out.push('|');
            prev_backslashes = 0;
        } else if c == '\\' {
            out.push('\\');
            prev_backslashes += 1;
        } else {
            out.push(c);
            prev_backslashes = 0;
        }
    }
    out
}

pub(crate) fn contains_unescaped_pipe(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut backslashes = 0usize;
    for &b in bytes {
        if b == b'\\' {
            backslashes += 1;
        } else if b == b'|' && backslashes.is_multiple_of(2) {
            return true;
        } else {
            backslashes = 0;
        }
    }
    false
}

/// Splits a GFM table row into cell byte ranges relative to `line`, respecting `\|` escapes.
fn split_table_row_cells(line: &str) -> Vec<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut start = 0;
    while start < bytes.len() && (bytes[start] == b' ' || bytes[start] == b'\t') {
        start += 1;
    }
    let mut end = bytes.len();
    while end > start && (bytes[end - 1] == b' ' || bytes[end - 1] == b'\t') {
        end -= 1;
    }
    if start >= end {
        return Vec::new();
    }

    // Strip optional outer leading/trailing unescaped pipes.
    if bytes[start] == b'|' {
        start += 1;
    }
    if end > start && bytes[end - 1] == b'|' {
        // Ensure trailing pipe is not escaped (`\|`).
        let mut bs = 0usize;
        let mut k = end - 1;
        while k > start && bytes[k - 1] == b'\\' {
            bs += 1;
            k -= 1;
        }
        if bs.is_multiple_of(2) {
            end -= 1;
        }
    }

    let mut cells = Vec::new();
    let mut cell_start = start;
    let mut i = start;
    let mut backslashes = 0usize;
    while i < end {
        let b = bytes[i];
        if b == b'\\' {
            backslashes += 1;
        } else if b == b'|' && backslashes.is_multiple_of(2) {
            cells.push((cell_start, i));
            cell_start = i + 1;
            backslashes = 0;
        } else {
            backslashes = 0;
        }
        i += 1;
    }
    cells.push((cell_start, end));
    cells
}

fn parse_table_alignment_cell(cell: &str) -> Option<ColumnAlign> {
    if cell.is_empty() {
        return None;
    }
    let bytes = cell.as_bytes();
    let left_colon = bytes[0] == b':';
    let right_colon = bytes.len() > 1 && bytes[bytes.len() - 1] == b':';
    let dash_start = usize::from(left_colon);
    let dash_end = bytes.len() - usize::from(right_colon);
    if dash_start >= dash_end {
        return None;
    }
    if !bytes[dash_start..dash_end].iter().all(|&b| b == b'-') {
        return None;
    }
    let align = match (left_colon, right_colon) {
        (true, true) => ColumnAlign::Center,
        (true, false) => ColumnAlign::Left,
        (false, true) => ColumnAlign::Right,
        (false, false) => ColumnAlign::None,
    };
    Some(align)
}

pub(crate) fn is_quote_line(line: &str) -> bool {
    let s = strip_cr(line);
    let indent = count_leading_spaces(s, 3);
    s.as_bytes().get(indent) == Some(&b'>')
}

fn parse_quote_or_callout(
    body: &str,
    lines: &[(usize, usize)],
    start_idx: usize,
) -> (ParsedBlock, usize) {
    let mut end_idx = start_idx;
    while end_idx + 1 < lines.len() {
        let (ns, ne) = lines[end_idx + 1];
        if is_quote_line(&body[ns..ne]) {
            end_idx += 1;
        } else {
            break;
        }
    }

    let block_start = lines[start_idx].0;
    let block_end = lines[end_idx].1;
    let raw = body[block_start..block_end].to_string();

    let mut quote_lines = Vec::with_capacity(end_idx - start_idx + 1);
    for &(ls, le) in &lines[start_idx..=end_idx] {
        let rel_start = ls - block_start;
        let rel_end = le - block_start;
        let line_slice = strip_cr(&raw[rel_start..rel_end]);
        let (marker_len, depth) = parse_quote_prefix(line_slice);
        let marker_range = ByteRange::new(rel_start, rel_start + marker_len);
        let content_range = ByteRange::new(marker_range.end, rel_end);
        quote_lines.push(QuoteLineMeta {
            line_range: ByteRange::new(rel_start, rel_end),
            marker_range,
            content_range,
            depth,
        });
    }

    // Check Callout header on line 0: `> [!type]+/- optional title`
    if let Some(first) = quote_lines.first()
        && first.depth == 1
        && let Some((callout_type, fold, tag_range, title_range, title)) =
            parse_callout_header(&raw, first.content_range)
    {
        let header_line_range = first.line_range;
        let header_prefix_range = ByteRange::new(
            header_line_range.start,
            if title_range.is_empty() {
                header_line_range.end
            } else {
                title_range.start
            },
        );
        let mut inline = Vec::new();
        if !title_range.is_empty() {
            inline.extend(parse_inline(&raw, title_range));
        }
        for ql in quote_lines.iter().skip(1) {
            if !ql.content_range.is_empty() {
                inline.extend(parse_inline(&raw, ql.content_range));
            }
        }
        return (
            ParsedBlock {
                kind: BlockKind::Callout {
                    callout_type,
                    fold,
                    title,
                    tag_range,
                    header_prefix_range,
                    title_range,
                    header_line_range,
                    lines: quote_lines,
                },
                raw,
                inline,
            },
            end_idx + 1,
        );
    }

    let mut inline = Vec::new();
    for ql in &quote_lines {
        if !ql.content_range.is_empty() {
            inline.extend(parse_inline(&raw, ql.content_range));
        }
    }

    (
        ParsedBlock {
            kind: BlockKind::Blockquote { lines: quote_lines },
            raw,
            inline,
        },
        end_idx + 1,
    )
}

fn parse_quote_prefix(line: &str) -> (usize, u8) {
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    let mut depth = 0u8;
    loop {
        let mut look = pos;
        let mut spaces = 0usize;
        while look < bytes.len() && bytes[look] == b' ' && spaces < 3 {
            look += 1;
            spaces += 1;
        }
        if look < bytes.len() && bytes[look] == b'>' {
            depth = depth.saturating_add(1);
            pos = look + 1;
            if pos < bytes.len() && bytes[pos] == b' ' {
                pos += 1;
            }
        } else {
            break;
        }
    }
    (pos, depth.max(1))
}

fn parse_callout_header(
    raw: &str,
    content_range: ByteRange,
) -> Option<(String, CalloutFold, ByteRange, ByteRange, String)> {
    let content = strip_cr(&raw[content_range.start..content_range.end]);
    let bytes = content.as_bytes();
    if bytes.len() < 4 || bytes[0] != b'[' || bytes[1] != b'!' {
        return None;
    }
    let close_bracket = bytes[2..].iter().position(|&b| b == b']')? + 2;
    let raw_type = &content[2..close_bracket];
    if raw_type.is_empty()
        || !raw_type
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let mut pos = close_bracket + 1;
    let fold = match bytes.get(pos).copied() {
        Some(b'+') => {
            pos += 1;
            CalloutFold::Expanded
        }
        Some(b'-') => {
            pos += 1;
            CalloutFold::Collapsed
        }
        _ => CalloutFold::None,
    };

    let tag_end_rel = pos;
    if pos < bytes.len() {
        if bytes[pos] != b' ' && bytes[pos] != b'\t' {
            return None;
        }
        pos += 1;
    }
    let title_start = content_range.start + pos;
    let title_slice = &content[pos..];
    let trimmed_title = title_slice.trim_end_matches([' ', '\t']);
    let title_end = title_start + trimmed_title.len();

    let tag_range = ByteRange::new(content_range.start, content_range.start + tag_end_rel);
    let title_range = ByteRange::new(title_start, title_end);

    Some((
        raw_type.to_ascii_lowercase(),
        fold,
        tag_range,
        title_range,
        trimmed_title.to_string(),
    ))
}

fn parse_heading(line: &str) -> Option<(u8, ByteRange)> {
    let s = strip_cr(line);
    let indent = count_leading_spaces(s, 3);
    let rest = &s[indent..];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let after_hashes = indent + hashes;
    match s.as_bytes().get(after_hashes).copied() {
        None => Some((hashes as u8, ByteRange::new(0, after_hashes))),
        Some(b' ' | b'\t') => Some((hashes as u8, ByteRange::new(0, after_hashes + 1))),
        _ => None,
    }
}

fn is_thematic_break(line: &str) -> bool {
    let s = strip_cr(line);
    let indent = count_leading_spaces(s, 3);
    let rest = &s[indent..];
    let Some(&marker) = rest.as_bytes().first() else {
        return false;
    };
    if marker != b'-' && marker != b'*' && marker != b'_' {
        return false;
    }
    let mut count = 0usize;
    for &b in rest.as_bytes() {
        if b == marker {
            count += 1;
        } else if b != b' ' && b != b'\t' {
            return false;
        }
    }
    count >= 3
}

fn parse_list_item(line: &str) -> Option<BlockKind> {
    let s = strip_cr(line);
    let bytes = s.as_bytes();
    let mut indent_bytes = 0usize;
    let mut indent_cols = 0usize;
    while indent_bytes < bytes.len() {
        match bytes[indent_bytes] {
            b' ' => {
                indent_bytes += 1;
                indent_cols += 1;
            }
            b'\t' => {
                indent_bytes += 1;
                indent_cols += 2;
            }
            _ => break,
        }
    }
    let depth = (indent_cols / 2).min(u8::MAX as usize) as u8;
    let rest = &s[indent_bytes..];
    let rbytes = rest.as_bytes();
    if rbytes.is_empty() {
        return None;
    }

    let (marker, marker_len, after_marker_space) = if matches!(rbytes[0], b'-' | b'*' | b'+')
        && matches!(rbytes.get(1), Some(b' ' | b'\t'))
    {
        (
            ListMarker::Unordered {
                bullet: rbytes[0] as char,
            },
            1usize,
            2usize,
        )
    } else if rbytes[0].is_ascii_digit() {
        let digits = rbytes.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 || digits > 9 {
            return None;
        }
        let delim = *rbytes.get(digits)?;
        if (delim != b'.' && delim != b')') || !matches!(rbytes.get(digits + 1), Some(b' ' | b'\t'))
        {
            return None;
        }
        let number = rest[..digits].parse::<u32>().ok()?;
        (
            ListMarker::Ordered {
                number,
                delimiter: delim as char,
            },
            digits + 1,
            digits + 2,
        )
    } else {
        return None;
    };

    let marker_range = ByteRange::new(indent_bytes, indent_bytes + marker_len);
    let mut prefix_end = indent_bytes + after_marker_space;

    // Optional task checkbox: `[ ] ` / `[x] ` / `[X] ` (or at EOL).
    let after = &s[prefix_end..];
    let abytes = after.as_bytes();
    let task = if abytes.len() >= 3
        && abytes[0] == b'['
        && matches!(abytes[1], b' ' | b'x' | b'X')
        && abytes[2] == b']'
        && (abytes.len() == 3 || matches!(abytes[3], b' ' | b'\t'))
    {
        let checked = abytes[1] != b' ';
        let checkbox_range = ByteRange::new(prefix_end, prefix_end + 3);
        let marker_and_checkbox_range = ByteRange::new(marker_range.start, checkbox_range.end);
        prefix_end += if abytes.len() > 3 { 4 } else { 3 };
        Some(TaskMeta {
            checked,
            checkbox_range,
            marker_and_checkbox_range,
        })
    } else {
        None
    };

    Some(BlockKind::ListItem {
        indent_bytes,
        depth,
        marker,
        marker_range,
        prefix_range: ByteRange::new(0, prefix_end),
        task,
    })
}

fn parse_standalone_embed(line: &str) -> Option<BlockKind> {
    let s = strip_cr(line);
    let lead = s.len() - s.trim_start_matches([' ', '\t']).len();
    let trimmed = s[lead..].trim_end_matches([' ', '\t']);
    if !trimmed.starts_with("![[") || !trimmed.ends_with("]]") || trimmed.len() <= 5 {
        return None;
    }
    let inner = &trimmed[3..trimmed.len() - 2];
    if inner.is_empty() || inner.contains('[') || inner.contains(']') || inner.contains('\n') {
        return None;
    }
    let raw_range = ByteRange::new(lead, lead + trimmed.len());
    let open_range = ByteRange::new(raw_range.start, raw_range.start + 3);
    let close_range = ByteRange::new(raw_range.end - 2, raw_range.end);
    let parsed = parse_wikilink_inner(s, raw_range.start + 3, raw_range.end - 2)?;
    let embed_kind = classify_embed_kind(&parsed.note_path);
    Some(BlockKind::EmbedBlock {
        target: parsed.target,
        note_path: parsed.note_path,
        heading: parsed.heading,
        block_ref: parsed.block_ref,
        alias: parsed.alias,
        embed_kind,
        raw_range,
        open_range,
        target_range: parsed.target_range,
        pipe_range: parsed.pipe_range,
        alias_range: parsed.alias_range,
        close_range,
    })
}

#[derive(Debug)]
struct ParsedWikilinkInner {
    target_range: ByteRange,
    pipe_range: Option<ByteRange>,
    alias_range: Option<ByteRange>,
    target: String,
    note_path: String,
    heading: Option<String>,
    block_ref: Option<String>,
    alias: Option<String>,
}

fn parse_wikilink_inner(
    src: &str,
    inner_start: usize,
    inner_end: usize,
) -> Option<ParsedWikilinkInner> {
    let inner = &src[inner_start..inner_end];
    if inner.trim().is_empty() {
        return None;
    }

    // Locate alias separator: supports both `|` and table-escaped `\|`.
    let mut pipe_pos = None;
    let bytes = inner.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && bytes.get(i + 1) == Some(&b'|') {
            pipe_pos = Some((i, 2usize));
            break;
        }
        if bytes[i] == b'|' {
            pipe_pos = Some((i, 1usize));
            break;
        }
        i += 1;
    }

    let (target_slice, target_range, pipe_range, alias_range, alias) =
        if let Some((p_rel, p_len)) = pipe_pos {
            let t_slice = &inner[..p_rel];
            let a_slice = &inner[p_rel + p_len..];
            let t_range = ByteRange::new(inner_start, inner_start + p_rel);
            let p_range = ByteRange::new(inner_start + p_rel, inner_start + p_rel + p_len);
            let a_range = ByteRange::new(inner_start + p_rel + p_len, inner_end);
            let alias = if a_slice.is_empty() {
                None
            } else {
                Some(a_slice.to_string())
            };
            (t_slice, t_range, Some(p_range), Some(a_range), alias)
        } else {
            (
                inner,
                ByteRange::new(inner_start, inner_end),
                None,
                None,
                None,
            )
        };

    let target = target_slice.trim().to_string();
    if target.is_empty() {
        return None;
    }

    // Decompose `note_path#heading#^block_ref`
    let mut parts = target.split('#');
    let note_path = parts.next().unwrap_or("").to_string();
    let mut heading = None;
    let mut block_ref = None;
    for seg in parts {
        if let Some(blk) = seg.strip_prefix('^') {
            if !blk.is_empty() {
                block_ref = Some(blk.to_string());
            }
        } else if !seg.is_empty() && heading.is_none() {
            heading = Some(seg.to_string());
        }
    }

    Some(ParsedWikilinkInner {
        target_range,
        pipe_range,
        alias_range,
        target,
        note_path,
        heading,
        block_ref,
        alias,
    })
}

pub(crate) fn classify_embed_kind(note_path: &str) -> EmbedKind {
    let lower = note_path.to_ascii_lowercase();
    if IMAGE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext)) {
        EmbedKind::Image
    } else {
        EmbedKind::Note
    }
}

fn count_leading_spaces(s: &str, max: usize) -> usize {
    s.bytes().take(max).take_while(|&b| b == b' ').count()
}

/// Parses inline Markdown syntax within `src[range.start..range.end]`.
/// All returned `InlineNode` byte ranges are absolute offsets inside `src`.
pub fn parse_inline(src: &str, range: ByteRange) -> Vec<InlineNode> {
    parse_inline_rec(src, range, 0)
}

const FAIL_BOLD: u8 = 1 << 0;
const FAIL_STRIKE: u8 = 1 << 1;
const FAIL_HIGHLIGHT: u8 = 1 << 2;
const FAIL_ITALIC_STAR: u8 = 1 << 3;
const FAIL_ITALIC_UNDER: u8 = 1 << 4;

fn parse_inline_rec(src: &str, range: ByteRange, depth: usize) -> Vec<InlineNode> {
    let mut nodes = Vec::new();
    let bytes = src.as_bytes();
    let end = range.end.min(bytes.len());
    let mut pos = range.start.min(end);
    let mut failed_delims: u8 = 0;

    while pos < end {
        let b = bytes[pos];

        // 1. Backslash escape (`\X` for ASCII punctuation)
        if b == b'\\' && pos + 1 < end && bytes[pos + 1].is_ascii_punctuation() {
            let ch = bytes[pos + 1] as char;
            nodes.push(InlineNode::EscapedChar {
                range: ByteRange::new(pos, pos + 2),
                char_range: ByteRange::new(pos + 1, pos + 2),
                ch,
            });
            pos += 2;
            continue;
        }

        // 2. Inline code (`...` or ``...``)
        if b == b'`' {
            let tick_len = bytes[pos..end].iter().take_while(|&&c| c == b'`').count();
            if let Some(close_start) = find_closing_backticks(bytes, pos + tick_len, end, tick_len)
            {
                let close_end = close_start + tick_len;
                nodes.push(InlineNode::InlineCode {
                    range: ByteRange::new(pos, close_end),
                    open_range: ByteRange::new(pos, pos + tick_len),
                    content_range: ByteRange::new(pos + tick_len, close_start),
                    close_range: ByteRange::new(close_start, close_end),
                });
                pos = close_end;
            } else {
                pos += tick_len;
            }
            continue;
        }

        // 3. Inline LaTeX math (`$...$`)
        if b == b'$' {
            let dollar_run = bytes[pos..end].iter().take_while(|&&c| c == b'$').count();
            if dollar_run == 1
                && let Some(close_pos) = find_closing_inline_math(src, pos + 1, end)
            {
                nodes.push(InlineNode::InlineMath {
                    range: ByteRange::new(pos, close_pos + 1),
                    open_range: ByteRange::new(pos, pos + 1),
                    content_range: ByteRange::new(pos + 1, close_pos),
                    close_range: ByteRange::new(close_pos, close_pos + 1),
                });
                pos = close_pos + 1;
                continue;
            }
            pos += dollar_run;
            continue;
        }

        // 4. Inline embed (`![[...]]`)
        if b == b'!' && pos + 2 < end && bytes[pos + 1] == b'[' && bytes[pos + 2] == b'[' {
            if let Some(close_start) = find_wikilink_close(bytes, pos + 3, end)
                && let Some(parsed) = parse_wikilink_inner(src, pos + 3, close_start)
            {
                let close_end = close_start + 2;
                let embed_kind = classify_embed_kind(&parsed.note_path);
                nodes.push(InlineNode::Embed {
                    range: ByteRange::new(pos, close_end),
                    open_range: ByteRange::new(pos, pos + 3),
                    target_range: parsed.target_range,
                    pipe_range: parsed.pipe_range,
                    alias_range: parsed.alias_range,
                    close_range: ByteRange::new(close_start, close_end),
                    target: parsed.target,
                    note_path: parsed.note_path,
                    heading: parsed.heading,
                    block_ref: parsed.block_ref,
                    alias: parsed.alias,
                    embed_kind,
                });
                pos = close_end;
                continue;
            }
            pos += 1;
            continue;
        }

        // 5. Wikilink (`[[...]]`)
        if b == b'[' && pos + 1 < end && bytes[pos + 1] == b'[' {
            if let Some(close_start) = find_wikilink_close(bytes, pos + 2, end)
                && let Some(parsed) = parse_wikilink_inner(src, pos + 2, close_start)
            {
                let close_end = close_start + 2;
                nodes.push(InlineNode::Wikilink {
                    range: ByteRange::new(pos, close_end),
                    open_range: ByteRange::new(pos, pos + 2),
                    target_range: parsed.target_range,
                    pipe_range: parsed.pipe_range,
                    alias_range: parsed.alias_range,
                    close_range: ByteRange::new(close_start, close_end),
                    target: parsed.target,
                    note_path: parsed.note_path,
                    heading: parsed.heading,
                    block_ref: parsed.block_ref,
                    alias: parsed.alias,
                });
                pos = close_end;
                continue;
            }
            pos += 1;
            continue;
        }

        // 6. Standard Markdown link (`[label](url)`)
        if b == b'[' {
            if let Some((label_range, close_end, url)) = try_parse_md_link(src, pos, end) {
                let children = if depth < MAX_INLINE_DEPTH && !label_range.is_empty() {
                    parse_inline_rec(src, label_range, depth + 1)
                } else {
                    Vec::new()
                };
                nodes.push(InlineNode::Link {
                    range: ByteRange::new(pos, close_end),
                    open_range: ByteRange::new(pos, pos + 1),
                    label_range,
                    close_range: ByteRange::new(label_range.end, close_end),
                    url,
                    children,
                });
                pos = close_end;
                continue;
            }
            pos += 1;
            continue;
        }

        // 7. Bare autolink (`https://...` or `http://...`) so URL `#fragments` are never misparsed as tags
        if b == b'h'
            && (src[pos..end].starts_with("https://") || src[pos..end].starts_with("http://"))
            && let Some((url_end, url)) = try_parse_autolink(src, pos, end)
        {
            nodes.push(InlineNode::AutoLink {
                range: ByteRange::new(pos, url_end),
                url,
            });
            pos = url_end;
            continue;
        }

        // 8. Delimited inline formatting (`**`, `~~`, `==`, `*`, `_`)
        if depth < MAX_INLINE_DEPTH {
            // Bold: `**...**`
            if b == b'*' && pos + 1 < end && bytes[pos + 1] == b'*' {
                if failed_delims & FAIL_BOLD == 0 {
                    let is_triple = pos + 2 < end && bytes[pos + 2] == b'*';
                    if let Some(close_start) =
                        find_closing_double_delim(src, pos + 2, end, b'*', is_triple)
                    {
                        let content_range = ByteRange::new(pos + 2, close_start);
                        let children = parse_inline_rec(src, content_range, depth + 1);
                        nodes.push(InlineNode::Bold {
                            range: ByteRange::new(pos, close_start + 2),
                            open_range: ByteRange::new(pos, pos + 2),
                            content_range,
                            close_range: ByteRange::new(close_start, close_start + 2),
                            children,
                        });
                        pos = close_start + 2;
                        continue;
                    }
                    failed_delims |= FAIL_BOLD;
                }
                pos += 2;
                continue;
            }

            // Strikethrough: `~~...~~`
            if b == b'~' && pos + 1 < end && bytes[pos + 1] == b'~' {
                if failed_delims & FAIL_STRIKE == 0 {
                    if let Some(close_start) =
                        find_closing_double_delim(src, pos + 2, end, b'~', false)
                    {
                        let content_range = ByteRange::new(pos + 2, close_start);
                        let children = parse_inline_rec(src, content_range, depth + 1);
                        nodes.push(InlineNode::Strikethrough {
                            range: ByteRange::new(pos, close_start + 2),
                            open_range: ByteRange::new(pos, pos + 2),
                            content_range,
                            close_range: ByteRange::new(close_start, close_start + 2),
                            children,
                        });
                        pos = close_start + 2;
                        continue;
                    }
                    failed_delims |= FAIL_STRIKE;
                }
                pos += 2;
                continue;
            }

            // Highlight: `==...==`
            if b == b'=' && pos + 1 < end && bytes[pos + 1] == b'=' {
                if failed_delims & FAIL_HIGHLIGHT == 0 {
                    if let Some(close_start) =
                        find_closing_double_delim(src, pos + 2, end, b'=', false)
                    {
                        let content_range = ByteRange::new(pos + 2, close_start);
                        let children = parse_inline_rec(src, content_range, depth + 1);
                        nodes.push(InlineNode::Highlight {
                            range: ByteRange::new(pos, close_start + 2),
                            open_range: ByteRange::new(pos, pos + 2),
                            content_range,
                            close_range: ByteRange::new(close_start, close_start + 2),
                            children,
                        });
                        pos = close_start + 2;
                        continue;
                    }
                    failed_delims |= FAIL_HIGHLIGHT;
                }
                pos += 2;
                continue;
            }

            // Italic with `*`: `*...*`
            if b == b'*' {
                if failed_delims & FAIL_ITALIC_STAR == 0 {
                    if let Some(close_pos) = find_closing_single_star(src, pos + 1, end) {
                        let content_range = ByteRange::new(pos + 1, close_pos);
                        let children = parse_inline_rec(src, content_range, depth + 1);
                        nodes.push(InlineNode::Italic {
                            range: ByteRange::new(pos, close_pos + 1),
                            open_range: ByteRange::new(pos, pos + 1),
                            content_range,
                            close_range: ByteRange::new(close_pos, close_pos + 1),
                            delimiter: '*',
                            children,
                        });
                        pos = close_pos + 1;
                        continue;
                    }
                    failed_delims |= FAIL_ITALIC_STAR;
                }
                pos += 1;
                continue;
            }

            // Italic with `_`: `_..._` (respects intra-word boundaries like `snake_case`)
            if b == b'_' && can_open_underscore(src, range.start, pos) {
                if failed_delims & FAIL_ITALIC_UNDER == 0 {
                    if let Some(close_pos) = find_closing_single_underscore(src, pos + 1, end) {
                        let content_range = ByteRange::new(pos + 1, close_pos);
                        let children = parse_inline_rec(src, content_range, depth + 1);
                        nodes.push(InlineNode::Italic {
                            range: ByteRange::new(pos, close_pos + 1),
                            open_range: ByteRange::new(pos, pos + 1),
                            content_range,
                            close_range: ByteRange::new(close_pos, close_pos + 1),
                            delimiter: '_',
                            children,
                        });
                        pos = close_pos + 1;
                        continue;
                    }
                    failed_delims |= FAIL_ITALIC_UNDER;
                }
                pos += 1;
                continue;
            }
        }

        // 9. Nested `#tag` (e.g. `#父标签/子标签`, `#rust-2024`)
        if b == b'#'
            && can_start_tag(src, range.start, pos)
            && let Some((tag_end, name)) = try_parse_tag(src, pos, end)
        {
            nodes.push(InlineNode::Tag {
                range: ByteRange::new(pos, tag_end),
                name,
            });
            pos = tag_end;
            continue;
        }

        // Advance one UTF-8 scalar value.
        let ch = src[pos..end].chars().next().unwrap_or('\0');
        pos += ch.len_utf8().max(1);
    }

    nodes
}

fn find_closing_backticks(
    bytes: &[u8],
    start: usize,
    end: usize,
    tick_len: usize,
) -> Option<usize> {
    let mut i = start;
    while i < end {
        if bytes[i] == b'`' {
            let run = bytes[i..end].iter().take_while(|&&c| c == b'`').count();
            if run == tick_len {
                return Some(i);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

fn find_closing_inline_math(src: &str, content_start: usize, end: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    if content_start >= end {
        return None;
    }
    // Opening `$` cannot be followed by whitespace or `$`.
    if bytes[content_start].is_ascii_whitespace() || bytes[content_start] == b'$' {
        return None;
    }

    let mut i = content_start;
    while i < end {
        let b = bytes[i];
        if b == b'\\' && i + 1 < end && bytes[i + 1].is_ascii() {
            i += 2;
            continue;
        }
        if b == b'\n' {
            return None;
        }
        if b == b'$' {
            // Must be single `$`, not preceded by whitespace, not followed by ASCII digit or `$`.
            let next_is_dollar = bytes.get(i + 1) == Some(&b'$');
            let next_is_digit = bytes.get(i + 1).is_some_and(u8::is_ascii_digit);
            let prev_is_ws = i > content_start && bytes[i - 1].is_ascii_whitespace();
            if i > content_start && !prev_is_ws && !next_is_dollar && !next_is_digit {
                return Some(i);
            }
            if next_is_dollar {
                return None;
            }
        }
        i += 1;
    }
    None
}

fn find_wikilink_close(bytes: &[u8], start: usize, end: usize) -> Option<usize> {
    let mut i = start;
    while i + 1 < end {
        let b = bytes[i];
        if b == b'\n' || b == b'[' {
            return None;
        }
        if b == b']' {
            if bytes[i + 1] == b']' {
                return Some(i);
            }
            return None;
        }
        i += 1;
    }
    None
}

/// Decodes `%XX` UTF-8 percent-encoded sequences (leaving `+` untouched).
/// Falls back to the original string if the decoded bytes are not valid UTF-8.
#[must_use]
pub fn percent_decode(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Borrow just the destination. The optional Markdown title, angle
/// brackets and user whitespace are separate from the URL.
pub(crate) fn markdown_destination(raw: &str) -> Option<&str> {
    let raw = raw.trim_start();
    let dest = if let Some(path) = raw.strip_prefix('<') {
        path.split_once('>')?.0
    } else {
        raw.split_whitespace().next()?
    };
    (!dest.is_empty()).then_some(dest)
}

fn try_parse_md_link(src: &str, start: usize, end: usize) -> Option<(ByteRange, usize, String)> {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    let mut bracket_depth = 1usize;
    while i < end && bracket_depth > 0 {
        let b = bytes[i];
        if b == b'\\' && i + 1 < end && bytes[i + 1].is_ascii() {
            i += 2;
            continue;
        }
        if b == b'`' {
            let ticks = bytes[i..end].iter().take_while(|&&c| c == b'`').count();
            if let Some(c) = find_closing_backticks(bytes, i + ticks, end, ticks) {
                i = c + ticks;
                continue;
            }
            i += ticks;
            continue;
        }
        if b == b'\n' {
            return None;
        }
        if b == b'[' {
            bracket_depth += 1;
        } else if b == b']' {
            bracket_depth -= 1;
            if bracket_depth == 0 {
                break;
            }
        }
        i += 1;
    }
    if bracket_depth != 0 || i == start + 1 {
        return None;
    }
    let close_bracket = i;
    if close_bracket + 1 >= end || bytes[close_bracket + 1] != b'(' {
        return None;
    }

    let url_start = close_bracket + 2;
    let mut j = url_start;
    let mut paren_depth = 1usize;
    while j < end && paren_depth > 0 {
        let b = bytes[j];
        if b == b'\\' && j + 1 < end && bytes[j + 1].is_ascii() {
            j += 2;
            continue;
        }
        if b == b'\n' {
            return None;
        }
        if b == b'(' {
            paren_depth += 1;
        } else if b == b')' {
            paren_depth -= 1;
            if paren_depth == 0 {
                break;
            }
        }
        j += 1;
    }
    if paren_depth != 0 {
        return None;
    }

    let url = markdown_destination(&src[url_start..j])?;

    Some((
        ByteRange::new(start + 1, close_bracket),
        j + 1,
        url.to_string(),
    ))
}

fn try_parse_autolink(src: &str, start: usize, end: usize) -> Option<(usize, String)> {
    let slice = &src[start..end];
    let mut len = 0usize;
    for (idx, ch) in slice.char_indices() {
        if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'' | '`') || !ch.is_ascii() {
            break;
        }
        len = idx + ch.len_utf8();
    }
    let mut trimmed = &slice[..len];
    while let Some(last) = trimmed.chars().next_back() {
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']') {
            trimmed = &trimmed[..trimmed.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    let min_len = if trimmed.starts_with("https://") {
        8
    } else {
        7
    };
    if trimmed.len() <= min_len {
        return None;
    }
    Some((start + trimmed.len(), trimmed.to_string()))
}

fn find_closing_double_delim(
    src: &str,
    content_start: usize,
    end: usize,
    delim: u8,
    opened_triple: bool,
) -> Option<usize> {
    let bytes = src.as_bytes();
    if content_start >= end || bytes[content_start].is_ascii_whitespace() {
        return None;
    }
    // Reject empty `****`, `~~~~`, `====`.
    if !opened_triple
        && content_start + 1 < end
        && bytes[content_start] == delim
        && bytes[content_start + 1] == delim
    {
        return None;
    }

    let mut i = content_start;
    while i + 1 < end {
        let b = bytes[i];
        if b == b'\\' && i + 1 < end && bytes[i + 1].is_ascii() {
            i += 2;
            continue;
        }
        if b == b'`' {
            let ticks = bytes[i..end].iter().take_while(|&&c| c == b'`').count();
            if let Some(c) = find_closing_backticks(bytes, i + ticks, end, ticks) {
                i = c + ticks;
                continue;
            }
            i += ticks;
            continue;
        }
        if b == delim && bytes[i + 1] == delim {
            // If opened with `***` and we see `***`, shift close to the last 2 stars so inner `*...*` nests cleanly.
            if opened_triple && i + 2 < end && bytes[i + 2] == delim {
                let candidate = i + 1;
                if candidate > content_start + 1 {
                    return Some(candidate);
                }
            }
            if i > content_start && !bytes[i - 1].is_ascii_whitespace() {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn find_closing_single_star(src: &str, content_start: usize, end: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    if content_start >= end
        || bytes[content_start].is_ascii_whitespace()
        || bytes[content_start] == b'*'
    {
        return None;
    }
    let mut i = content_start;
    while i < end {
        let b = bytes[i];
        if b == b'\\' && i + 1 < end && bytes[i + 1].is_ascii() {
            i += 2;
            continue;
        }
        if b == b'`' {
            let ticks = bytes[i..end].iter().take_while(|&&c| c == b'`').count();
            if let Some(c) = find_closing_backticks(bytes, i + ticks, end, ticks) {
                i = c + ticks;
                continue;
            }
            i += ticks;
            continue;
        }
        if b == b'*' {
            let run = bytes[i..end].iter().take_while(|&&c| c == b'*').count();
            if run == 1 && i > content_start && !bytes[i - 1].is_ascii_whitespace() {
                return Some(i);
            }
            i += run;
            continue;
        }
        i += 1;
    }
    None
}

fn can_open_underscore(src: &str, scope_start: usize, pos: usize) -> bool {
    if pos == scope_start {
        return true;
    }
    let Some(prev) = src[scope_start..pos].chars().next_back() else {
        return true;
    };
    !(prev.is_ascii_alphanumeric() || prev == '_')
}

fn find_closing_single_underscore(src: &str, content_start: usize, end: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    if content_start >= end
        || bytes[content_start].is_ascii_whitespace()
        || bytes[content_start] == b'_'
    {
        return None;
    }
    let mut i = content_start;
    while i < end {
        let b = bytes[i];
        if b == b'\\' && i + 1 < end && bytes[i + 1].is_ascii() {
            i += 2;
            continue;
        }
        if b == b'`' {
            let ticks = bytes[i..end].iter().take_while(|&&c| c == b'`').count();
            if let Some(c) = find_closing_backticks(bytes, i + ticks, end, ticks) {
                i = c + ticks;
                continue;
            }
            i += ticks;
            continue;
        }
        if b == b'_' {
            let run = bytes[i..end].iter().take_while(|&&c| c == b'_').count();
            let after_ok = if i + 1 >= end {
                true
            } else {
                let next_ch = src[i + 1..end].chars().next().unwrap_or(' ');
                !(next_ch.is_ascii_alphanumeric() || next_ch == '_')
            };
            if run == 1 && i > content_start && !bytes[i - 1].is_ascii_whitespace() && after_ok {
                return Some(i);
            }
            i += run;
            continue;
        }
        i += 1;
    }
    None
}

fn can_start_tag(src: &str, scope_start: usize, pos: usize) -> bool {
    if pos == scope_start {
        return true;
    }
    let Some(prev) = src[scope_start..pos].chars().next_back() else {
        return true;
    };
    prev.is_whitespace()
        || matches!(
            prev,
            '(' | '['
                | '{'
                | '（'
                | '【'
                | '「'
                | '，'
                | '、'
                | '：'
                | '；'
                | '。'
                | ','
                | ':'
                | ';'
        )
}

fn try_parse_tag(src: &str, hash_pos: usize, end: usize) -> Option<(usize, String)> {
    let body_start = hash_pos + 1;
    if body_start >= end {
        return None;
    }
    let slice = &src[body_start..end];
    let first = slice.chars().next()?;
    if first == '/' || first == '#' || first.is_whitespace() {
        return None;
    }

    let mut len = 0usize;
    let mut prev_slash = false;
    for (idx, ch) in slice.char_indices() {
        let valid = ch.is_alphabetic() || ch.is_numeric() || matches!(ch, '_' | '-' | '/');
        if !valid {
            break;
        }
        if ch == '/' && prev_slash {
            // Stop before consecutive `//`.
            break;
        }
        prev_slash = ch == '/';
        len = idx + ch.len_utf8();
    }

    let mut tag_body = &slice[..len];
    while let Some(stripped) = tag_body.strip_suffix('/') {
        tag_body = stripped;
    }
    if tag_body.is_empty() || !tag_body.chars().any(char::is_alphabetic) {
        return None;
    }
    Some((body_start + tag_body.len(), tag_body.to_string()))
}
