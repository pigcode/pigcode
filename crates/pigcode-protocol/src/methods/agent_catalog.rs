//! The add dialog consumes a host's catalog, not the current list of instances.
//! Stable driver keys are deliberately open strings on the wire.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentCatalogResult {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<AgentInstanceReferences>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsupported_instance_ids: Vec<String>,
    #[serde(default)]
    pub supports_project_availability: bool,
    pub version: u32,
    pub drivers: Vec<AgentDriverInfo>,
    pub reserved_instance_ids: Vec<String>,
}

/// Counts only, with no thread contents, names of projects, credentials, or paths.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentInstanceReferences {
    pub instance_id: String,
    pub threads: u32,
    pub bots: u32,
    pub routines: u32,
    pub subagents: u32,
    pub global_default: bool,
    pub fallback: bool,
    pub project_defaults: u32,
}

impl AgentInstanceReferences {
    #[must_use]
    pub fn has_active_bindings(&self) -> bool {
        self.global_default
            || self.fallback
            || self.project_defaults > 0
            || self.bots > 0
            || self.routines > 0
            || self.subagents > 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentDriverInfo {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    pub driver_kind: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_instance_id: Option<String>,
    pub enabled_by_default: bool,
    pub featured: bool,
    pub early_access: bool,
    pub auth_modes: Vec<String>,
    pub registry_aliases: Vec<String>,
}

/// The shared product vocabulary. Only the host decides which definitions it can run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentDriver {
    pub kind: &'static str,
    pub label: &'static str,
    pub adapter: &'static str,
    pub default_id: Option<&'static str>,
    pub auth_modes: &'static [&'static str],
    pub registry_aliases: &'static [&'static str],
}

impl AgentDriver {
    const fn new(
        kind: &'static str,
        label: &'static str,
        adapter: &'static str,
        auth_modes: &'static [&'static str],
        registry_aliases: &'static [&'static str],
    ) -> Self {
        Self {
            kind,
            label,
            adapter,
            default_id: Some(kind),
            auth_modes,
            registry_aliases,
        }
    }

    pub const ALL: [Self; 10] = [
        Self::new(
            "codex",
            "Codex",
            "codex",
            &["cli", "oauth", "api-key", "managed"],
            &["codex-acp"],
        ),
        Self {
            default_id: Some("claude"),
            ..Self::new(
                "claudeAgent",
                "Claude",
                "claude",
                &["cli", "oauth", "api-key"],
                &["claude-acp"],
            )
        },
        Self::new(
            "cursor",
            "Grok Build",
            "cursor",
            &["oauth", "api-key"],
            &["cursor", "grok-build"],
        ),
        Self::new(
            "opencode",
            "OpenCode",
            "opencode",
            &["cli", "server"],
            &["opencode", "opencode-v2"],
        ),
        Self::new(
            "antigravity",
            "Antigravity",
            "acp",
            &[
                "oauth-personal",
                "oauth-business",
                "gemini-api-key",
                "agent-platform",
            ],
            &["antigravity-acp"],
        ),
        Self::new("muse", "Muse Code", "muse", &["cli", "api-key"], &[]),
        Self::new("pi", "Pi", "pi", &["cli"], &["pi-acp"]),
        Self::new("fx", "fx", "acp", &["cli"], &[]),
        Self::new("kiro", "Kiro", "acp", &["cli", "api-key"], &[]),
        Self {
            default_id: None,
            ..Self::new("acpRegistry", "ACP", "acp", &[], &[])
        },
    ];

    #[must_use]
    pub fn find(kind: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|driver| driver.kind == kind)
    }

    #[must_use]
    pub fn info(self) -> AgentDriverInfo {
        AgentDriverInfo {
            capabilities: match self.kind {
                "claudeAgent" => vec!["claudeCompaction".into()],
                _ => Vec::new(),
            },
            driver_kind: self.kind.to_owned(),
            label: self.label.to_owned(),
            default_instance_id: self.default_id.map(str::to_owned),
            enabled_by_default: matches!(self.kind, "codex" | "claudeAgent"),
            featured: !matches!(self.kind, "fx" | "kiro" | "acpRegistry"),
            early_access: self.kind == "kiro",
            auth_modes: self.auth_modes.iter().map(|s| s.to_string()).collect(),
            registry_aliases: self
                .registry_aliases
                .iter()
                .map(|s| s.to_string())
                .collect(),
        }
    }
}

