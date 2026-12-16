//! Scoped, read-only question answering. Clients send IDs, never model output or paths to open.
use super::*;

/// Explicit library IDs on a single host. Empty is never shorthand for all libraries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAskScope {
    pub host_id: HostId,
    pub kb_ids: Vec<KbId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<ThreadId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_sha256: Option<String>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbAskModelState {
    Missing,
    Installing,
    Ready,
    Failed,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAskModel {
    pub name: String,
    pub state: KbAskModelState,
    pub message: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
}

/// Only the local desktop can confirm a download.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAskInstallParams {
    pub confirm_download: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAskPrepareParams {
    pub scope: KbAskScope,
    pub question: String,
}

/// A verified Markdown block and its location, bound to this request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAskSource {
    pub source_id: String,
    pub kb_name: String,
    pub hit: KbSearchHit,
    pub excerpt: String,
    /// Clipped blocks are available for inspection but cannot support an answer.
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<KbReviewHint>,
}

/// Ephemeral, owner-scoped evidence. Preparing sources does not run the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAskPreview {
    pub ask_id: String,
    pub scope: KbAskScope,
    pub question: String,
    pub sources: Vec<KbAskSource>,
    pub model: KbAskModel,
    pub notice: String,
}

/// Allow only an explicit subset of the server-issued source IDs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAskAnswerParams {
    pub ask_id: String,
    pub source_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbAskStatus {
    Answered,
    Insufficient,
    Conflict,
    SourcesOnly,
}

/// Every assertion must match one of the passages the model actually received.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAskClaim {
    pub source_id: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAskResult {
    pub ask_id: String,
    pub status: KbAskStatus,
    pub claims: Vec<KbAskClaim>,
    pub notice: String,
    pub model_used: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAskOpenParams {
    pub ask_id: String,
    pub source_id: String,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbAskSourceState {
    Current,
    Changed,
    Unavailable,
}

/// Only Current has an editor payload. Changed may include a verified comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAskOpenResult {
    pub ask_id: String,
    pub source_id: String,
    pub state: KbAskSourceState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<KbNoteDetail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<KbAskSource>,
    pub notice: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAskReleaseParams {
    pub ask_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAskReleaseResult {
    pub released: bool,
}
