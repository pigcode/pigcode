//! Production CDP Accessibility Tree (`Accessibility.getFullAXTree`) pruner with snapshot-scoped references.
//!
//! Solves the SPA AX-tree explosion problem (20–500 KB raw trees) by stripping ignored/redundant
//! `generic`/`none`/`InlineTextBox` wrappers, masking password field values, and enforcing a
//! strict UTF-8-safe byte budget (default `10 KiB`).

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// Hard default text output budget (`30 KiB`) per ARIA snapshot so complex SPAs preserve
/// below-the-fold interactive controls without blowing model context.
pub const DEFAULT_MAX_AX_BYTES: usize = 30 * 1024;

/// Optional filtering controls for `prune_with_options` (aligned with `cc-haha` `read_page`).
#[derive(Debug, Clone, Copy)]
pub struct SnapshotFilterOpts {
    pub interactive_only: bool,
    pub max_depth: u8,
}

impl Default for SnapshotFilterOpts {
    fn default() -> Self {
        Self {
            interactive_only: false,
            max_depth: 12,
        }
    }
}

/// Origin of the semantics and pointer target in a browser observation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserNodeSource {
    #[default]
    Ax,
    Dom,
    Label,
}

pub(crate) struct DomControl {
    pub target: i64,
    pub checkbox: Option<i64>,
    pub name: String,
    pub checked: Option<bool>,
    pub disabled: bool,
}

impl DomControl {
    fn as_node(&self, depth: u8) -> PrunedAxNode {
        let (source, role) = if self.checkbox.is_some() {
            (BrowserNodeSource::Label, "checkbox")
        } else {
            (BrowserNodeSource::Dom, "button")
        };
        PrunedAxNode {
            ref_id: String::new(),
            source,
            role: role.into(),
            name: Some(normalize_inline(&self.name)),
            value: None,
            backend_dom_node_id: Some(self.target),
            frame_id: None,
            frame_url: None,
            depth,
            interactive: true,
            is_password: false,
            disabled: self.disabled,
            checked: self.checked,
        }
    }
}

/// Raw Accessibility tree for a child `<iframe>` merged during cross-frame snapshot capture.
#[derive(Debug, Clone)]
pub struct SubFrameAxTree {
    pub frame_id: String,
    pub frame_url: String,
    pub raw_ax_tree: Value,
}

/// Compact pruned ARIA element exposed to Agents with a short deterministic `ref` ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrunedAxNode {
    /// Snapshot-scoped reference passed back verbatim to `browser_click` / `browser_type`.
    pub ref_id: String,
    pub role: String,
    #[serde(default)]
    pub source: BrowserNodeSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_dom_node_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_url: Option<String>,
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
    prune_with_dom_controls(raw_ax_tree, url, title, max_bytes, &[], false)
}

pub(crate) fn prune_with_dom_controls(
    raw_ax_tree: &Value,
    url: impl Into<String>,
    title: impl Into<String>,
    max_bytes: usize,
    controls: &[DomControl],
    scan_limited: bool,
) -> PrunedAxSnapshot {
    prune_with_options(
        raw_ax_tree,
        url,
        title,
        max_bytes,
        controls,
        scan_limited,
        SnapshotFilterOpts::default(),
    )
}