/// New IDs are portable path components. Legacy identifiers remain readable.
#[must_use]
pub fn valid_new_instance_id(id: &str) -> bool {
    id.len() <= 64
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

impl AgentDriver {
    /// Explicit labels do not change an ID after a manual edit. Call this only
    /// while the draft is following its name. Occupied IDs include disabled rows.
    pub fn suggest_id<'a>(
        self,
        label: &str,
        occupied: impl IntoIterator<Item = &'a str>,
    ) -> String {
        let taken: std::collections::HashSet<_> =
            occupied.into_iter().map(str::to_ascii_lowercase).collect();
        let prefix = self.default_id.unwrap_or(self.kind);
        let mut slug = String::new();
        if label != self.label {
            for part in label
                .split(|ch: char| !ch.is_ascii_alphanumeric())
                .filter(|p| !p.is_empty())
            {
                if !slug.is_empty() {
                    slug.push('_');
                }
                slug.push_str(&part.to_ascii_lowercase());
                if slug.len() >= 48 {
                    slug.truncate(48);
                    break;
                }
            }
        }
        let base = if slug.is_empty() {
            self.default_id.unwrap_or("acpRegistry_custom").to_owned()
        } else {
            format!("{prefix}_{slug}")
        };
        let mut id = base.clone();
        let mut next = 2;
        while taken.contains(&id.to_ascii_lowercase()) {
            let suffix = format!("_{next}");
            id = format!("{}{suffix}", &base[..base.len().min(64 - suffix.len())]);
            next += 1;
        }
        id
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentCreateSource {
    /// builtin, local, or registry. Only a host-prepared installation may supply a prepared ID.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared_id: Option<String>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentCreateParams {
    pub command_id: crate::domain::CommandId,
    pub driver_kind: String,
    pub instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent_color: Option<String>,
    pub source: AgentCreateSource,
    /// Per-driver configuration. The existing apiKey and secretEnv fields are write-only.
    #[serde(default)]
    pub config: serde_json::Value,
}

impl std::fmt::Debug for AgentCreateParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentCreateParams")
            .field("driver_kind", &self.driver_kind)
            .field("instance_id", &self.instance_id)
            .finish_non_exhaustive()
    }
}

/// A durable acknowledgement. Availability is determined by agent.list after commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentMutationResult {
    pub instance_id: String,
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentResetParams {
    pub command_id: crate::domain::CommandId,
    pub instance_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryPrepareParams {
    pub registry_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryPrepareResult {
    pub registry_id: String,
    pub prepared_id: String,
    pub name: String,
    pub version: String,
    pub distribution_kind: crate::domain::AcpDistributionKind,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ids_follow_labels_preserve_non_latin_names_and_avoid_disabled_or_case_collisions() {
        let codex = AgentDriver::find("codex").unwrap();
        let oc = AgentDriver::find("opencode").unwrap();
        let used = ["codex", "CODEX_2", "claude"];
        assert_eq!(codex.suggest_id("Codex", used), "codex_3");
        assert_eq!(oc.suggest_id("OpenCode", used), "opencode");
        assert_eq!(oc.suggest_id("研发", used), "opencode");
        assert_eq!(oc.suggest_id("Work - team 2", used), "opencode_work_team_2");
        assert_eq!(
            oc.suggest_id("OpenCode Work", used),
            "opencode_opencode_work"
        );
        assert_eq!(
            oc.suggest_id("OpenCode", ["opencode", "opencode_2"]),
            "opencode_3"
        );
        assert!(valid_new_instance_id("A11_9-x"));
        assert!(valid_new_instance_id(&"z".repeat(64)));
        for bad in [
            "",
            "0start",
            "_underscored",
            "aa.bb",
            "汉字",
            &"a".repeat(65),
        ] {
            assert!(!valid_new_instance_id(bad));
        }
    }
}
