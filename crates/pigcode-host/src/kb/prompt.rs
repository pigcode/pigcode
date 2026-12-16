//! Concise run system-prompt Knowledge Base manifest builder and structured `@kb:`/`@note:`/
//! `@folder:`/`@tag:`/`@type:` reference hint parser (`research/knowledge-base.md` §6.1).
//!
//! Strict invariants:
//! - Injected ONLY when `VisibleKBs(run)` is non-empty (zero noise when no KB is visible).
//! - Same-host scope isolation: lists ONLY `{ global_enabled = 1 } ∪ MountedKBs(thread.project_id)`.
//! - NEVER injects note bodies or host absolute filesystem paths (`root_path`).

use std::collections::HashSet;

use pigcode_protocol::domain::ThreadId;
use pigcode_protocol::kb::{KbAgentPolicy, KbId, KbTurnRef, KbTypeListParams};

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

pub use pigcode_protocol::kb::KbReferenceKind as KbMentionKind;

/// Raw `@kb:` / `@note:` / `@folder:` / `@tag:` / `@type:` token extracted from user prompt text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KbPromptMention {
    pub malformed: bool,
    pub kb_id: Option<String>,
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
    let mut seen = HashSet::new();
    let bytes = user_prompt.as_bytes();
    let mut idx = 0usize;

    while idx < bytes.len() {
        if bytes[idx] != b'@' {
            idx += 1;
            continue;
        }
        // Keep email-like strings intact, while allowing 请看@note:部署，核对一下.
        if idx > 0 {
            let prev = user_prompt[..idx].chars().next_back().unwrap_or(' ');
            if prev.is_ascii_alphanumeric() || prev == '_' || prev == '.' {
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
        let val_slice = &user_prompt[val_start..];
        let mut malformed = false;
        let quote = match val_slice.chars().next() {
            Some(q @ ('"' | '\'')) => Some((q, q)),
            Some('“') => Some(('“', '”')),
            Some('‘') => Some(('‘', '’')),
            _ => None,
        };
        let (raw_val, consumed_bytes) = if let Some((open, close)) = quote {
            let after_quote = &val_slice[open.len_utf8()..];
            if let Some(end) = after_quote.find(close) {
                (
                    &after_quote[..end],
                    open.len_utf8() + end + close.len_utf8(),
                )
            } else {
                malformed = true;
                let end = find_token_end(after_quote);
                (&after_quote[..end], open.len_utf8() + end)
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

        let raw_end = (val_start + consumed_bytes).min(user_prompt.len());
        // Older desktop clients printed a library ID next to the token. Treat
        // it only as a narrowing hint within this project's visibility set.
        let mut skip = 0;
        let kb_id = user_prompt[raw_end..].strip_prefix(" (kbId=").map(|v| {
            let (id, tail) = v.split_at(v.find([',', ')']).unwrap_or(v.len()));
            let expected = match kind {
                KbMentionKind::Note => Some("relPath"),
                KbMentionKind::Folder => Some("folderPrefix"),
                KbMentionKind::Type => Some("noteType"),
                _ => None,
            };
            let suffix = match expected {
                Some(field) if !tail.starts_with(')') => format!(", {field}={normalized})"),
                _ => ")".to_owned(),
            };
            if id.is_empty() || !tail.starts_with(&suffix) {
                malformed = true;
            } else {
                skip = " (kbId=".len() + id.len() + suffix.len();
            }
            id.to_owned()
        });
        malformed |= normalized.is_empty();
        if seen.insert((kind, normalized.clone(), kb_id.clone(), malformed)) {
            out.push(KbPromptMention {
                malformed,
                kb_id,
                kind,
                raw: user_prompt[idx..raw_end].trim().to_owned(),
                value: normalized,
            });
            if out.len() > MAX_PROMPT_MENTION_HINTS {
                break;
            }
        }

        idx = raw_end + skip;
    }

    out
}

fn find_token_end(s: &str) -> usize {
    s.find(|ch: char| ch.is_whitespace() || "，。！？、；：（）【】“”‘’".contains(ch))
        .unwrap_or(s.len())
}

/// The compatibility caption is only for the local transcript. Structured
/// choices carry the authoritative identity, including after a rename.
pub(crate) fn turn_body<'a>(text: &'a str, choices: &[KbTurnRef]) -> &'a str {
    if !choices.is_empty()
        && let Some(caption) = text.strip_prefix("[知识库引用: ")
        && let Some((_, body)) = caption.split_once("] 请使用内置知识库工具按需读取上述引用内容。")
    {
        return body.strip_prefix('\n').unwrap_or(body);
    }
    text
}

/// Pin a hand-typed name once, before the run enters a queue. Do not search
/// again at dispatch: a newly-created namesake must never take its place.
pub(crate) async fn bind_turn_references(
    manager: &KnowledgeBaseManager,
    thread: &ThreadId,
    prompt: &str,
    choices: &[KbTurnRef],
) -> Result<Vec<KbTurnRef>, KbManagerError> {
    let typed = parse_kb_prompt_mentions(turn_body(prompt, choices));
    if choices.is_empty() && typed.is_empty() {
        return Ok(Vec::new());
    }
    if choices.len() + typed.len() > MAX_PROMPT_MENTION_HINTS {
        return Err(KbManagerError::InvalidParams(format!(
            "单次最多引用 {MAX_PROMPT_MENTION_HINTS} 项，请减少引用。"
        )));
    }
    let visible = manager.visible_kbs_for_thread(Some(thread)).await?;
    let mut bound = Vec::new();
    for selected in choices {
        if !visible.iter().any(|e| e.record.id == selected.kb_id.0) {
            return Err(unavailable());
        }
        let item = manager.check_reference(selected).await?;
        if !bound.contains(&item) {
            bound.push(item);
        }
    }
    for token in typed {
        if token.malformed {
            return Err(KbManagerError::InvalidParams(
                "引用格式不完整或路径不一致，请重新选择。".into(),
            ));
        }
        let mut hits = Vec::new();
        for e in &visible {
            if token.kb_id.as_ref().is_some_and(|id| id != &e.record.id) {
                continue;
            }
            let id = KbId(e.record.id.clone());
            for hit in manager
                .reference_candidates(&id, token.kind, &token.value)
                .await?
            {
                hits.push((&e.record.name, hit));
            }
        }
        if hits.len() > 1 {
            let options = hits
                .iter()
                .take(6)
                .map(|(name, r)| format!("{name} · {}", r.value))
                .collect::<Vec<_>>()
                .join("，");
            return Err(KbManagerError::InvalidParams(format!(
                "引用有多个匹配，请从 @ 列表选择：{options}"
            )));
        }
        let (_, item) = hits.pop().ok_or_else(unavailable)?;
        let item = manager.check_reference(&item).await?;
        if !bound.contains(&item) {
            bound.push(item);
        }
    }
    Ok(bound)
}

fn unavailable() -> KbManagerError {
    KbManagerError::InvalidParams(
        "找不到唯一且可见的知识库引用，请核对主机、项目和路径，重新选择或移除引用。".into(),
    )
}

fn hint(r: &KbTurnRef) -> ResolvedKbMentionHint {
    let id = &r.kb_id.0;
    let value = &r.value;
    // JSON-quote every value, including names with quotes, spaces or newlines.
    let tool_hint = match r.kind {
        KbMentionKind::Note => {
            let mut args = serde_json::json!({"kbId":id,"noteKey":r.note_key});
            if let Some(a) = &r.anchor {
                args["anchor"] = serde_json::json!(a);
                args["mode"] = serde_json::json!("excerpt");
                if let Some(digest) = &r.content_sha256 {
                    args["contentSha256"] = serde_json::json!(digest);
                }
            }
            format!("kb_read_note({args})")
        }
        KbMentionKind::Kb => format!("kb_search({})", serde_json::json!({"kbId":id})),
        KbMentionKind::Folder => format!(
            "kb_search({})",
            serde_json::json!({"kbId":id,"folderPrefix":value})
        ),
        KbMentionKind::Tag => format!(
            "kb_search({})",
            serde_json::json!({"kbId":id,"tags":[value]})
        ),
        KbMentionKind::Type => format!(
            "kb_search({})",
            serde_json::json!({"kbId":id,"noteTypes":[value]})
        ),
    };
    ResolvedKbMentionHint {
        kind: r.kind,
        raw: format!("@{}:{}", r.kind.as_str(), value),
        value: value.clone(),
        kb_id: Some(id.clone()),
        rel_path: matches!(r.kind, KbMentionKind::Note | KbMentionKind::Folder)
            .then(|| value.clone()),
        note_key: r.note_key.clone(),
        tool_hint,
    }
}

/// Build a compact manifest without preloading note bodies into Agent prompts.
pub async fn prepare_run_kb_context(
    manager: &KnowledgeBaseManager,
    thread_id: &ThreadId,
    user_prompt: &str,
) -> Result<(Vec<KbManifestEntry>, Vec<ResolvedKbMentionHint>), KbManagerError> {
    let mut bound = bind_turn_references(manager, thread_id, user_prompt, &[]).await?;
    prepare_bound_context(manager, thread_id, &mut bound).await
}

pub(crate) async fn prepare_bound_context(
    manager: &KnowledgeBaseManager,
    thread_id: &ThreadId,
    refs: &mut [KbTurnRef],
) -> Result<(Vec<KbManifestEntry>, Vec<ResolvedKbMentionHint>), KbManagerError> {
    let visible = manager.visible_kbs_for_thread(Some(thread_id)).await?;
    let mut hints = Vec::with_capacity(refs.len());
    for r in refs.iter_mut() {
        if !visible.iter().any(|e| e.record.id == r.kb_id.0) {
            return Err(unavailable());
        }
        *r = manager.check_reference(r).await?;
        hints.push(hint(r));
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

    Ok((entries, hints))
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
    fn chinese_references_do_not_need_surrounding_spaces() {
        let refs =
            parse_kb_prompt_mentions("请看@note:部署，核对@note:“手册/安装 说明.md”！a@note:mail");
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].value, "部署");
        assert_eq!(refs[1].value, "手册/安装 说明.md");
        assert!(refs.iter().all(|m| !m.malformed));
        for text in [
            "请看@note:",
            "@tag:#",
            "@note: 说明",
            "@note:“”",
            "@note:‘缺右引号",
        ] {
            assert!(parse_kb_prompt_mentions(text)[0].malformed, "{text}");
        }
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
