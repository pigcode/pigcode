//! Inputs shared by the first turn of a thread and later runs.

use std::collections::HashSet;

use pigcode_protocol::domain::{AttachmentId, MAX_MESSAGE_ATTACHMENTS, SkillRef};
use serde_json::{Value, json};

use crate::storage::compute_request_fingerprint;

/// Omit absent options to keep fingerprints stable for existing receipts.
/// The order of images and skills matters to the launched agent.
pub(super) fn turn_fingerprint(
    method: &str,
    mut payload: Value,
    attachment_ids: &[AttachmentId],
    skill_refs: &[SkillRef],
    kb_refs: &[pigcode_protocol::KbTurnRef],
    effort: Option<&str>,
) -> String {
    if !attachment_ids.is_empty() {
        payload["attachmentIds"] = json!(attachment_ids);
    }
    if !skill_refs.is_empty() {
        payload["skillRefs"] = json!(skill_refs);
    }
    if !kb_refs.is_empty() {
        payload["kbRefs"] = json!(kb_refs);
    }
    if let Some(effort) = effort {
        payload["effort"] = json!(effort);
    }
    compute_request_fingerprint(method, &payload)
}

pub(super) fn validate_attachment_ids(ids: &[AttachmentId]) -> Result<(), String> {
    if ids.len() > MAX_MESSAGE_ATTACHMENTS {
        return Err(format!(
            "at most {MAX_MESSAGE_ATTACHMENTS} image attachments are allowed per message"
        ));
    }
    let mut seen = HashSet::with_capacity(ids.len());
    for att_id in ids {
        let trimmed = att_id.0.trim();
        if trimmed.is_empty() {
            return Err("attachmentIds must not contain empty IDs".to_owned());
        }
        if !seen.insert(trimmed) {
            return Err(format!("duplicate attachmentId `{trimmed}`"));
        }
    }
    Ok(())
}

pub(super) fn normalize_effort_param(raw: Option<String>) -> Option<String> {
    raw.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
            None
        } else {
            Some(trimmed.to_owned())
        }
    })
}
