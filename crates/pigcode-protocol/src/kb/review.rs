//! Host-private, per-library records. Only explicit project scopes may link code.
//! No client can submit a run diff, a note body or a question to these methods.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbReviewCategory {
    NoResult,
    WrongCitation,
    Incorrect,
    Outdated,
    WriteFailure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbReviewCaseAction {
    Create,
    Resolve,
    Reopen,
    Delete,
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbReviewScope {
    pub host_id: HostId,
    pub kb_id: KbId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbReviewCount {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    pub pending: u64,
    pub open_cases: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbReviewHint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<String>,
    pub pending: bool,
    pub source_changed: bool,
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbReviewLink {
    pub note_key: String,
    pub rel_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<KbManualTarget>,
    pub token: String,
    pub version: String,
    pub verified_at: String,
    pub evidence: String,
    pub paths: Vec<String>,
    pub changed_paths: Vec<String>,
    pub change_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_at: Option<String>,
    pub source_changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbReviewCase {
    pub id: String,
    pub kind: KbReviewCategory,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_path: Option<String>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbReviewListParams {
    pub scope: KbReviewScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_offset: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbReviewResult {
    pub scope: KbReviewScope,
    pub links: Vec<KbReviewLink>,
    pub total_links: u64,
    pub pending: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<KbManualTarget>,
    pub cases: Vec<KbReviewCase>,
    pub total_cases: u64,
    pub open_cases: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_case_offset: Option<u32>,
    pub case_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbReviewVerifyParams {
    pub scope: KbReviewScope,
    pub target: KbManualTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_token: Option<String>,
    pub version: String,
    pub evidence: String,
    pub paths: Vec<String>,
    pub confirm: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbReviewRemoveParams {
    pub scope: KbReviewScope,
    pub note_key: String,
    pub token: String,
    pub confirm: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbReviewCaseParams {
    pub scope: KbReviewScope,
    pub action: KbReviewCaseAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<KbReviewCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<KbManualTarget>,
    pub confirm: bool,
}

/// Manual lookup. Only tracked names in the selected project are candidates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbReviewFilesParams {
    pub scope: KbReviewScope,
    pub query: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbReviewFilesResult {
    pub scope: KbReviewScope,
    pub paths: Vec<String>,
    pub more: bool,
}