pub(crate) fn prune_with_options(
    raw_ax_tree: &Value,
    url: impl Into<String>,
    title: impl Into<String>,
    max_bytes: usize,
    controls: &[DomControl],
    scan_limited: bool,
    opts: SnapshotFilterOpts,
) -> PrunedAxSnapshot {
    prune_with_subframes(
        raw_ax_tree,
        &[],
        url,
        title,
        max_bytes,
        controls,
        scan_limited,
        opts,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prune_with_subframes(
    raw_ax_tree: &Value,
    subframes: &[SubFrameAxTree],
    url: impl Into<String>,
    title: impl Into<String>,
    max_bytes: usize,
    controls: &[DomControl],
    scan_limited: bool,
    opts: SnapshotFilterOpts,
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
    let snapshot_id = Uuid::new_v4().simple().to_string();
    let prefix = &snapshot_id[..16];
    let mut next_ref = 1usize;
    let mut truncated = scan_limited || compact_text.len() > budget - 64;
    compact_text.truncate(compact_text.floor_char_boundary(budget - 64));
    let mut omitted_nodes = 0usize;
    let mut append = |mut node: PrunedAxNode, section_header: Option<&str>| {
        if let Some(hdr) = section_header
            && compact_text.len() + hdr.len() + 64 <= budget
        {
            compact_text.push_str(hdr);
        }
        node.ref_id = format!("b{prefix}:e{next_ref}");
        let line = format_compact_line(
            node.depth,
            &node.ref_id,
            &node.role,
            node.name.as_deref(),
            node.value.as_deref(),
            node.disabled,
            node.checked,
            node.is_password,
        );
        if compact_text.len() + line.len() + 64 > budget {
            truncated = true;
            omitted_nodes += 1;
            return;
        }
        compact_text.push_str(&line);
        if let Some(id) = node.backend_dom_node_id {
            ref_to_dom_node.insert(node.ref_id.clone(), id);
        }
        pruned.push(node);
        next_ref += 1;
    };

    // A visually hidden input can still occur in AX. Give it one reference
    // directed to the visible label, whichever of the two AX reports first.
    let mut by_id = HashMap::new();
    for control in controls {
        by_id.insert(control.target, control);
        if let Some(id) = control.checkbox {
            by_id.insert(id, control);
        }
    }
    let mut placed = HashSet::new();
    for raw in raw_nodes {
        let raw_depth = raw["nodeId"]
            .as_str()
            .and_then(|id| depth_by_id.get(id))
            .copied()
            .unwrap_or(0);
        if raw_depth > opts.max_depth.max(1) {
            continue;
        }
        let depth = raw_depth.min(opts.max_depth.max(1));
        let ax = pruned_ax_node(raw, depth);
        if let Some(control) = raw["backendDOMNodeId"]
            .as_i64()
            .and_then(|id| by_id.get(&id))
        {
            if !placed.insert(control.target) {
                continue;
            }
            if control.checkbox.is_some() || !ax.as_ref().is_some_and(|n| n.interactive) {
                append(control.as_node(depth), None);
                continue;
            }
        }
        if let Some(node) = ax
            && (!opts.interactive_only || node.interactive)
        {
            append(node, None);
        }
    }
    for control in controls {
        if !placed.contains(&control.target) {
            append(control.as_node(0), None);
        }
    }
    // Penetrate child `<iframe>` AX trees so interactive controls inside embedded frames receive
    // first-class snapshot refs tagged with `frameId` and `frameUrl`.
    for sub in subframes {
        let sub_nodes = sub
            .raw_ax_tree
            .get("nodes")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if sub_nodes.is_empty() {
            continue;
        }
        let mut sub_depth: BTreeMap<String, u8> = BTreeMap::new();
        for node in sub_nodes {
            let Some(node_id) = node.get("nodeId").and_then(Value::as_str) else {
                continue;
            };
            let parent_d = *sub_depth.entry(node_id.to_owned()).or_insert(1);
            if let Some(children) = node.get("childIds").and_then(Value::as_array) {
                let next_d = parent_d.saturating_add(1);
                for child in children.iter().filter_map(Value::as_str) {
                    sub_depth.entry(child.to_owned()).or_insert(next_d);
                }
            }
        }
        let mut emitted_header = false;
        for raw in sub_nodes {
            let raw_d = raw["nodeId"]
                .as_str()
                .and_then(|id| sub_depth.get(id))
                .copied()
                .unwrap_or(1);
            if raw_d > opts.max_depth.max(1) {
                continue;
            }
            if let Some(mut node) = pruned_ax_node(raw, raw_d.min(opts.max_depth.max(1)))
                && (!opts.interactive_only || node.interactive)
            {
                let hdr = if !emitted_header {
                    emitted_header = true;
                    Some(format!("  frame [{}] ({})\n", sub.frame_id, sub.frame_url))
                } else {
                    None
                };
                node.frame_id = Some(sub.frame_id.clone());
                node.frame_url = Some(sub.frame_url.clone());
                append(node, hdr.as_deref());
            }
        }
    }
    if truncated {
        let suffix = if scan_limited {
            ", DOM scan incomplete"
        } else {
            ""
        };
        compact_text.push_str(&format!(
            "... [truncated: {omitted_nodes} omitted{suffix}]\n"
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

fn pruned_ax_node(node: &Value, depth: u8) -> Option<PrunedAxNode> {
    if node
        .get("ignored")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    let role = extract_ax_string(node.get("role")).unwrap_or_default();
    let role_lower = role.to_ascii_lowercase();
    if role_lower.is_empty() || REDUNDANT_ROLES.contains(&role_lower.as_str()) {
        return None;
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
        return None;
    }

    let is_editable_input = matches!(
        role_lower.as_str(),
        "textbox" | "searchbox" | "combobox" | "password" | "textfield" | "spinbutton"
    );
    let is_password = role_lower == "password"
        || has_ax_property_bool(node, "password")
        || extract_ax_property_str(node, "inputType")
            .is_some_and(|t| t.eq_ignore_ascii_case("password"))
        || (is_editable_input
            && name.as_deref().is_some_and(|n| {
                let low = n.to_ascii_lowercase();
                low.contains("password") || low.contains("密码") || low.contains("动态口令")
            }));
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
    Some(PrunedAxNode {
        ref_id: String::new(),
        source: BrowserNodeSource::Ax,
        role,
        name,
        value,
        backend_dom_node_id,
        frame_id: None,
        frame_url: None,
        depth,
        interactive,
        is_password,
        disabled,
        checked,
    })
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

fn extract_ax_property_str(node: &Value, prop_name: &str) -> Option<String> {
    let props = node.get("properties")?.as_array()?;
    for p in props {
        if p.get("name").and_then(Value::as_str) == Some(prop_name) {
            return p
                .get("value")
                .and_then(|v| v.get("value"))
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
    }
    None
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
        assert_eq!(snap.ref_to_dom_node.get(&snap.nodes[1].ref_id), Some(&401));
        assert_eq!(snap.ref_to_dom_node.get(&snap.nodes[2].ref_id), Some(&402));
    }

    #[test]
    fn merged_controls_keep_native_roles_and_bind_hidden_checkboxes_to_one_visible_label() {
        let raw = json!({"nodes":[
            {"nodeId":"1","role":{"value":"generic"},"backendDOMNodeId":10},
            {"nodeId":"2","role":{"value":"checkbox"},"backendDOMNodeId":21},
            {"nodeId":"3","role":{"value":"LabelText"},"name":{"value":"Notify"},"backendDOMNodeId":20},
            {"nodeId":"4","role":{"value":"switch"},"name":{"value":"Native switch"},"backendDOMNodeId":30}
        ]});
        let controls = [
            DomControl {
                target: 10,
                checkbox: None,
                name: "Custom".into(),
                checked: None,
                disabled: false,
            },
            DomControl {
                target: 20,
                checkbox: Some(21),
                name: "Notify".into(),
                checked: Some(true),
                disabled: true,
            },
            DomControl {
                target: 30,
                checkbox: None,
                name: "Fallback".into(),
                checked: None,
                disabled: false,
            },
            DomControl {
                target: 40,
                checkbox: None,
                name: "DOM only".into(),
                checked: None,
                disabled: false,
            },
        ];
        let snap =
            prune_with_dom_controls(&raw, "http://localhost", "form", 2048, &controls, false);
        assert_eq!(snap.nodes.len(), 4);
        assert_eq!(snap.nodes[0].source, BrowserNodeSource::Dom);
        let label = &snap.nodes[1];
        assert_eq!(
            (label.source, label.checked, label.disabled),
            (BrowserNodeSource::Label, Some(true), true)
        );
        assert_eq!(snap.ref_to_dom_node[&label.ref_id], 20);
        assert!(!snap.ref_to_dom_node.values().any(|&id| id == 21));
        assert_eq!(
            (snap.nodes[2].source, snap.nodes[2].role.as_str()),
            (BrowserNodeSource::Ax, "switch")
        );
        assert_eq!(snap.nodes[3].name.as_deref(), Some("DOM only"));
        let tiny = prune_with_dom_controls(
            &raw,
            "http://localhost",
            "界".repeat(900),
            512,
            &controls,
            true,
        );
        assert!(tiny.truncated && tiny.compact_text.len() <= 512);
        assert!(tiny.ref_to_dom_node.is_empty());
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

    #[test]
    fn audit_p1_masks_password_input_type_property() {
        let raw = json!({
            "nodes": [
                {
                    "nodeId": "1",
                    "role": { "value": "textbox" },
                    "name": { "value": "Account Secret" },
                    "value": { "value": "hunter2-super-secret" },
                    "properties": [
                        { "name": "inputType", "value": { "value": "password" } }
                    ],
                    "backendDOMNodeId": 77
                }
            ]
        });
        let snap = prune_cdp_ax_tree(&raw, "https://app.local/login", "Login", 2048);
        assert_eq!(snap.nodes.len(), 1);
        assert!(snap.nodes[0].is_password);
        assert_eq!(snap.nodes[0].value.as_deref(), Some("[REDACTED]"));
        assert!(!snap.compact_text.contains("hunter2-super-secret"));
    }
}
