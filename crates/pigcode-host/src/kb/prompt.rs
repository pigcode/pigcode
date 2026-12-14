//! Concise run system-prompt Knowledge Base manifest builder and structured `@kb:`/`@note:`/
//! `@folder:`/`@tag:`/`@type:` reference hint parser (`research/knowledge-base.md` §6.1).
//!
//! Strict invariants:
//! - Injected ONLY when `VisibleKBs(run)` is non-empty (zero noise when no KB is visible).
//! - Same-host scope isolation: lists ONLY `{ global_enabled = 1 } ∪ MountedKBs(thread.project_id)`.
//! - NEVER injects note bodies or host absolute filesystem paths (`root_path`).

use std::collections::HashSet;

use pigcode_protocol::domain::ThreadId;
use pigcode_protocol::kb::{KbAgentPolicy, KbId, KbSearchQuery, KbTypeListParams};

use super::manager::{KbManagerError, KnowledgeBaseManager};

/// Maximum description length included per Knowledge Base entry in the manifest block.
const MAX_KB_DESCRIPTION_CHARS: usize = 160;

/// Maximum number of resolved `@` mention hints attached to a single turn prompt.
const MAX_PROMPT_MENTION_HINTS: usize = 16;

/// Compact manifest metadata for one Knowledge Base visible to a run (zero note bodies!).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KbManifestEntry {
    pub kb_id: String,
    pub name: String,
    pub description: String,
    pub effective_policy: KbAgentPolicy,
    pub note_types: Vec<String>,
}

/// Kind of structured `@` Knowledge Base mention parsed from a user prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KbMentionKind {
    Kb,
    Note,
    Folder,
    Tag,
    Type,
}

impl KbMentionKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Kb => "kb",
            Self::Note => "note",
            Self::Folder => "folder",
            Self::Tag => "tag",
            Self::Type => "type",
        }
    }
}

/// Raw `@kb:` / `@note:` / `@folder:` / `@tag:` / `@type:` token extracted from user prompt text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KbPromptMention {
    pub kind: KbMentionKind,
    pub raw: String,
    pub value: String,
}

/// Metadata-only resolved mention hint (NEVER carries note body text or host absolute paths!).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedKbMentionHint {
    pub kind: KbMentionKind,
    pub raw: String,
    pub value: String,
    pub kb_id: Option<String>,
    pub rel_path: Option<String>,
    pub note_key: Option<String>,
    pub tool_hint: String,
}

/// Parses structured `@kb:<val>`, `@note:<val>`, `@folder:<val>`, `@tag:<val>`, and `@type:<val>`
/// reference hints from `user_prompt`, supporting both unquoted tokens and `"quoted values"`.
#[must_use]
pub fn parse_kb_prompt_mentions(user_prompt: &str) -> Vec<KbPromptMention> {
    let mut out = Vec::new();
    let mut seen: HashSet<(KbMentionKind, String)> = HashSet::new();
    let bytes = user_prompt.as_bytes();
    let mut idx = 0usize;

    while idx < bytes.len() {
        if bytes[idx] != b'@' {
            idx += 1;
            continue;
        }
        // Reject mid-word `@` (e.g. email addresses `foo@note:bar`).
        if idx > 0 {
            let prev = user_prompt[..idx].chars().next_back().unwrap_or(' ');
            if prev.is_alphanumeric() || prev == '_' || prev == '.' {
                idx += 1;
                continue;
            }
        }

        let rest = &user_prompt[idx + 1..];
        let matched = [
            ("kb:", KbMentionKind::Kb),
            ("note:", KbMentionKind::Note),
            ("folder:", KbMentionKind::Folder),
            ("tag:", KbMentionKind::Tag),
            ("type:", KbMentionKind::Type),
        ]
        .into_iter()
        .find_map(|(prefix, kind)| {
            if rest.len() >= prefix.len()
                && rest.is_char_boundary(prefix.len())
                && rest[..prefix.len()].eq_ignore_ascii_case(prefix)
            {
                Some((prefix.len(), kind))
            } else {
                None
            }
        });

        let Some((prefix_len, kind)) = matched else {
            idx += 1;
            continue;
        };

        let val_start = idx + 1 + prefix_len;
        if val_start >= user_prompt.len() {
            break;
        }

        let val_slice = &user_prompt[val_start..];
        let (raw_val, consumed_bytes) = if let Some(after_quote) = val_slice.strip_prefix('"') {
            if let Some(close_rel) = after_quote.find('"') {
                (&after_quote[..close_rel], 1 + close_rel + 1)
            } else {
                let end = find_token_end(after_quote);
                (&after_quote[..end], 1 + end)
            }
        } else if let Some(after_quote) = val_slice.strip_prefix('\'') {
            if let Some(close_rel) = after_quote.find('\'') {
                (&after_quote[..close_rel], 1 + close_rel + 1)
            } else {
                let end = find_token_end(after_quote);
                (&after_quote[..end], 1 + end)
            }
        } else {
            let end = find_token_end(val_slice);
            let raw_tok = &val_slice[..end];
            let trimmed = raw_tok.trim_end_matches([
                ',', ';', ')', ']', '}', '!', '?', '。', '，', '；', '、', '）', '】',
            ]);
            // Only strip trailing `.` when it isn't part of `.md`
            let cleaned =
                if trimmed.ends_with('.') && !trimmed.to_ascii_lowercase().ends_with(".md") {
                    trimmed.trim_end_matches('.')
                } else {
                    trimmed
                };
            (cleaned, end)
        };

        let normalized = match kind {
            KbMentionKind::Tag => raw_val.trim().trim_start_matches('#').to_owned(),
            KbMentionKind::Folder => raw_val.trim().trim_matches('/').to_owned(),
            _ => raw_val.trim().to_owned(),
        };

        if !normalized.is_empty() && seen.insert((kind, normalized.clone())) {
            let raw_end = (val_start + consumed_bytes).min(user_prompt.len());
            out.push(KbPromptMention {
                kind,
                raw: user_prompt[idx..raw_end].trim().to_owned(),
                value: normalized,
            });
            if out.len() >= MAX_PROMPT_MENTION_HINTS {
                break;
            }
        }

        idx = val_start + consumed_bytes.max(1);
    }

    out
}

