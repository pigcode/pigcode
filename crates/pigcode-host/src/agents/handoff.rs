//! Rule-based verbatim context handoff with a deterministic 16k-token budget for native
//! session-not-found recovery and cross-Agent session switching (RFC 02 §5.1).

use std::collections::BTreeSet;

use pigcode_protocol::{RunId, ThreadId};

use crate::storage::{
    HandoffDelivery, HandoffStrategy, NewThreadHandoff, StorageError, StorageHandle,
    ThreadHandoffRecord, ThreadItem, ThreadItemKind,
};

/// Default token budget for rule-based verbatim handoff summaries (RFC 02 §5.1).
pub const DEFAULT_HANDOFF_TOKEN_BUDGET: usize = 16_000;

/// Strict upper bound on automatic `is_session_not_found` handoff retries per run
/// (prevents infinite retry loops).
pub const MAX_SESSION_NOT_FOUND_RETRIES: u32 = 1;

const TRUNCATION_SUFFIX: &str = "\n... [truncated]";

/// Configuration controlling rule-based verbatim handoff compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffConfig {
    /// Maximum estimated tokens permitted in the rendered handoff summary (default `16_000`).
    pub token_budget: usize,
    /// Optional run ID whose projected items should be excluded (typically the current in-flight
    /// run whose prompt will be appended right after the handoff block).
    pub exclude_run_id: Option<RunId>,
    /// Maximum tokens allocated to a single non-message item (tool/command output) before
    /// per-item truncation so one verbose log cannot crowd out the whole conversation.
    pub max_single_tool_item_tokens: usize,
}

impl Default for HandoffConfig {
    fn default() -> Self {
        Self {
            token_budget: DEFAULT_HANDOFF_TOKEN_BUDGET,
            exclude_run_id: None,
            max_single_tool_item_tokens: DEFAULT_HANDOFF_TOKEN_BUDGET / 4,
        }
    }
}

impl HandoffConfig {
    /// Creates a handoff configuration with an explicit token budget.
    #[must_use]
    pub fn with_token_budget(token_budget: usize) -> Self {
        let clamped = token_budget.max(64);
        Self {
            token_budget: clamped,
            exclude_run_id: None,
            max_single_tool_item_tokens: (clamped / 4).max(32),
        }
    }
}

/// Pure compiled handoff bundle ready to persist in `thread_handoffs` and inject into a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffBundle {
    pub from_instance_ids: Vec<String>,
    pub covered_from: Option<i64>,
    pub covered_to: Option<i64>,
    pub selected_item_ids: Vec<String>,
    pub omitted_count: u64,
    pub estimated_tokens: usize,
    pub text: String,
}

/// Request parameters for preparing and persisting a fresh-session recovery handoff.
#[derive(Debug, Clone)]
pub struct FreshSessionHandoffRequest {
    pub thread_id: ThreadId,
    pub run_id: RunId,
    pub to_instance_id: Option<String>,
    pub user_prompt: String,
    pub strategy: HandoffStrategy,
    pub config: HandoffConfig,
}

/// Output of [`prepare_fresh_session_handoff`], pairing the persisted DB row with the final prompt.
#[derive(Debug, Clone)]
pub struct PreparedHandoff {
    pub record: ThreadHandoffRecord,
    pub bundle: HandoffBundle,
    pub effective_prompt: String,
}

/// Deterministic, UTF-8-safe rule-based token estimator.
///
/// Counts ASCII characters at 4 chars/token (ceiling) and non-ASCII characters (including CJK
/// ideographs) at 1 token/char so budgets remain conservative across English, code, and Chinese.
#[must_use]
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut ascii_chars = 0usize;
    let mut non_ascii_chars = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_chars += 1;
        } else {
            non_ascii_chars += 1;
        }
    }
    ascii_chars.div_ceil(4) + non_ascii_chars
}

