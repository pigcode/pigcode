//! Production CDP Accessibility Tree (`Accessibility.getFullAXTree`) pruner and deterministic
//! short-reference (`e1..eN`) allocator.
//!
//! Solves the SPA AX-tree explosion problem (20–500 KB raw trees) by stripping ignored/redundant
//! `generic`/`none`/`InlineTextBox` wrappers, masking password field values, and enforcing a
//! strict UTF-8-safe byte budget (default `10 KiB`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Hard default text output budget (`10 KiB`) per ARIA snapshot so complex SPAs never blow context.
pub const DEFAULT_MAX_AX_BYTES: usize = 10 * 1024;

/// Compact pruned ARIA element exposed to Agents with a short deterministic `ref` ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrunedAxNode {
    /// Short reference (`e1`, `e2`, ...) passed back to `browser_click` / `browser_type`.
    pub ref_id: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_dom_node_id: Option<i64>,
    pub depth: u8,
    #[serde(default)]
    pub interactive: bool,
    #[serde(default)]
    pub is_password: bool,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub checked: Option<bool>,
}

/// Complete pruned ARIA snapshot ready for compact text serialization and ref lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrunedAxSnapshot {
    pub url: String,
    pub title: String,
    pub nodes: Vec<PrunedAxNode>,
    /// Compact indented YAML-like representation strictly capped at `max_bytes`.
    pub compact_text: String,
    /// Lookup table `ref_id -> backendDOMNodeId` for deterministic CDP interaction.
    pub ref_to_dom_node: BTreeMap<String, i64>,
    pub truncated: bool,
    pub omitted_nodes: usize,
}

const REDUNDANT_ROLES: &[&str] = &[
    "none",
    "generic",
    "presentation",
    "inlinetextbox",
    "linebreak",
    "layouttable",
    "layouttablecell",
    "layouttablerow",
];

const INTERACTIVE_ROLES: &[&str] = &[
    "button",
    "link",
    "textbox",
    "searchbox",
    "combobox",
    "listbox",
    "option",
    "checkbox",
    "radio",
    "switch",
    "tab",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "slider",
    "spinbutton",
    "treeitem",
];

