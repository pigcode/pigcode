//! Deterministic session-to-note draft assembly for `kb.distill.preview` (`research/knowledge-base.md` §6.4).

use std::collections::BTreeMap;

use chrono::Local;
use pigcode_protocol::domain::{HostId, RunId};
use pigcode_protocol::kb::{
    KbDistillDraft, KbDistillPreviewParams, KbNoteSource, KbPropertyDiagnostic,
};
use serde_json::Value;

use crate::storage::{StorageError, StorageHandle, ThreadItem, ThreadItemKind};

/// Maximum characters included per extracted thread item in a distilled draft.
const MAX_ITEM_EXCERPT_CHARS: usize = 2_000;

/// Maximum total items included in a single deterministic preview draft.
const MAX_DISTILLED_ITEMS: usize = 32;

/// Assembles a deterministic [`KbDistillDraft`] from persisted thread history and items,
/// automatically attaching `source.{host_id, project_id, thread_id, run_id}` provenance.
pub async fn build_distill_preview(
    storage: &StorageHandle,
    host_id: HostId,
    params: &KbDistillPreviewParams,
    default_folder: Option<&str>,
    default_properties: BTreeMap<String, Value>,
    diagnostics: Vec<KbPropertyDiagnostic>,
) -> Result<KbDistillDraft, StorageError> {
    if params.thread_id.0.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "threadId must not be empty".to_owned(),
        ));
    }

    let thread = storage
        .get_thread(params.thread_id.clone())
        .await?
        .ok_or_else(|| StorageError::NotFound {
            entity: "thread",
            id: params.thread_id.0.clone(),
        })?;

    let all_items = storage.list_thread_items(params.thread_id.clone()).await?;
    let filtered: Vec<&ThreadItem> = all_items
        .iter()
        .filter(|item| match &params.run_id {
            Some(target_run) => item.run_id.as_ref() == Some(target_run),
            None => true,
        })
        .collect();

    let title = params
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            let t = thread.title.trim();
            (!t.is_empty()).then(|| t.to_owned())
        })
        .unwrap_or_else(|| "Distilled Session Note".to_owned());

    let date_prefix = Local::now().format("%Y-%m-%d").to_string();
    let slug = slugify_note_name(&title);
    let folder = default_folder
        .map(|f| f.trim().trim_matches('/'))
        .filter(|f| !f.is_empty())
        .unwrap_or("inbox");
    let suggested_rel_path = format!("{folder}/{date_prefix}-{slug}.md");

    let body = format_distill_body(params.instructions.as_deref(), &filtered);

    let effective_run_id: Option<RunId> = params.run_id.clone().or(thread.last_run_id);
    let source = KbNoteSource {
        host_id: Some(host_id),
        project_id: Some(thread.project_id),
        thread_id: Some(thread.id),
        run_id: effective_run_id,
    };

    Ok(KbDistillDraft {
        kb_id: params.kb_id.clone(),
        suggested_rel_path,
        title,
        note_type: params.note_type.clone(),
        tags: vec!["distilled".to_owned()],
        properties: default_properties,
        body,
        source,
        diagnostics,
    })
}

fn format_distill_body(instructions: Option<&str>, items: &[&ThreadItem]) -> String {
    let mut out = String::new();

    if let Some(instr) = instructions.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str("> [!note] Focus\n> ");
        out.push_str(&instr.replace('\n', "\n> "));
        out.push('\n');
    }

    let mut prompts = Vec::new();
    let mut takeaways = Vec::new();
    let mut touched_files = Vec::new();

    for item in items.iter().take(MAX_DISTILLED_ITEMS) {
        let text = item.text.trim();
        if text.is_empty() {
            continue;
        }
        match item.kind {
            ThreadItemKind::UserMessage => {
                prompts.push(truncate_chars(text, MAX_ITEM_EXCERPT_CHARS))
            }
            ThreadItemKind::AssistantMessage => {
                takeaways.push(truncate_chars(text, MAX_ITEM_EXCERPT_CHARS));
            }
            ThreadItemKind::FileChange => {
                touched_files.push(truncate_chars(text, 240));
            }
            _ => {}
        }
    }

    if !prompts.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("## Context\n\n");
        for prompt in prompts {
            out.push_str("- ");
            out.push_str(&prompt.replace('\n', "\n  "));
            out.push('\n');
        }
    }

    if !takeaways.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("## Key Findings\n\n");
        for takeaway in takeaways {
            out.push_str(&takeaway);
            out.push_str("\n\n");
        }
    }

    if !touched_files.is_empty() {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str("## Referenced Changes\n\n");
        for file in touched_files {
            out.push_str("- `");
            out.push_str(&file);
            out.push_str("`\n");
        }
    }

    if out.ends_with("\n\n") {
        out.pop();
    }
    out
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut iter = text.chars();
    let taken: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

/// Converts an arbitrary title (ASCII or CJK) into a safe POSIX filename stem.
#[must_use]
pub fn slugify_note_name(title: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in title.trim().chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_dash = false;
        } else if (ch.is_whitespace() || ch == '-' || ch == '_') && !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "note".to_owned()
    } else {
        trimmed.chars().take(64).collect()
    }
}
