//! Bidirectional UTF-8 byte offset mapping between authored Markdown source and Rune's
//! displayed string under `El::conceal` and `El::replace_ranges`.
//!
//! Mirrors `rune_text::CaseSource::project` canonicalization and precedence rules so clicking an
//! inactive static `text`/`rich` block (`Tx::text_offset_at`) lands on the exact authored UTF-8
//! byte offset in a single frame.

use std::ops::Range;

/// Canonical active transform applied to an authored UTF-8 range `start..end`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveTransform {
    src_start: usize,
    src_end: usize,
    disp_start: usize,
    disp_end: usize,
    is_concealed: bool,
}

/// Exact mapping between authored UTF-8 bytes and displayed UTF-8 bytes for one block.
#[derive(Debug, Clone, Default)]
pub struct DisplayMapper {
    src_len: usize,
    disp_len: usize,
    transforms: Vec<ActiveTransform>,
}

impl DisplayMapper {
    /// Builds a canonical `DisplayMapper` matching Rune's `CaseSource::project` semantics:
    /// - Ranges are clamped to UTF-8 char boundaries of `source`.
    /// - Concealed ranges are sorted, merged, and take precedence over overlapping replacements.
    /// - Replacements are sorted stably by `(start, end)` with overlapping later entries skipped.
    /// - Empty replacements behave as concealed ranges.
    #[must_use]
    pub fn build(
        source: &str,
        concealed: &[Range<usize>],
        replacements: &[(Range<usize>, String)],
    ) -> Self {
        let len = source.len();
        let canon_concealed = canonicalize_concealed(source, concealed);
        let canon_replacements = canonicalize_replacements(source, replacements);
        let merged = merge_transforms(&canon_concealed, &canon_replacements);

        let mut transforms = Vec::with_capacity(merged.len());
        let mut src_cursor = 0usize;
        let mut disp_cursor = 0usize;

        for (s, e, rep_len, is_concealed) in merged {
            let gap = s.saturating_sub(src_cursor);
            disp_cursor += gap;
            let disp_start = disp_cursor;
            disp_cursor += rep_len;
            transforms.push(ActiveTransform {
                src_start: s,
                src_end: e,
                disp_start,
                disp_end: disp_cursor,
                is_concealed,
            });
            src_cursor = e;
        }
        disp_cursor += len.saturating_sub(src_cursor);

        Self {
            src_len: len,
            disp_len: disp_cursor,
            transforms,
        }
    }

    /// Maps a displayed UTF-8 byte offset (from `Tx::text_offset_at` on a static `text`/`rich`
    /// element) back to the exact authored UTF-8 byte offset in `source`.
    ///
    /// For concealed ranges immediately preceding a visible character, resolves to the visible
    /// character's start (`src_end`) so clicking a formatted word lands cleanly inside/at the word
    /// rather than before its hidden syntax delimiter. For replacement units, snaps to the nearer
    /// side (`src_start` vs `src_end`).
    #[must_use]
    pub fn display_to_authored(&self, source: &str, display_offset: usize) -> usize {
        let d = display_offset.min(self.disp_len);
        let mut src_cursor = 0usize;
        let mut disp_cursor = 0usize;

        for tr in &self.transforms {
            let plain_len = tr.src_start.saturating_sub(src_cursor);
            let plain_disp_end = disp_cursor + plain_len;

            if d < plain_disp_end {
                let raw = src_cursor + (d - disp_cursor);
                return clamp_char_boundary(source, raw);
            }
            if d == plain_disp_end {
                if tr.is_concealed {
                    // When clicking directly on the boundary where a concealed syntax prefix sits
                    // (e.g. clicking the start of `**bold**` or `# Heading`), advance past the
                    // concealed delimiter so the caret enters the content node and expands it.
                    src_cursor = tr.src_end;
                    disp_cursor = tr.disp_end;
                    continue;
                }
                return clamp_char_boundary(source, tr.src_start);
            }

            // Inside a non-empty replacement span (`tr.disp_start..tr.disp_end`).
            if d < tr.disp_end {
                let mid = tr.disp_start + (tr.disp_end - tr.disp_start) / 2;
                let raw = if d <= mid { tr.src_start } else { tr.src_end };
                return clamp_char_boundary(source, raw);
            }
            if d == tr.disp_end {
                src_cursor = tr.src_end;
                disp_cursor = tr.disp_end;
                continue;
            }

            src_cursor = tr.src_end;
            disp_cursor = tr.disp_end;
        }

        let raw = src_cursor + d.saturating_sub(disp_cursor);
        clamp_char_boundary(source, raw.min(self.src_len))
    }

