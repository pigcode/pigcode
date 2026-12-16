//! Desktop-only preview of an embedded sample copy or a project's existing docs directory.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbSetupKind {
    Example,
    ProjectDocs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSetupPreviewParams {
    pub host_id: HostId,
    pub kind: KbSetupKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSetupPlan {
    pub request: KbSetupPreviewParams,
    pub ticket: String,
    pub name: String,
    pub root_path: String,
    pub global_enabled: bool,
    /// Bounded preview, not a catalog. Preview never registers a directory.
    pub notes: Vec<String>,
    pub excerpt: String,
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSetupConfirmParams {
    pub host_id: HostId,
    pub ticket: String,
    pub confirm: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSetupResult {
    pub kb: KbSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
}
