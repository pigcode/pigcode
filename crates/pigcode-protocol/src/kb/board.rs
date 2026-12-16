//! A board is filled by column. The temporary keyword never changes a saved view.
use super::*;
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbBoardPageParams {
    pub kb_id: KbId,
    pub view: KbDataView,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbBoardColumn {
    pub group: KbViewGroup,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbBoardPage {
    pub kb_id: KbId,
    pub source_count: u64,
    pub total_count: u64,
    /// All group headers on a fresh query, one group on continuation.
    pub columns: Vec<KbBoardColumn>,
}