    /// Maps an authored UTF-8 byte offset to its corresponding displayed UTF-8 byte offset.
    #[must_use]
    #[allow(dead_code)]
    pub fn authored_to_display(&self, authored_offset: usize) -> usize {
        let a = authored_offset.min(self.src_len);
        let mut src_cursor = 0usize;
        let mut disp_cursor = 0usize;

        for tr in &self.transforms {
            if a <= tr.src_start {
                return (disp_cursor + (a - src_cursor)).min(self.disp_len);
            }
            if a < tr.src_end {
                return tr.disp_start.min(self.disp_len);
            }
            src_cursor = tr.src_end;
            disp_cursor = tr.disp_end;
        }

        (disp_cursor + a.saturating_sub(src_cursor)).min(self.disp_len)
    }
}

#[must_use]
pub fn clamp_char_boundary(s: &str, offset: usize) -> usize {
    let mut i = offset.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn canonicalize_concealed(source: &str, ranges: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = ranges
        .iter()
        .filter_map(|r| {
            let s = clamp_char_boundary(source, r.start);
            let e = clamp_char_boundary(source, r.end);
            (s < e).then_some(s..e)
        })
        .collect();
    out.sort_unstable_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(out.len());
    for r in out {
        if let Some(last) = merged.last_mut()
            && r.start <= last.end
        {
            last.end = last.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    merged
}

fn canonicalize_replacements(
    source: &str,
    replacements: &[(Range<usize>, String)],
) -> Vec<(Range<usize>, usize)> {
    let mut out: Vec<(Range<usize>, usize)> = replacements
        .iter()
        .filter_map(|(r, rep)| {
            let s = clamp_char_boundary(source, r.start);
            let e = clamp_char_boundary(source, r.end);
            (s < e).then_some((s..e, rep.len()))
        })
        .collect();
    out.sort_by_key(|(r, _)| (r.start, r.end));
    let mut deduped: Vec<(Range<usize>, usize)> = Vec::with_capacity(out.len());
    let mut prev_end = 0usize;
    for (r, rep_len) in out {
        if !deduped.is_empty() && r.start < prev_end {
            continue;
        }
        prev_end = r.end;
        deduped.push((r, rep_len));
    }
    deduped
}

fn merge_transforms(
    concealed: &[Range<usize>],
    replacements: &[(Range<usize>, usize)],
) -> Vec<(usize, usize, usize, bool)> {
    // Concealed ranges take precedence over overlapping replacements.
    let mut raw: Vec<(usize, usize, usize, bool)> =
        Vec::with_capacity(concealed.len() + replacements.len());
    for c in concealed {
        raw.push((c.start, c.end, 0, true));
    }
    for (r, rep_len) in replacements {
        let overlaps_concealed = concealed
            .iter()
            .any(|c| c.start < r.end && r.start < c.end);
        if !overlaps_concealed {
            raw.push((r.start, r.end, *rep_len, *rep_len == 0));
        }
    }
    raw.sort_by_key(|&(s, e, _, _)| (s, e));

    let mut out: Vec<(usize, usize, usize, bool)> = Vec::with_capacity(raw.len());
    for (s, e, rep_len, is_concealed) in raw {
        if is_concealed
            && let Some(last) = out.last_mut()
            && last.3
            && s <= last.1
        {
            last.1 = last.1.max(e);
        } else {
            out.push((s, e, rep_len, is_concealed));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_display_offset_across_concealed_cjk_and_emoji() {
        let src = "你好 **世界🚀** 结束";
        let open_start = src.find("**").unwrap();
        let open_end = open_start + 2;
        let close_start = src.rfind("**").unwrap();
        let close_end = close_start + 2;
        let mapper = DisplayMapper::build(src, &[open_start..open_end, close_start..close_end], &[]);

        // Displayed string is "你好 世界🚀 结束".
        let disp_world = "你好 ".len();
        // Clicking at start of "世界🚀" advances past opening `**`.
        assert_eq!(mapper.display_to_authored(src, disp_world), open_end);

        let disp_after_emoji = "你好 世界🚀".len();
        assert_eq!(mapper.display_to_authored(src, disp_after_emoji), close_end);

        let disp_end = "你好 世界🚀 结束".len();
        assert_eq!(mapper.display_to_authored(src, disp_end), src.len());
    }

    #[test]
    fn maps_display_offset_across_wikilink_alias_replacement() {
        let src = "参考 [[adr/存储设计|存储层]] 结论";
        let link_start = src.find("[[").unwrap();
        let link_end = src.find("]]").unwrap() + 2;
        let alias = "存储层".to_owned();
        let mapper = DisplayMapper::build(src, &[], &[(link_start..link_end, alias.clone())]);

        let prefix_len = "参考 ".len();
        // Left edge of alias -> link start; right edge -> link end.
        assert_eq!(mapper.display_to_authored(src, prefix_len), link_start);
        assert_eq!(
            mapper.display_to_authored(src, prefix_len + alias.len()),
            link_end
        );
        assert_eq!(
            mapper.display_to_authored(src, prefix_len + alias.len() + " 结论".len()),
            src.len()
        );
    }
}