fn find_token_end(s: &str) -> usize {
    s.find(|ch: char| ch.is_whitespace()).unwrap_or(s.len())
}

/// Builds the concise visible Knowledge Base manifest and resolves any `@kb:`/`@note:`/`@folder:`/
/// `@tag:`/`@type:` mentions strictly within `VisibleKBs(run)` (NEVER reading or leaking note bodies).
pub async fn prepare_run_kb_context(
    manager: &KnowledgeBaseManager,
    thread_id: &ThreadId,
    user_prompt: &str,
) -> Result<(Vec<KbManifestEntry>, Vec<ResolvedKbMentionHint>), KbManagerError> {
    let visible = manager.visible_kbs_for_thread(Some(thread_id)).await?;
    if visible.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    let mut entries = Vec::with_capacity(visible.len());
    for item in visible {
        let kb_id = KbId(item.record.id.clone());
        let mut note_types: Vec<String> = manager
            .list_types(KbTypeListParams {
                kb_id: kb_id.clone(),
            })
            .await
            .map(|r| r.types.into_iter().map(|t| t.slug).collect())
            .unwrap_or_default();
        note_types.sort();
        note_types.dedup();

        entries.push(KbManifestEntry {
            kb_id: item.record.id,
            name: item.record.name,
            description: truncate_single_line(&item.record.description, MAX_KB_DESCRIPTION_CHARS),
            effective_policy: item.effective_policy,
            note_types,
        });
    }

    entries.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.kb_id.cmp(&b.kb_id)));

    let visible_ids: Vec<KbId> = entries.iter().map(|e| KbId(e.kb_id.clone())).collect();
    let parsed_mentions = parse_kb_prompt_mentions(user_prompt);
    let mut resolved_hints = Vec::with_capacity(parsed_mentions.len());

    for mention in parsed_mentions {
        let hint = match mention.kind {
            KbMentionKind::Kb => {
                let matched = entries.iter().find(|e| {
                    e.kb_id == mention.value || e.name.eq_ignore_ascii_case(&mention.value)
                });
                ResolvedKbMentionHint {
                    kind: mention.kind,
                    raw: mention.raw,
                    value: mention.value.clone(),
                    kb_id: matched.map(|e| e.kb_id.clone()),
                    rel_path: None,
                    note_key: None,
                    tool_hint: match matched {
                        Some(e) => format!("Use kb_search(kbId=\"{}\") or kb_query_view", e.kb_id),
                        None => "Call kb_list to inspect visible KBs".to_owned(),
                    },
                }
            }
            KbMentionKind::Note => {
                let mut found: Option<(String, String, String)> = None;
                // Metadata-only lookup across visible KBs (never reads body).
                if let Ok(search_res) = manager
                    .search_in_kbs(
                        &visible_ids,
                        &KbSearchQuery {
                            text: Some(mention.value.clone()),
                            limit: Some(5),
                            ..KbSearchQuery::default()
                        },
                    )
                    .await
                {
                    let val_lower = mention.value.to_lowercase();
                    let best = search_res
                        .hits
                        .iter()
                        .find(|h| {
                            h.note.rel_path.eq_ignore_ascii_case(&mention.value)
                                || h.note.note_key == mention.value
                                || h.note.title.to_lowercase() == val_lower
                        })
                        .or_else(|| search_res.hits.first());
                    if let Some(hit) = best {
                        found = Some((
                            hit.kb_id.0.clone(),
                            hit.note.rel_path.clone(),
                            hit.note.note_key.clone(),
                        ));
                    }
                }
                match found {
                    Some((kb_id, rel_path, note_key)) => ResolvedKbMentionHint {
                        kind: mention.kind,
                        raw: mention.raw,
                        value: mention.value,
                        kb_id: Some(kb_id.clone()),
                        rel_path: Some(rel_path.clone()),
                        note_key: Some(note_key),
                        tool_hint: format!(
                            "Call kb_read_note(kbId=\"{kb_id}\", relPath=\"{rel_path}\")"
                        ),
                    },
                    None => ResolvedKbMentionHint {
                        kind: mention.kind,
                        raw: mention.raw,
                        value: mention.value.clone(),
                        kb_id: None,
                        rel_path: None,
                        note_key: None,
                        tool_hint: format!(
                            "Call kb_search(text=\"{}\") to locate note",
                            mention.value
                        ),
                    },
                }
            }
            KbMentionKind::Folder => ResolvedKbMentionHint {
                kind: mention.kind,
                raw: mention.raw,
                value: mention.value.clone(),
                kb_id: None,
                rel_path: Some(mention.value.clone()),
                note_key: None,
                tool_hint: format!("Call kb_search(folderPrefix=\"{}\")", mention.value),
            },
            KbMentionKind::Tag => ResolvedKbMentionHint {
                kind: mention.kind,
                raw: mention.raw,
                value: mention.value.clone(),
                kb_id: None,
                rel_path: None,
                note_key: None,
                tool_hint: format!("Call kb_search(tags=[\"{}\"])", mention.value),
            },
            KbMentionKind::Type => ResolvedKbMentionHint {
                kind: mention.kind,
                raw: mention.raw,
                value: mention.value.clone(),
                kb_id: None,
                rel_path: None,
                note_key: None,
                tool_hint: format!("Call kb_search(noteTypes=[\"{}\"])", mention.value),
            },
        };
        resolved_hints.push(hint);
    }

    Ok((entries, resolved_hints))
}