/// Truncates `text` cleanly along a UTF-8 character boundary so that
/// `estimate_tokens(&returned) <= max_tokens`.
#[must_use]
pub fn truncate_to_token_budget(text: &str, max_tokens: usize) -> String {
    if max_tokens == 0 || text.is_empty() {
        return String::new();
    }
    if estimate_tokens(text) <= max_tokens {
        return text.to_owned();
    }

    let suffix_tokens = estimate_tokens(TRUNCATION_SUFFIX);
    if max_tokens <= suffix_tokens {
        return take_prefix_within_tokens(text, max_tokens);
    }

    let body_budget = max_tokens - suffix_tokens;
    let mut out = take_prefix_within_tokens(text, body_budget);
    out.push_str(TRUNCATION_SUFFIX);
    out
}

fn take_prefix_within_tokens(text: &str, max_tokens: usize) -> String {
    let mut ascii_chars = 0usize;
    let mut non_ascii_chars = 0usize;
    let mut end_byte = 0usize;

    for (idx, ch) in text.char_indices() {
        let next_ascii = ascii_chars + usize::from(ch.is_ascii());
        let next_non_ascii = non_ascii_chars + usize::from(!ch.is_ascii());
        let next_tokens = next_ascii.div_ceil(4) + next_non_ascii;
        if next_tokens > max_tokens {
            break;
        }
        ascii_chars = next_ascii;
        non_ascii_chars = next_non_ascii;
        end_byte = idx + ch.len_utf8();
    }

    text[..end_byte].to_owned()
}

fn item_kind_label(kind: ThreadItemKind) -> &'static str {
    match kind {
        ThreadItemKind::UserMessage => "User",
        ThreadItemKind::AssistantMessage => "Assistant",
        ThreadItemKind::Command => "Command",
        ThreadItemKind::FileChange => "FileChange",
        ThreadItemKind::Tool => "Tool",
        ThreadItemKind::Subagent => "Subagent",
        ThreadItemKind::Plan => "Plan",
        ThreadItemKind::Error => "Error",
        ThreadItemKind::Interrupt => "Interrupt",
    }
}

fn is_tool_like(kind: ThreadItemKind) -> bool {
    matches!(
        kind,
        ThreadItemKind::Command
            | ThreadItemKind::FileChange
            | ThreadItemKind::Tool
            | ThreadItemKind::Subagent
    )
}

fn format_item_entry(item: &ThreadItem, max_body_tokens: usize) -> String {
    let label = item_kind_label(item.kind);
    let header = if item.status.is_empty() || item.status == "completed" {
        format!("[#{pos} {label}]\n", pos = item.position)
    } else {
        format!(
            "[#{pos} {label} ({status})]\n",
            pos = item.position,
            status = item.status
        )
    };
    let header_tokens = estimate_tokens(&header);
    let body_budget = max_body_tokens.saturating_sub(header_tokens);
    let trimmed = item.text.trim();
    let body = if trimmed.is_empty() {
        "(empty)".to_owned()
    } else if body_budget == 0 {
        String::new()
    } else {
        truncate_to_token_budget(trimmed, body_budget)
    };
    format!("{header}{body}")
}