/// Prunes a raw CDP `Accessibility.getFullAXTree` JSON object (`{ "nodes": [...] }`).
#[must_use]
pub fn prune_cdp_ax_tree(
    raw_ax_tree: &Value,
    url: impl Into<String>,
    title: impl Into<String>,
    max_bytes: usize,
) -> PrunedAxSnapshot {
    let url = url.into();
    let title = title.into();
    let budget = max_bytes.max(512);

    let raw_nodes = raw_ax_tree
        .get("nodes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    // Build parent-depth map from CDP `childIds` references.
    let mut depth_by_id: BTreeMap<String, u8> = BTreeMap::new();
    for node in raw_nodes {
        let Some(node_id) = node.get("nodeId").and_then(Value::as_str) else {
            continue;
        };
        let parent_depth = *depth_by_id.entry(node_id.to_owned()).or_insert(0);
        if let Some(children) = node.get("childIds").and_then(Value::as_array) {
            let next_depth = parent_depth.saturating_add(1);
            for child in children.iter().filter_map(Value::as_str) {
                depth_by_id.entry(child.to_owned()).or_insert(next_depth);
            }
        }
    }

    let mut pruned = Vec::new();
    let mut ref_to_dom_node = BTreeMap::new();
    let mut compact_text = format!("page: {title} ({url})\n");
    let mut next_ref = 1usize;
    let mut truncated = false;
    let mut omitted_nodes = 0usize;

    for node in raw_nodes {
        if node
            .get("ignored")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let role = extract_ax_string(node.get("role")).unwrap_or_default();
        let role_lower = role.to_ascii_lowercase();
        if role_lower.is_empty() || REDUNDANT_ROLES.contains(&role_lower.as_str()) {
            continue;
        }

        let name = extract_ax_string(node.get("name"))
            .map(|s| normalize_inline(&s))
            .filter(|s| !s.is_empty());
        let interactive = INTERACTIVE_ROLES.contains(&role_lower.as_str());

        // Skip unnamed non-interactive static wrappers (e.g. empty groups/paragraphs/regions).
        if !interactive
            && name.is_none()
            && !matches!(role_lower.as_str(), "heading" | "dialog" | "alert")
        {
            continue;
        }

        let is_password = role_lower == "password"
            || has_ax_property_bool(node, "password")
            || name
                .as_deref()
                .is_some_and(|n| n.to_ascii_lowercase().contains("password"));
        let disabled = has_ax_property_bool(node, "disabled");
        let checked = extract_ax_property_bool(node, "checked");

        let value = if is_password {
            Some("[REDACTED]".to_owned())
        } else {
            extract_ax_string(node.get("value"))
                .map(|s| normalize_inline(&s))
                .filter(|s| !s.is_empty())
        };

        let backend_dom_node_id = node.get("backendDOMNodeId").and_then(Value::as_i64);
        let depth = node
            .get("nodeId")
            .and_then(Value::as_str)
            .and_then(|id| depth_by_id.get(id).copied())
            .unwrap_or(0)
            .min(12);

        let ref_id = format!("e{next_ref}");
        let line = format_compact_line(
            depth,
            &ref_id,
            &role,
            name.as_deref(),
            value.as_deref(),
            disabled,
            checked,
            is_password,
        );

        // Reserve room for trailing truncation marker.
        if compact_text.len() + line.len() + 64 > budget {
            truncated = true;
            omitted_nodes += 1;
            continue;
        }

        compact_text.push_str(&line);
        if let Some(dom_id) = backend_dom_node_id {
            ref_to_dom_node.insert(ref_id.clone(), dom_id);
        }
        pruned.push(PrunedAxNode {
            ref_id,
            role,
            name,
            value,
            backend_dom_node_id,
            depth,
            interactive,
            is_password,
            disabled,
            checked,
        });
        next_ref += 1;
    }

    if truncated {
        compact_text.push_str(&format!(
            "... [truncated: {omitted_nodes} additional ARIA nodes omitted to fit {budget}B budget]\n"
        ));
    }

    PrunedAxSnapshot {
        url,
        title,
        nodes: pruned,
        compact_text,
        ref_to_dom_node,
        truncated,
        omitted_nodes,
    }
}

#[allow(clippy::too_many_arguments)]
fn format_compact_line(
    depth: u8,
    ref_id: &str,
    role: &str,
    name: Option<&str>,
    value: Option<&str>,
    disabled: bool,
    checked: Option<bool>,
    is_password: bool,
) -> String {
    let indent = "  ".repeat(usize::from(depth.min(6)));
    let mut line = format!("{indent}- {role} [{ref_id}]");
    if let Some(n) = name {
        line.push_str(&format!(" \"{n}\""));
    }
    if let Some(v) = value {
        line.push_str(&format!(" val=\"{v}\""));
    }
    if is_password {
        line.push_str(" (password)");
    }
    if disabled {
        line.push_str(" (disabled)");
    }
    if let Some(c) = checked {
        line.push_str(if c { " (checked)" } else { " (unchecked)" });
    }
    line.push('\n');
    line
}

fn extract_ax_string(field: Option<&Value>) -> Option<String> {
    let v = field?;
    if let Some(s) = v.as_str() {
        return Some(s.to_owned());
    }
    v.get("value").and_then(Value::as_str).map(str::to_owned)
}

fn has_ax_property_bool(node: &Value, prop_name: &str) -> bool {
    extract_ax_property_bool(node, prop_name).unwrap_or(false)
}

fn extract_ax_property_bool(node: &Value, prop_name: &str) -> Option<bool> {
    let props = node.get("properties")?.as_array()?;
    for p in props {
        if p.get("name").and_then(Value::as_str) == Some(prop_name) {
            let val = p.get("value")?.get("value")?;
            if let Some(b) = val.as_bool() {
                return Some(b);
            }
            if let Some(s) = val.as_str() {
                return match s {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                };
            }
        }
    }
    None
}

fn normalize_inline(input: &str) -> String {
    let collapsed: String = input.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= 120 {
        return collapsed;
    }
    let truncated: String = collapsed.chars().take(117).collect();
    format!("{truncated}...")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn prunes_generic_and_ignored_nodes_masks_passwords_and_maps_refs() {
        let raw = json!({
            "nodes": [
                { "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "Login" }, "childIds": ["2", "3", "4", "5"] },
                { "nodeId": "2", "ignored": true, "role": { "value": "button" }, "name": { "value": "Hidden" } },
                { "nodeId": "3", "role": { "value": "generic" }, "name": { "value": "wrapper" } },
                {
                    "nodeId": "4",
                    "role": { "value": "textbox" },
                    "name": { "value": "Password" },
                    "value": { "value": "s3cr3t!" },
                    "backendDOMNodeId": 401
                },
                {
                    "nodeId": "5",
                    "role": { "value": "button" },
                    "name": { "value": "Sign In" },
                    "backendDOMNodeId": 402
                }
            ]
        });

        let snap = prune_cdp_ax_tree(
            &raw,
            "https://app.example/login",
            "Login",
            DEFAULT_MAX_AX_BYTES,
        );
        assert!(!snap.truncated);
        assert_eq!(snap.nodes.len(), 3); // RootWebArea, textbox(Password), button(Sign In)
        assert!(!snap.compact_text.contains("s3cr3t!"));
        assert!(snap.compact_text.contains("[REDACTED]"));
        assert_eq!(snap.ref_to_dom_node.get("e2"), Some(&401));
        assert_eq!(snap.ref_to_dom_node.get("e3"), Some(&402));
    }

    #[test]
    fn enforces_strict_byte_budget_on_huge_spas() {
        let mut nodes = Vec::new();
        for i in 0..200 {
            nodes.push(json!({
                "nodeId": format!("n{i}"),
                "role": { "value": "button" },
                "name": { "value": format!("Action Button Item Number {i} With Long Descriptive Label") },
                "backendDOMNodeId": i + 100
            }));
        }
        let snap = prune_cdp_ax_tree(&json!({ "nodes": nodes }), "https://spa.local", "SPA", 1024);
        assert!(snap.truncated);
        assert!(snap.omitted_nodes > 0);
        assert!(snap.compact_text.len() <= 1024);
    }
}
