//! Compact read-only excerpts for search, source references and checklists.
//! Links are rendered from parsed label ranges, never written back to disk.
use crate::{ByteRange, InlineNode, parse_inline, split_trailing_block_id};

fn append_inline(out: &mut String, src: &str, window: ByteRange, parts: &[InlineNode]) {
    let mut start = window.start;
    for part in parts {
        let range = part.range();
        if range.start < start || range.end > window.end {
            continue;
        }
        out.push_str(&src[start..range.start]);
        match part {
            InlineNode::Wikilink { target, alias, .. }
            | InlineNode::Embed { target, alias, .. } => {
                let label = alias
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| target.rsplit('/').next().unwrap_or(target));
                out.push_str(label);
            }
            InlineNode::Bold {
                content_range,
                children,
                ..
            }
            | InlineNode::Italic {
                content_range,
                children,
                ..
            }
            | InlineNode::Highlight {
                content_range,
                children,
                ..
            }
            | InlineNode::Strikethrough {
                content_range,
                children,
                ..
            }
            | InlineNode::Link {
                label_range: content_range,
                children,
                ..
            } => append_inline(out, src, *content_range, children),
            InlineNode::InlineCode { content_range, .. }
            | InlineNode::InlineMath { content_range, .. } => {
                out.push_str(&src[content_range.start..content_range.end])
            }
            InlineNode::EscapedChar { ch, .. } => out.push(*ch),
            _ => out.push_str(&src[range.start..range.end]),
        }
        start = range.end;
    }
    out.push_str(&src[start..window.end]);
}

#[must_use]
pub fn excerpt(raw: &str) -> String {
    let raw = split_trailing_block_id(raw).map_or(raw, |(body, _)| body);
    let (prefix, raw) = if let Some(task) = raw.strip_prefix("- [ ] ") {
        ("☐ ", task)
    } else if let Some(task) = raw
        .strip_prefix("- [x] ")
        .or_else(|| raw.strip_prefix("- [X] "))
    {
        ("☑ ", task)
    } else {
        ("", raw)
    };
    let mut out = String::with_capacity(prefix.len() + raw.len());
    out.push_str(prefix);
    let window = ByteRange {
        start: 0,
        end: raw.len(),
    };
    let parts = parse_inline(raw, window);
    append_inline(&mut out, raw, window, &parts);
    out
}

fn best_line<'a>(body: &'a str, terms: &[String]) -> &'a str {
    let mut best = "";
    let mut weight = 0;
    for line in body.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if best.is_empty() {
            best = line;
        }
        if terms.is_empty() {
            break;
        }
        let folded = line.to_lowercase();
        let count = terms
            .iter()
            .filter(|term| folded.contains(term.as_str()))
            .count();
        if count > weight {
            best = line;
            weight = count;
        }
        if weight == terms.len() {
            break;
        }
    }
    best
}

/// Find the first match in source coordinates, including lowercase expansions
/// such as capital I with dot. Never split a UTF-8 codepoint.
fn first_hit(src: &str, terms: &[String]) -> usize {
    let lower = src.to_lowercase();
    let Some(folded) = terms.iter().filter_map(|t| lower.find(t)).min() else {
        return 0;
    };
    if lower.len() == src.len() && src.is_char_boundary(folded) {
        return folded;
    }
    let mut at = 0;
    for (index, c) in src.char_indices() {
        at += c.to_lowercase().map(char::len_utf8).sum::<usize>();
        if at > folded {
            return index;
        }
    }
    0
}

pub(crate) fn search(body: &str, title: &str, terms: &[String]) -> String {
    let line = best_line(body, terms);
    if line.is_empty() {
        return title.to_owned();
    }
    let mut text = line;
    if let Some((marks, rest)) = line.split_once(' ')
        && marks.len() <= 6
        && marks.bytes().all(|c| c == b'#')
    {
        text = rest.trim_start();
    }
    // Bound the parser's input for minified sources and huge single lines.
    let (start, end) = if text.len() <= 4096 {
        (0, text.len())
    } else {
        let at = first_hit(text, terms);
        (
            text.floor_char_boundary(at.saturating_sub(1024)),
            text.floor_char_boundary((at + 2048).min(text.len())),
        )
    };
    let plain = excerpt(&text[start..end]);
    if plain.is_empty() {
        return title.to_owned();
    }
    if start == 0 && end == text.len() && plain.chars().take(91).count() <= 90 {
        return plain;
    }
    let hit = first_hit(&plain, terms);
    let left = plain[..hit]
        .char_indices()
        .rev()
        .nth(18)
        .map_or(0, |(i, _)| i);
    let right = plain[left..]
        .char_indices()
        .nth(90)
        .map_or(plain.len(), |(i, _)| left + i);
    let cut = &plain[left..right];
    let mut result = String::new();
    if start > 0 || left > 0 {
        result.push('…');
    }
    result.push_str(cut.trim());
    if end < text.len() || right < plain.len() {
        result.push('…');
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn previews_prioritize_a_matching_line_over_markup_and_partial_hits() {
        let body = "## 复现\n\n地铁站\n\n- [ ] 在地铁里写完**最后一句**，核对 [[手册/发布|验收条件]]。 ^t1\n\n## 原因";
        assert_eq!(
            search(body, "流程", &["地铁".into(), "最后一句".into()]),
            "☐ 在地铁里写完最后一句，核对 验收条件。"
        );
        assert_eq!(search(body, "流程", &["复现".into()]), "复现");
        assert_eq!(
            excerpt("用 [**说明**](<文件 1.md>) 复查 #发布"),
            "用 说明 复查 #发布"
        );
        assert_eq!(excerpt("写下 [[没写完的内容"), "写下 [[没写完的内容");
    }
    #[test]
    fn unicode_and_long_unbroken_lines_keep_the_match_visible() {
        let sample = format!("{}📌关键字{}", "İ中".repeat(2800), "abc".repeat(1300));
        let text = search(&sample, "内容", &["关键字".into()]);
        assert!(
            text.contains("📌关键字") && text.chars().count() <= 92,
            "{text}"
        );
    }
}