/// Formats a compact, deterministic `<knowledge_bases>` manifest block prepended ahead of
/// `user_prompt` ONLY when `entries` is non-empty.
///
/// Guarantees zero note body leakage and returns `user_prompt` verbatim when `entries.is_empty()`.
#[must_use]
pub fn format_turn_prompt_with_kb_manifest(
    user_prompt: &str,
    entries: &[KbManifestEntry],
    mentions: &[ResolvedKbMentionHint],
) -> String {
    if entries.is_empty() {
        return user_prompt.to_owned();
    }

    let mut out = String::new();
    out.push_str("<knowledge_bases>\n");
    out.push_str(
        "<!-- Visible same-host Knowledge Bases (manifest only; note bodies are NEVER preloaded). \
         Read on demand via MCP tools: kb_list, kb_search, kb_read_note, kb_graph_neighbors, kb_query_view. \
         When effectivePolicy != read_only, write via kb_write_note, kb_propose_batch (multi-note atomic ChangeSet), \
         kb_rename_note, kb_delete_note (soft-delete to trash; always requires approval), or kb_upsert_schema (always requires approval). -->\n",
    );

    for entry in entries {
        let policy_str = match entry.effective_policy {
            KbAgentPolicy::ReadOnly => "read_only",
            KbAgentPolicy::ApprovalWrite => "approval_write",
            KbAgentPolicy::AutoWrite => "auto_write",
        };
        let escaped_id = escape_xml_attr(&entry.kb_id);
        let escaped_name = escape_xml_attr(&entry.name);
        let escaped_types = escape_xml_attr(&entry.note_types.join(","));
        let escaped_desc = escape_xml_text(&entry.description);

        out.push_str(&format!(
            "<kb kbId=\"{escaped_id}\" name=\"{escaped_name}\" effectivePolicy=\"{policy_str}\""
        ));
        if !escaped_types.is_empty() {
            out.push_str(&format!(" noteTypes=\"{escaped_types}\""));
        }
        if escaped_desc.is_empty() {
            out.push_str(" />\n");
        } else {
            out.push_str(&format!(">{escaped_desc}</kb>\n"));
        }
    }

    if !mentions.is_empty() {
        out.push_str("<kb_mentions>\n");
        for m in mentions {
            out.push_str(&format!(
                "<mention kind=\"{}\" value=\"{}\"",
                m.kind.as_str(),
                escape_xml_attr(&m.value)
            ));
            if let Some(ref kb_id) = m.kb_id {
                out.push_str(&format!(" kbId=\"{}\"", escape_xml_attr(kb_id)));
            }
            if let Some(ref rel) = m.rel_path {
                out.push_str(&format!(" relPath=\"{}\"", escape_xml_attr(rel)));
            }
            if let Some(ref key) = m.note_key {
                out.push_str(&format!(" noteKey=\"{}\"", escape_xml_attr(key)));
            }
            out.push_str(&format!(" hint=\"{}\" />\n", escape_xml_attr(&m.tool_hint)));
        }
        out.push_str("</kb_mentions>\n");
    }

    out.push_str("</knowledge_bases>\n\n");
    out.push_str(user_prompt);
    out
}

