//! User-reviewed edits to one existing manual. These methods are separate from
//! create-only distillation and are never exposed as agent tools.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbManualAction {
    Append,
    Replace,
    End,
    Revert,
}

/// A pinned file identity. A name match cannot replace any of these preconditions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualTarget {
    pub kb_id: KbId,
    pub note_key: String,
    pub rel_path: String,
    pub revision: u64,
    pub content_sha256: String,
}

/// The id binds a heading occurrence to its file version, even for identical paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualSection {
    pub id: String,
    pub line: u32,
    pub headings: Vec<String>,
    pub context: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualExcerpt {
    pub seq: u64,
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualTargetsParams {
    pub kb_id: KbId,
    pub source: KbNoteSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualTargetsResult {
    pub kb_id: KbId,
    pub page: KbSearchResult,
    pub excerpts: Vec<KbManualExcerpt>,
    pub recent: Vec<KbManualReceipt>,
    pub model: KbAskModel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualOutlineParams {
    pub kb_id: KbId,
    pub source: KbNoteSource,
    pub note_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualOutline {
    pub target: KbManualTarget,
    pub sections: Vec<KbManualSection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualReviewParams {
    pub source: KbNoteSource,
    pub target: KbManualTarget,
    pub action: KbManualAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_id: Option<String>,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<String>,
    #[serde(default)]
    pub confirm_partial: bool,
}

/// Only the issuing host, project, thread and device can confirm a review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualKey {
    pub host_id: HostId,
    pub kb_id: KbId,
    pub thread_id: ThreadId,
    pub review_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualReview {
    pub key: KbManualKey,
    pub target: KbManualTarget,
    pub action: KbManualAction,
    pub headings: Vec<String>,
    pub line: u32,
    pub unified_diff: String,
    pub added_lines: u32,
    pub removed_lines: u32,
}

/// No path or content on commit. Confirm only the immutable host-generated diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualCommitParams {
    pub key: KbManualKey,
    pub confirm: bool,
}

/// Private history. Source identifiers never enter the updated Markdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualReceipt {
    pub review_id: String,
    pub target: KbManualTarget,
    pub snapshot_id: KbSnapshotId,
    pub action: KbManualAction,
    pub headings: Vec<String>,
    pub line: u32,
    pub source: KbNoteSource,
    pub created_at: String,
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualCommitResult {
    pub receipt: KbManualReceipt,
    pub replayed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualRevertParams {
    pub kb_id: KbId,
    pub source: KbNoteSource,
    pub review_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualReleaseResult {
    pub released: bool,
}

/// Only this explicitly supplied draft may be sent to the isolated local reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualRefineParams {
    pub kb_id: KbId,
    pub source: KbNoteSource,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManualRefineResult {
    pub excerpt: String,
}