/// Compiles a deterministic, rule-based verbatim handoff summary from projected `thread_items`
/// strictly respecting `config.token_budget` (default `16_000` tokens).
///
/// Selection prioritizes the most recent timeline items (walking newest-to-oldest) and renders
/// the selected entries in original chronological order (`position ASC`), recording exact
/// `selected_item_ids`, `omitted_count`, `covered_from`, and `covered_to`.
#[must_use]
pub fn build_verbatim_handoff(items: &[ThreadItem], config: &HandoffConfig) -> HandoffBundle {
    let eligible: Vec<&ThreadItem> = items
        .iter()
        .filter(|item| match (&config.exclude_run_id, &item.run_id) {
            (Some(excluded), Some(item_run)) => excluded != item_run,
            _ => true,
        })
        .collect();

    if eligible.is_empty() {
        let text = "Previous native Agent session could not be resumed. No prior timeline items were recorded.".to_owned();
        let bounded = truncate_to_token_budget(&text, config.token_budget);
        return HandoffBundle {
            from_instance_ids: Vec::new(),
            covered_from: None,
            covered_to: None,
            selected_item_ids: Vec::new(),
            omitted_count: 0,
            estimated_tokens: estimate_tokens(&bounded),
            text: bounded,
        };
    }

    let base_header = "Previous native Agent session could not be resumed. Below is a verbatim timeline handoff from this thread in chronological order:";
    // Reserve space for the header and a worst-case omission notice line so the final rendered
    // document never exceeds `config.token_budget`.
    let worst_omission_banner = format!(
        "\n\n[Omitted {} earlier timeline item(s) to stay within the {} token handoff budget.]",
        eligible.len(),
        config.token_budget
    );
    let framing_reserve =
        estimate_tokens(base_header) + estimate_tokens(&worst_omission_banner) + 4;
    let available_for_entries = config.token_budget.saturating_sub(framing_reserve);

    let mut chosen_reversed: Vec<(&ThreadItem, String)> = Vec::new();
    let mut used_tokens = 0usize;
    let separator_tokens = 1usize; // `\n\n`

    for item in eligible.iter().rev() {
        let remaining = available_for_entries.saturating_sub(used_tokens);
        if remaining == 0 {
            break;
        }

        let per_item_cap = if is_tool_like(item.kind) {
            config.max_single_tool_item_tokens.min(remaining)
        } else {
            remaining
        };
        let rendered = format_item_entry(item, per_item_cap);
        let entry_tokens = estimate_tokens(&rendered)
            + if chosen_reversed.is_empty() {
                0
            } else {
                separator_tokens
            };

        if used_tokens + entry_tokens <= available_for_entries {
            used_tokens += entry_tokens;
            chosen_reversed.push((item, rendered));
        } else if chosen_reversed.is_empty() {
            // Always retain at least a truncated copy of the newest item if any budget exists.
            let truncated = truncate_to_token_budget(&rendered, available_for_entries);
            if !truncated.is_empty() {
                chosen_reversed.push((item, truncated));
            }
            break;
        } else {
            break;
        }
    }

    chosen_reversed.reverse();
    let omitted_count = (eligible.len().saturating_sub(chosen_reversed.len())) as u64;

    let mut selected_item_ids = Vec::with_capacity(chosen_reversed.len());
    let mut from_instances = BTreeSet::new();
    let mut sections = Vec::with_capacity(chosen_reversed.len() + 2);
    sections.push(base_header.to_owned());
    if omitted_count > 0 {
        sections.push(format!(
            "[Omitted {omitted_count} earlier timeline item(s) to stay within the {} token handoff budget.]",
            config.token_budget
        ));
    }

    let covered_from = chosen_reversed.first().map(|(item, _)| item.position);
    let covered_to = chosen_reversed.last().map(|(item, _)| item.position);

    for (item, rendered) in chosen_reversed {
        selected_item_ids.push(item.id.clone());
        if let Some(inst) = item
            .instance_id
            .as_deref()
            .or(item.agent_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            from_instances.insert(inst.to_owned());
        }
        sections.push(rendered);
    }

    let mut text = sections.join("\n\n");
    if estimate_tokens(&text) > config.token_budget {
        text = truncate_to_token_budget(&text, config.token_budget);
    }
    let estimated_tokens = estimate_tokens(&text);

    HandoffBundle {
        from_instance_ids: from_instances.into_iter().collect(),
        covered_from,
        covered_to,
        selected_item_ids,
        omitted_count,
        estimated_tokens,
        text,
    }
}

/// Wraps a compiled verbatim handoff block together with the user's current prompt.
#[must_use]
pub fn compose_handoff_prompt(handoff_text: &str, user_prompt: &str) -> String {
    format!(
        "<pigcode_context_handoff>\n{handoff_text}\n</pigcode_context_handoff>\n\n<current_user_request>\n{user_prompt}\n</current_user_request>"
    )
}