fn truncate_single_line(text: &str, max_chars: usize) -> String {
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn escape_xml_attr(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '"' => escaped.push_str("&quot;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn escape_xml_text(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_kb_prompt_mentions_extracts_all_five_kinds_cleanly() {
        let prompt = "Please check @kb:eng-kb and @note:adr/0003-kb-format.md, \
                      also @note:\"Architecture Decisions\" in @folder:adr/ \
                      with @tag:#architecture/kb and @type:adr. Ignore user@note:example.com.";
        let parsed = parse_kb_prompt_mentions(prompt);
        assert_eq!(parsed.len(), 6);
        assert_eq!(parsed[0].kind, KbMentionKind::Kb);
        assert_eq!(parsed[0].value, "eng-kb");
        assert_eq!(parsed[1].kind, KbMentionKind::Note);
        assert_eq!(parsed[1].value, "adr/0003-kb-format.md");
        assert_eq!(parsed[2].kind, KbMentionKind::Note);
        assert_eq!(parsed[2].value, "Architecture Decisions");
        assert_eq!(parsed[3].kind, KbMentionKind::Folder);
        assert_eq!(parsed[3].value, "adr");
        assert_eq!(parsed[4].kind, KbMentionKind::Tag);
        assert_eq!(parsed[4].value, "architecture/kb");
        assert_eq!(parsed[5].kind, KbMentionKind::Type);
        assert_eq!(parsed[5].value, "adr");
    }

    #[test]
    fn format_turn_prompt_noop_when_no_visible_kbs() {
        let prompt = "Just fix the failing unit test.";
        let out = format_turn_prompt_with_kb_manifest(prompt, &[], &[]);
        assert_eq!(out, prompt);
    }

    #[test]
    fn format_turn_prompt_emits_compact_manifest_without_note_bodies() {
        let entries = vec![KbManifestEntry {
            kb_id: "kb_01TEST".to_owned(),
            name: "Engineering KB".to_owned(),
            description: "Architecture decisions".to_owned(),
            effective_policy: KbAgentPolicy::ApprovalWrite,
            note_types: vec!["adr".to_owned(), "spec".to_owned()],
        }];
        let mentions = vec![ResolvedKbMentionHint {
            kind: KbMentionKind::Note,
            raw: "@note:adr/0003.md".to_owned(),
            value: "adr/0003.md".to_owned(),
            kb_id: Some("kb_01TEST".to_owned()),
            rel_path: Some("adr/0003.md".to_owned()),
            note_key: Some("nt_01TEST".to_owned()),
            tool_hint: "Call kb_read_note(kbId=\"kb_01TEST\", relPath=\"adr/0003.md\")".to_owned(),
        }];
        let out =
            format_turn_prompt_with_kb_manifest("Review @note:adr/0003.md", &entries, &mentions);
        assert!(out.starts_with("<knowledge_bases>\n"));
        assert!(out.contains("kbId=\"kb_01TEST\""));
        assert!(out.contains("effectivePolicy=\"approval_write\""));
        assert!(out.contains("noteTypes=\"adr,spec\""));
        assert!(out.contains("<kb_mentions>"));
        assert!(out.ends_with("Review @note:adr/0003.md"));
    }
}