/// Loads projected timeline items for `request.thread_id`, builds a rule-based verbatim handoff
/// within the configured token budget (default 16k), persists a `thread_handoffs` audit row, and
/// returns the composed prompt ready for a single fresh-session retry.
pub async fn prepare_fresh_session_handoff(
    storage: &StorageHandle,
    request: &FreshSessionHandoffRequest,
) -> Result<PreparedHandoff, StorageError> {
    let items = storage.list_thread_items(request.thread_id.clone()).await?;
    let mut cfg = request.config.clone();
    if cfg.exclude_run_id.is_none() {
        cfg.exclude_run_id = Some(request.run_id.clone());
    }

    let bundle = build_verbatim_handoff(&items, &cfg);
    let record = storage
        .create_thread_handoff(NewThreadHandoff {
            id: None,
            thread_id: request.thread_id.clone(),
            strategy: request.strategy,
            from_instance_ids: bundle.from_instance_ids.clone(),
            to_instance_id: request.to_instance_id.clone(),
            covered_from: bundle.covered_from,
            covered_to: bundle.covered_to,
            selected_item_ids: bundle.selected_item_ids.clone(),
            omitted_count: bundle.omitted_count,
            text: bundle.text.clone(),
            delivery: HandoffDelivery::Injected,
            target_run_id: Some(request.run_id.clone()),
            created_at: None,
        })
        .await?;

    let effective_prompt = compose_handoff_prompt(&bundle.text, &request.user_prompt);

    Ok(PreparedHandoff {
        record,
        bundle,
        effective_prompt,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_item(pos: i64, kind: ThreadItemKind, text: &str, run_id: &str) -> ThreadItem {
        ThreadItem {
            id: format!("item_{pos}"),
            thread_id: ThreadId("th_1".into()),
            position: pos,
            kind,
            run_id: Some(RunId(run_id.into())),
            agent_id: Some("claude".into()),
            instance_id: Some("inst_claude".into()),
            agent_session_id: Some("sess_1".into()),
            parent_tool_use_id: None,
            status: "completed".into(),
            text: text.into(),
            payload: json!({}),
            updated_seq: (pos + 1) as u64,
        }
    }

    #[test]
    fn token_estimation_and_truncation_respect_utf8_and_budget() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        assert_eq!(estimate_tokens("你好世界"), 4);

        let mixed = "Hello 你好世界 ".repeat(500);
        let truncated = truncate_to_token_budget(&mixed, 120);
        assert!(estimate_tokens(&truncated) <= 120);
        assert!(truncated.ends_with(TRUNCATION_SUFFIX));
    }

    #[test]
    fn verbatim_handoff_prioritizes_recent_items_within_budget_and_excludes_current_run() {
        let mut items = Vec::new();
        for i in 0..30 {
            items.push(sample_item(
                i,
                if i % 2 == 0 {
                    ThreadItemKind::UserMessage
                } else {
                    ThreadItemKind::AssistantMessage
                },
                &format!("Turn {i}: {}", "payload ".repeat(80)),
                "run_old",
            ));
        }
        items.push(sample_item(
            30,
            ThreadItemKind::UserMessage,
            "current run prompt should be excluded",
            "run_current",
        ));

        let mut cfg = HandoffConfig::with_token_budget(600);
        cfg.exclude_run_id = Some(RunId("run_current".into()));

        let bundle = build_verbatim_handoff(&items, &cfg);
        assert!(bundle.estimated_tokens <= 600);
        assert!(bundle.omitted_count > 0);
        assert!(
            !bundle
                .text
                .contains("current run prompt should be excluded")
        );
        assert!(bundle.text.contains("Turn 29:"));
        assert_eq!(bundle.covered_to, Some(29));
        assert!(bundle.selected_item_ids.last().map(String::as_str) == Some("item_29"));
        assert_eq!(bundle.from_instance_ids, vec!["inst_claude".to_owned()]);
    }
}
