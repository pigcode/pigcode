//! Bidirectional conversions between `pigcode-kb` domain structs and `pigcode-protocol::kb` wire DTOs.

use std::collections::{BTreeMap, HashMap};

use pigcode_kb::{
    AssetsConfig, AssetsStrategy, BacklinkItem, DailyNotesConfig, DataViewDef, DiagnosticKind,
    FieldDef, FieldKind, FilterCmp, FilterConditionExpr, FilterExpr, FilterGroupExpr,
    FilterGroupOp, FilterNotExpr, FilterNotTag, GraphEdge, GraphNode, GraphResult, InboxConfig,
    KbIndex, KbManifest as CoreManifest, LinksConfig, NoteAnchor, NoteDetail, NoteSummary,
    NoteTypeSchema, OutlinkItem, PropertyDiagnostic, SelectOption, SnapshotReason, SnapshotSummary,
    SortDir, SortRule, TemplateDef, TrashItem, TreeNode, ViewGroup, ViewLayout, ViewQueryResult,
    ViewRow, ViewSource, YamlFrontmatter,
};
use pigcode_protocol::domain::{HostId, ProjectId, RunId, ThreadId};
use pigcode_protocol::kb::{
    KbAnchor, KbAnchorKind, KbAssetConfig, KbAssetStrategy, KbBacklinkItem, KbDailyNotesConfig,
    KbDataView, KbDiagnosticKind, KbFieldDef, KbFieldKind, KbFilterExpr, KbFilterOp,
    KbGraphCluster, KbGraphEdge, KbGraphNode, KbGraphResult, KbId, KbInboxConfig, KbLinkKind,
    KbLinksConfig, KbManifest, KbNoteDetail, KbNoteSource, KbNoteSummary, KbNoteType,
    KbOutlinkItem, KbPropertyDiagnostic, KbSchemaChangeKind, KbSelectOption, KbSnapshotId,
    KbSnapshotReason, KbSnapshotSummary, KbSortDirection, KbSortRule, KbTemplateSummary, KbTrashId,
    KbTrashItem, KbTrashItemKind, KbTreeNode, KbTreeNodeKind, KbViewGroup, KbViewLayout,
    KbViewQueryResult, KbViewRow, KbViewSource,
};
use serde_json::{Map, Value};

use super::watcher::WatchedSchemaKind;

#[must_use]
pub fn watched_schema_to_wire(kind: WatchedSchemaKind) -> KbSchemaChangeKind {
    match kind {
        WatchedSchemaKind::Manifest => KbSchemaChangeKind::Manifest,
        WatchedSchemaKind::NoteType => KbSchemaChangeKind::NoteType,
        WatchedSchemaKind::DataView => KbSchemaChangeKind::DataView,
        WatchedSchemaKind::Template => KbSchemaChangeKind::Template,
    }
}

#[must_use]
pub fn link_kind_from_str(raw: &str) -> KbLinkKind {
    match raw {
        "embed" => KbLinkKind::Embed,
        "relation" => KbLinkKind::Relation,
        "markdown_link" => KbLinkKind::MarkdownLink,
        _ => KbLinkKind::Wikilink,
    }
}

#[must_use]
pub fn snapshot_reason_to_wire(reason: SnapshotReason) -> KbSnapshotReason {
    match reason {
        SnapshotReason::Periodic => KbSnapshotReason::Periodic,
        SnapshotReason::AgentWrite => KbSnapshotReason::AgentWrite,
        SnapshotReason::RenameRefactor => KbSnapshotReason::RenameRefactor,
        SnapshotReason::PreDelete => KbSnapshotReason::PreDelete,
        SnapshotReason::Manual => KbSnapshotReason::Manual,
    }
}

#[must_use]
pub fn snapshot_reason_from_wire(reason: KbSnapshotReason) -> SnapshotReason {
    match reason {
        KbSnapshotReason::Periodic => SnapshotReason::Periodic,
        KbSnapshotReason::AgentWrite => SnapshotReason::AgentWrite,
        KbSnapshotReason::RenameRefactor => SnapshotReason::RenameRefactor,
        KbSnapshotReason::PreDelete => SnapshotReason::PreDelete,
        KbSnapshotReason::Manual => SnapshotReason::Manual,
    }
}

#[must_use]
pub fn diagnostic_to_wire(
    diag: &PropertyDiagnostic,
    frontmatter: Option<&Map<String, Value>>,
) -> KbPropertyDiagnostic {
    let kind = match diag.kind {
        DiagnosticKind::MissingRequired => KbDiagnosticKind::MissingRequired,
        DiagnosticKind::TypeMismatch => KbDiagnosticKind::TypeMismatch,
        DiagnosticKind::UnknownOption => KbDiagnosticKind::UnknownOption,
        DiagnosticKind::BrokenRelation => KbDiagnosticKind::BrokenRelation,
    };
    let raw_value = frontmatter.and_then(|fm| fm.get(&diag.field).cloned());
    KbPropertyDiagnostic {
        field_key: diag.field.clone(),
        kind,
        message: diag.message.clone(),
        raw_value,
        suggested_fix: diag.suggested_fix.clone(),
    }
}

#[must_use]
pub fn anchor_to_wire(anchor: &NoteAnchor) -> KbAnchor {
    let kind = match anchor.kind.as_str() {
        "block" => KbAnchorKind::Block,
        _ => KbAnchorKind::Heading,
    };
    KbAnchor {
        kind,
        anchor_id: anchor.anchor_id.clone(),
        label: anchor.label.clone(),
        level: anchor.level,
        line_no: u32::try_from(anchor.line_no).unwrap_or(u32::MAX),
    }
}

/// Extracts typed `KbNoteSource` from a parsed frontmatter map when present.
#[must_use]
pub fn extract_note_source(fm: Option<&Map<String, Value>>) -> Option<KbNoteSource> {
    let obj = fm?.get("source")?.as_object()?;
    let get_str = |snake: &str, camel: &str| {
        obj.get(snake)
            .or_else(|| obj.get(camel))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    };
    let src = KbNoteSource {
        host_id: get_str("host_id", "hostId").map(HostId),
        project_id: get_str("project_id", "projectId").map(ProjectId),
        thread_id: get_str("thread_id", "threadId").map(ThreadId),
        run_id: get_str("run_id", "runId").map(RunId),
        selected_seq: obj
            .get("selected_seq")
            .or_else(|| obj.get("selectedSeq"))
            .and_then(Value::as_u64),
        final_seq: obj
            .get("final_seq")
            .or_else(|| obj.get("finalSeq"))
            .and_then(Value::as_u64),
        item_seqs: obj
            .get("item_seqs")
            .or_else(|| obj.get("itemSeqs"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect(),
        partial: obj.get("partial").and_then(Value::as_bool),
    };
    if src.host_id.is_none()
        && src.project_id.is_none()
        && src.thread_id.is_none()
        && src.run_id.is_none()
    {
        None
    } else {
        Some(src)
    }
}

/// Converts [`KbNoteSource`] into a snake_case YAML-friendly JSON object matching RFC §3.2.
#[must_use]
pub fn note_source_to_value(source: &KbNoteSource) -> Value {
    let mut map = Map::new();
    if let Some(ref host_id) = source.host_id {
        map.insert("host_id".to_owned(), Value::String(host_id.0.clone()));
    }
    if let Some(ref project_id) = source.project_id {
        map.insert("project_id".to_owned(), Value::String(project_id.0.clone()));
    }
    if let Some(ref thread_id) = source.thread_id {
        map.insert("thread_id".to_owned(), Value::String(thread_id.0.clone()));
    }
    if let Some(ref run_id) = source.run_id {
        map.insert("run_id".to_owned(), Value::String(run_id.0.clone()));
    }
    if let Some(seq) = source.selected_seq {
        map.insert("selected_seq".into(), seq.into());
    }
    if let Some(seq) = source.final_seq {
        map.insert("final_seq".into(), seq.into());
    }
    if !source.item_seqs.is_empty() {
        map.insert("item_seqs".into(), serde_json::json!(source.item_seqs));
    }
    if let Some(partial) = source.partial {
        map.insert("partial".into(), partial.into());
    }
    Value::Object(map)
}

#[must_use]
pub fn extract_aliases(fm: Option<&Map<String, Value>>) -> Vec<String> {
    let Some(val) = fm.and_then(|m| m.get("aliases")) else {
        return Vec::new();
    };
    match val {
        Value::Array(arr) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        Value::String(s) if !s.trim().is_empty() => vec![s.trim().to_owned()],
        _ => Vec::new(),
    }
}

/// Count incoming and outgoing edges without materializing neighbor nodes.
#[must_use]
pub fn query_link_counts(index: &KbIndex, note_key: &str) -> (u64, u64) {
    index.note_link_counts(note_key).unwrap_or_default()
}

/// Projects a [`NoteSummary`] + live tags/aliases/link-counts into [`KbNoteSummary`].
#[must_use]
pub fn note_summary_to_wire(index: &KbIndex, summary: &NoteSummary) -> KbNoteSummary {
    let aliases = index.note_aliases(&summary.note_key).unwrap_or_default();
    note_summary_to_wire_with_aliases(index, summary, aliases)
}

/// Projects a [`NoteSummary`] with pre-extracted `aliases` into [`KbNoteSummary`].
#[must_use]
pub fn note_summary_to_wire_with_aliases(
    index: &KbIndex,
    summary: &NoteSummary,
    aliases: Vec<String>,
) -> KbNoteSummary {
    let tags = index.note_tags(&summary.note_key).unwrap_or_default();
    let (backlink_count, outlink_count) = query_link_counts(index, &summary.note_key);
    KbNoteSummary {
        content_sha256: Some(summary.content_sha256.clone()),
        note_key: summary.note_key.clone(),
        note_id: summary.note_id.clone(),
        rel_path: summary.rel_path.clone(),
        folder: summary.folder.clone(),
        title: summary.title.clone(),
        note_type: summary.note_type.clone(),
        aliases,
        tags,
        revision: summary.revision.max(0) as u64,
        byte_size: summary.byte_size.max(0) as u64,
        word_count: summary.word_count.max(0) as u64,
        backlink_count,
        outlink_count,
        has_frontmatter: summary.has_frontmatter,
        created_at: summary.created_at.clone(),
        updated_at: summary.updated_at.clone(),
    }
}

/// Projects a [`NoteDetail`] into the full wire [`KbNoteDetail`].
#[must_use]
pub fn note_detail_to_wire(index: &KbIndex, detail: NoteDetail) -> KbNoteDetail {
    let (backlink_count, outlink_count) = query_link_counts(index, &detail.note_key);
    let aliases = extract_aliases(detail.frontmatter.as_ref());
    let source = extract_note_source(detail.frontmatter.as_ref());
    let diagnostics = detail
        .diagnostics
        .iter()
        .map(|d| diagnostic_to_wire(d, detail.frontmatter.as_ref()))
        .collect();
    let anchors = detail.anchors.iter().map(anchor_to_wire).collect();

    let properties: BTreeMap<String, Value> = detail
        .frontmatter
        .as_ref()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();

    let summary = KbNoteSummary {
        content_sha256: Some(detail.content_sha256.clone()),
        note_key: detail.note_key,
        note_id: detail.note_id,
        rel_path: detail.rel_path,
        folder: detail.folder,
        title: detail.title,
        note_type: detail.note_type,
        aliases,
        tags: detail.tags,
        revision: detail.revision.max(0) as u64,
        byte_size: detail.content.len() as u64,
        word_count: detail.word_count.max(0) as u64,
        backlink_count,
        outlink_count,
        has_frontmatter: detail.frontmatter.is_some(),
        created_at: detail.created_at,
        updated_at: detail.updated_at,
    };

    KbNoteDetail {
        summary,
        raw_content: detail.content,
        body: detail.body,
        content_sha256: detail.content_sha256,
        properties,
        source,
        diagnostics,
        anchors,
    }
}

/// Converts a `pigcode-kb` [`TreeNode`] tree into wire [`KbTreeNode`] items, optionally filtering
/// assets and enriching note/asset metadata from `index`.
#[must_use]
pub fn tree_nodes_to_wire(
    index: &KbIndex,
    nodes: Vec<TreeNode>,
    include_assets: bool,
) -> Vec<KbTreeNode> {
    let notes_by_path: HashMap<String, NoteSummary> = index
        .list_notes(None)
        .unwrap_or_default()
        .into_iter()
        .map(|n| (n.rel_path.clone(), n))
        .collect();
    let assets_by_path: HashMap<String, pigcode_kb::AssetRecord> = index
        .list_assets()
        .unwrap_or_default()
        .into_iter()
        .map(|a| (a.rel_path.clone(), a))
        .collect();

    convert_tree_list(nodes, include_assets, &notes_by_path, &assets_by_path)
}

fn convert_tree_list(
    nodes: Vec<TreeNode>,
    include_assets: bool,
    notes_by_path: &HashMap<String, NoteSummary>,
    assets_by_path: &HashMap<String, pigcode_kb::AssetRecord>,
) -> Vec<KbTreeNode> {
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        if node.is_asset && !include_assets {
            continue;
        }
        let kind = if node.is_dir {
            KbTreeNodeKind::Folder
        } else if node.is_asset {
            KbTreeNodeKind::Asset
        } else {
            KbTreeNodeKind::Note
        };
        let children =
            convert_tree_list(node.children, include_assets, notes_by_path, assets_by_path);
        if kind == KbTreeNodeKind::Folder && !include_assets && children.is_empty() {
            continue;
        }
        let note_meta = (!node.is_dir && !node.is_asset)
            .then(|| notes_by_path.get(&node.rel_path))
            .flatten();
        let asset_meta = node
            .is_asset
            .then(|| assets_by_path.get(&node.rel_path))
            .flatten();

        out.push(KbTreeNode {
            content_sha256: note_meta.map(|m| m.content_sha256.clone()),
            kind,
            name: node.name,
            rel_path: node.rel_path,
            note_key: node.note_key,
            note_id: note_meta.and_then(|m| m.note_id.clone()),
            title: node.title,
            note_type: node.note_type,
            mime_type: asset_meta.map(|a| a.mime_type.clone()),
            byte_size: note_meta
                .map(|m| m.byte_size.max(0) as u64)
                .or_else(|| asset_meta.map(|a| a.byte_size.max(0) as u64)),
            updated_at: note_meta.map(|m| m.updated_at.clone()),
            children,
        });
    }
    out
}

#[must_use]
pub fn manifest_from_wire(m: &KbManifest) -> CoreManifest {
    CoreManifest {
        schema_version: m.schema_version.max(1),
        format: if m.format.trim().is_empty() {
            pigcode_kb::FORMAT_V1.to_owned()
        } else {
            m.format.clone()
        },
        name: m.name.clone(),
        description: m.description.clone(),
        assets: AssetsConfig {
            strategy: match m.assets.strategy {
                KbAssetStrategy::CentralFolder => AssetsStrategy::CentralFolder,
                KbAssetStrategy::SameFolder | KbAssetStrategy::Subfolder => {
                    AssetsStrategy::Colocated
                }
            },
            dir: m.assets.dir.clone(),
            dedup_by_hash: m.assets.dedup_by_hash,
        },
        daily_notes: DailyNotesConfig {
            enabled: m.daily_notes.enabled,
            dir: m.daily_notes.dir.clone(),
            filename_pattern: m.daily_notes.filename_pattern.clone(),
            template: m.daily_notes.template.clone(),
        },
        inbox: InboxConfig {
            enabled: m.inbox.enabled,
            dir: m.inbox.dir.clone(),
        },
        links: LinksConfig {
            auto_update_on_rename: m.links.auto_update_on_rename,
        },
        ignore_globs: m.ignore_globs.clone(),
    }
}

#[must_use]
pub fn manifest_to_wire(m: &CoreManifest) -> KbManifest {
    KbManifest {
        schema_version: m.schema_version,
        format: m.format.clone(),
        name: m.name.clone(),
        description: m.description.clone(),
        assets: KbAssetConfig {
            strategy: match m.assets.strategy {
                AssetsStrategy::CentralFolder => KbAssetStrategy::CentralFolder,
                AssetsStrategy::Colocated => KbAssetStrategy::SameFolder,
            },
            dir: m.assets.dir.clone(),
            dedup_by_hash: m.assets.dedup_by_hash,
        },
        daily_notes: KbDailyNotesConfig {
            enabled: m.daily_notes.enabled,
            dir: m.daily_notes.dir.clone(),
            filename_pattern: m.daily_notes.filename_pattern.clone(),
            template: m.daily_notes.template.clone(),
        },
        inbox: KbInboxConfig {
            enabled: m.inbox.enabled,
            dir: m.inbox.dir.clone(),
        },
        links: KbLinksConfig {
            auto_update_on_rename: m.links.auto_update_on_rename,
        },
        ignore_globs: m.ignore_globs.clone(),
    }
}

#[must_use]
pub fn field_kind_to_wire(k: FieldKind) -> KbFieldKind {
    match k {
        FieldKind::Text => KbFieldKind::Text,
        FieldKind::Number => KbFieldKind::Number,
        FieldKind::Boolean => KbFieldKind::Boolean,
        FieldKind::Date => KbFieldKind::Date,
        FieldKind::Datetime => KbFieldKind::Datetime,
        FieldKind::Select => KbFieldKind::Select,
        FieldKind::MultiSelect => KbFieldKind::MultiSelect,
        FieldKind::Relation => KbFieldKind::Relation,
        FieldKind::Url => KbFieldKind::Url,
    }
}

#[must_use]
pub fn field_kind_from_wire(k: KbFieldKind) -> FieldKind {
    match k {
        KbFieldKind::Text => FieldKind::Text,
        KbFieldKind::Number => FieldKind::Number,
        KbFieldKind::Boolean => FieldKind::Boolean,
        KbFieldKind::Date => FieldKind::Date,
        KbFieldKind::Datetime => FieldKind::Datetime,
        KbFieldKind::Select => FieldKind::Select,
        KbFieldKind::MultiSelect => FieldKind::MultiSelect,
        KbFieldKind::Relation => FieldKind::Relation,
        KbFieldKind::Url => FieldKind::Url,
    }
}

#[must_use]
pub fn note_type_to_wire(nt: &NoteTypeSchema) -> KbNoteType {
    KbNoteType {
        schema_version: nt.schema_version,
        slug: nt.slug.clone(),
        name: nt.name.clone(),
        icon: nt.icon.clone(),
        color: nt.color.clone(),
        default_folder: nt.default_folder.clone(),
        default_template: nt.default_template.clone(),
        fields: nt
            .fields
            .iter()
            .map(|f| KbFieldDef {
                key: f.key.clone(),
                label: f.label.clone(),
                kind: field_kind_to_wire(f.kind),
                required: f.required,
                multiple: f.multiple,
                default_value: f.default.clone(),
                options: f
                    .options
                    .iter()
                    .map(|o| KbSelectOption {
                        value: o.value.clone(),
                        label: o.label.clone(),
                        color: o.color.clone(),
                    })
                    .collect(),
                target_types: f.target_types.clone(),
                description: f.description.clone(),
            })
            .collect(),
    }
}

#[must_use]
pub fn note_type_from_wire(nt: &KbNoteType) -> NoteTypeSchema {
    NoteTypeSchema {
        schema_version: nt.schema_version.max(1),
        slug: nt.slug.clone(),
        name: nt.name.clone(),
        icon: nt.icon.clone(),
        color: nt.color.clone(),
        default_folder: nt.default_folder.clone(),
        default_template: nt.default_template.clone(),
        fields: nt
            .fields
            .iter()
            .map(|f| FieldDef {
                key: f.key.clone(),
                label: f.label.clone(),
                kind: field_kind_from_wire(f.kind),
                required: f.required,
                default: f.default_value.clone(),
                options: f
                    .options
                    .iter()
                    .map(|o| SelectOption {
                        value: o.value.clone(),
                        label: o.label.clone(),
                        color: o.color.clone(),
                    })
                    .collect(),
                multiple: f.multiple,
                target_types: f.target_types.clone(),
                description: f.description.clone(),
            })
            .collect(),
    }
}

#[must_use]
pub fn filter_expr_to_wire(expr: &FilterExpr) -> KbFilterExpr {
    match expr {
        FilterExpr::Group(g) => {
            let conditions = g.conditions.iter().map(filter_expr_to_wire).collect();
            match g.op {
                FilterGroupOp::And => KbFilterExpr::And { conditions },
                FilterGroupOp::Or => KbFilterExpr::Or { conditions },
            }
        }
        FilterExpr::Not(n) => KbFilterExpr::Not {
            condition: Box::new(filter_expr_to_wire(&n.condition)),
        },
        FilterExpr::Condition(c) => KbFilterExpr::Condition {
            field: c.field.clone(),
            cmp: match c.cmp {
                FilterCmp::Eq => KbFilterOp::Eq,
                FilterCmp::Neq => KbFilterOp::Neq,
                FilterCmp::Gt => KbFilterOp::Gt,
                FilterCmp::Gte => KbFilterOp::Gte,
                FilterCmp::Lt => KbFilterOp::Lt,
                FilterCmp::Lte => KbFilterOp::Lte,
                FilterCmp::Contains => KbFilterOp::Contains,
                FilterCmp::StartsWith => KbFilterOp::StartsWith,
                FilterCmp::In => KbFilterOp::In,
                FilterCmp::IsEmpty => KbFilterOp::IsEmpty,
                FilterCmp::IsNotEmpty => KbFilterOp::IsNotEmpty,
                FilterCmp::WithinDays => KbFilterOp::WithinDays,
            },
            value: c.value.clone(),
        },
    }
}

#[must_use]
pub fn filter_expr_from_wire(expr: &KbFilterExpr) -> FilterExpr {
    match expr {
        KbFilterExpr::And { conditions } => FilterExpr::Group(FilterGroupExpr {
            op: FilterGroupOp::And,
            conditions: conditions.iter().map(filter_expr_from_wire).collect(),
        }),
        KbFilterExpr::Or { conditions } => FilterExpr::Group(FilterGroupExpr {
            op: FilterGroupOp::Or,
            conditions: conditions.iter().map(filter_expr_from_wire).collect(),
        }),
        KbFilterExpr::Not { condition } => FilterExpr::Not(FilterNotExpr {
            op: FilterNotTag::Not,
            condition: Box::new(filter_expr_from_wire(condition)),
        }),
        KbFilterExpr::Condition { field, cmp, value } => {
            FilterExpr::Condition(FilterConditionExpr {
                field: field.clone(),
                cmp: match cmp {
                    KbFilterOp::Eq => FilterCmp::Eq,
                    KbFilterOp::Neq => FilterCmp::Neq,
                    KbFilterOp::Gt => FilterCmp::Gt,
                    KbFilterOp::Gte => FilterCmp::Gte,
                    KbFilterOp::Lt => FilterCmp::Lt,
                    KbFilterOp::Lte => FilterCmp::Lte,
                    KbFilterOp::Contains => FilterCmp::Contains,
                    KbFilterOp::StartsWith => FilterCmp::StartsWith,
                    KbFilterOp::In => FilterCmp::In,
                    KbFilterOp::IsEmpty => FilterCmp::IsEmpty,
                    KbFilterOp::IsNotEmpty => FilterCmp::IsNotEmpty,
                    KbFilterOp::WithinDays => FilterCmp::WithinDays,
                },
                value: value.clone(),
            })
        }
    }
}

#[must_use]
pub fn data_view_to_wire(v: &DataViewDef) -> KbDataView {
    KbDataView {
        schema_version: v.schema_version,
        slug: v.slug.clone(),
        name: v.name.clone(),
        layout: match v.layout {
            ViewLayout::Table => KbViewLayout::Table,
            ViewLayout::Card => KbViewLayout::Card,
            ViewLayout::Board => KbViewLayout::Board,
        },
        source: KbViewSource {
            note_types: v.source.note_types.clone(),
            folder_prefix: v.source.folder_prefix.clone(),
            tags: v.source.tags.clone(),
        },
        filter: v.filter.as_ref().map(filter_expr_to_wire),
        sort: v
            .sort
            .iter()
            .map(|s| KbSortRule {
                field: s.field.clone(),
                dir: match s.dir {
                    SortDir::Asc => KbSortDirection::Asc,
                    SortDir::Desc => KbSortDirection::Desc,
                },
            })
            .collect(),
        group_by: v.group_by.clone(),
        columns: v.columns.clone(),
    }
}

#[must_use]
pub fn data_view_from_wire(v: &KbDataView) -> DataViewDef {
    DataViewDef {
        schema_version: v.schema_version.max(1),
        slug: v.slug.clone(),
        name: v.name.clone(),
        layout: match v.layout {
            KbViewLayout::Table => ViewLayout::Table,
            KbViewLayout::Card => ViewLayout::Card,
            KbViewLayout::Board => ViewLayout::Board,
        },
        source: ViewSource {
            note_types: v.source.note_types.clone(),
            folder_prefix: v.source.folder_prefix.clone(),
            tags: v.source.tags.clone(),
        },
        filter: v.filter.as_ref().map(filter_expr_from_wire),
        sort: v
            .sort
            .iter()
            .map(|s| SortRule {
                field: s.field.clone(),
                dir: match s.dir {
                    KbSortDirection::Asc => SortDir::Asc,
                    KbSortDirection::Desc => SortDir::Desc,
                },
            })
            .collect(),
        group_by: v.group_by.clone(),
        columns: v.columns.clone(),
    }
}

#[must_use]
pub fn view_query_result_to_wire(
    index: &KbIndex,
    view: Option<KbDataView>,
    res: ViewQueryResult,
    next_cursor: Option<String>,
) -> KbViewQueryResult {
    let convert_row = |row: ViewRow| -> KbViewRow {
        let aliases = extract_aliases(Some(&row.fields));
        let summary = index
            .get_note_summary_by_key(&row.note_key)
            .ok()
            .flatten()
            .map(|s| note_summary_to_wire_with_aliases(index, &s, aliases.clone()))
            .unwrap_or_else(|| KbNoteSummary {
                content_sha256: None,
                note_key: row.note_key.clone(),
                note_id: None,
                rel_path: row.rel_path.clone(),
                folder: row.folder.clone(),
                title: row.title.clone(),
                note_type: row.note_type.clone(),
                aliases,
                tags: row.tags.clone(),
                revision: 1,
                byte_size: 0,
                word_count: row.word_count.max(0) as u64,
                backlink_count: row.backlink_count as u64,
                outlink_count: row.outlink_count as u64,
                has_frontmatter: !row.fields.is_empty(),
                created_at: row.created_at.clone(),
                updated_at: row.updated_at.clone(),
            });
        let diagnostics = index
            .note_diagnostics(&row.note_key)
            .unwrap_or_default()
            .iter()
            .map(|d| diagnostic_to_wire(d, Some(&row.fields)))
            .collect();
        let values: BTreeMap<String, Value> = row.fields.into_iter().collect();
        KbViewRow {
            note: summary,
            values,
            diagnostics,
        }
    };

    let rows: Vec<_> = res.rows.into_iter().map(convert_row).collect();
    // A grouped row is already hydrated for this page. Reuse its summary,
    // diagnostics and properties instead of querying SQLite twice per row.
    let by_path: HashMap<_, _> = rows.iter().map(|r| (r.note.rel_path.as_str(), r)).collect();
    let groups = res
        .groups
        .into_iter()
        .map(|g: ViewGroup| {
            let group_rows = g
                .items
                .iter()
                .filter_map(|r| by_path.get(r.rel_path.as_str()).copied().cloned())
                .collect();
            let total_count = g.total_count as u64;
            KbViewGroup {
                key: (!g.key.is_empty()).then_some(g.key),
                label: g.label,
                total_count,
                rows: group_rows,
            }
        })
        .collect();

    KbViewQueryResult {
        view,
        columns: res.columns,
        total_count: res.total_count as u64,
        rows,
        groups,
        next_cursor,
    }
}

#[must_use]
pub fn backlink_to_wire(item: BacklinkItem) -> KbBacklinkItem {
    KbBacklinkItem {
        source_note_key: item.source_note_key,
        source_rel_path: item.source_rel_path,
        source_title: item.source_title,
        raw_target: item.raw_target,
        subpath: item.subpath,
        alias: item.alias,
        kind: link_kind_from_str(&item.kind),
        context_snippet: (!item.context_snippet.is_empty()).then_some(item.context_snippet),
        line_no: None,
    }
}

#[must_use]
pub fn outlink_to_wire(item: OutlinkItem) -> KbOutlinkItem {
    KbOutlinkItem {
        raw_target: item.raw_target,
        normalized_key: item.normalized_key,
        target_note_key: item.target_note_key,
        target_rel_path: item.target_rel_path,
        target_title: (!item.target_title.is_empty()).then_some(item.target_title),
        subpath: item.subpath,
        alias: item.alias,
        kind: link_kind_from_str(&item.kind),
        is_ghost: item.is_ghost,
        byte_start: item.byte_start.map(|v| v as u64),
        byte_end: item.byte_end.map(|v| v as u64),
    }
}

#[must_use]
pub fn graph_result_to_wire(
    kb_id: KbId,
    res: GraphResult,
    max_nodes: Option<u32>,
    filter_note_types: &[String],
) -> KbGraphResult {
    let mut nodes: Vec<GraphNode> = res.nodes;
    if !filter_note_types.is_empty() {
        nodes.retain(|n| {
            n.is_ghost
                || n.note_type
                    .as_deref()
                    .is_some_and(|nt| filter_note_types.iter().any(|allowed| allowed == nt))
        });
    }

    let mut truncated = false;
    if let Some(limit) = max_nodes.map(|v| v as usize)
        && limit > 0
        && nodes.len() > limit
    {
        // Keep center node first, then highest-degree nodes.
        let center = res.center_id.as_deref();
        nodes.sort_by(|a, b| {
            let a_center = center == Some(a.id.as_str());
            let b_center = center == Some(b.id.as_str());
            b_center
                .cmp(&a_center)
                .then_with(|| (b.in_degree + b.out_degree).cmp(&(a.in_degree + a.out_degree)))
                .then_with(|| a.id.cmp(&b.id))
        });
        nodes.truncate(limit);
        truncated = true;
    }

    let kept_ids: std::collections::HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    let edges: Vec<KbGraphEdge> = res
        .edges
        .into_iter()
        .filter(|e: &GraphEdge| {
            kept_ids.contains(e.source.as_str()) && kept_ids.contains(e.target.as_str())
        })
        .map(|e| KbGraphEdge {
            source: e.source,
            target: e.target,
            kind: link_kind_from_str(&e.kind),
            weight: u32::try_from(e.weight).unwrap_or(u32::MAX),
        })
        .collect();

    // Cluster nodes by top-level folder or note type for global graph visualization.
    let mut cluster_counts: BTreeMap<String, u32> = BTreeMap::new();
    let wire_nodes: Vec<KbGraphNode> = nodes
        .into_iter()
        .map(|n| {
            let cluster_id = n
                .note_type
                .clone()
                .map(|t| format!("type:{t}"))
                .or_else(|| {
                    n.folder
                        .as_deref()
                        .filter(|f| !f.is_empty())
                        .map(|f| format!("folder:{}", f.split('/').next().unwrap_or(f)))
                });
            if let Some(ref cid) = cluster_id {
                *cluster_counts.entry(cid.clone()).or_insert(0) += 1;
            }
            let degree =
                u32::try_from(n.in_degree.saturating_add(n.out_degree)).unwrap_or(u32::MAX);
            KbGraphNode {
                note_key: (!n.is_ghost).then(|| n.id.clone()),
                id: n.id,
                rel_path: n.rel_path,
                label: n.label,
                note_type: n.note_type,
                folder: n.folder,
                tags: n.tags,
                is_ghost: n.is_ghost,
                degree,
                cluster_id,
            }
        })
        .collect();

    let clusters = cluster_counts
        .into_iter()
        .map(|(id, node_count)| {
            let label = id
                .split_once(':')
                .map_or_else(|| id.clone(), |(_, name)| name.to_owned());
            KbGraphCluster {
                id,
                label,
                node_count,
                color: None,
            }
        })
        .collect();

    KbGraphResult {
        kb_id,
        center_node_id: res.center_id,
        nodes: wire_nodes,
        edges,
        clusters,
        truncated,
    }
}

#[must_use]
pub fn snapshot_summary_to_wire(snap: SnapshotSummary) -> KbSnapshotSummary {
    KbSnapshotSummary {
        id: KbSnapshotId(snap.id),
        batch_group_id: snap.batch_group_id,
        note_key: snap.note_key,
        rel_path: snap.rel_path,
        revision: snap.revision.max(0) as u64,
        reason: snapshot_reason_to_wire(snap.reason),
        actor: snap.actor,
        byte_size: snap.byte_size.max(0) as u64,
        created_at: snap.created_at,
    }
}

#[must_use]
pub fn trash_item_to_wire(item: TrashItem) -> KbTrashItem {
    let item_kind = match item.item_kind.as_str() {
        "asset" => KbTrashItemKind::Asset,
        _ => KbTrashItemKind::Note,
    };
    KbTrashItem {
        id: KbTrashId(item.id),
        item_kind,
        original_path: item.original_path,
        note_id: item.note_id,
        title: item.title,
        byte_size: item.byte_size.max(0) as u64,
        deleted_by: item.deleted_by,
        deleted_at: item.deleted_at,
        expires_at: item.expires_at,
    }
}

/// Projects a [`TemplateDef`] into a wire [`KbTemplateSummary`], scanning `{{var}}` placeholders
/// and frontmatter `type:` / `title:` metadata.
#[must_use]
pub fn template_def_to_wire(tpl: &TemplateDef) -> KbTemplateSummary {
    let (fm_opt, _, _) = YamlFrontmatter::split_markdown(&tpl.content);
    let note_type = fm_opt
        .as_ref()
        .and_then(|fm| fm.note_type().map(ToOwned::to_owned));
    let name = fm_opt
        .as_ref()
        .and_then(|fm| fm.title().map(ToOwned::to_owned))
        .unwrap_or_else(|| tpl.slug.clone());

    let mut vars = Vec::new();
    let mut rest = tpl.content.as_str();
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        if let Some(end) = after.find("}}") {
            let var_name = after[..end].trim();
            if !var_name.is_empty() && var_name.len() <= 32 && !vars.iter().any(|v| v == var_name) {
                vars.push(var_name.to_owned());
            }
            rest = &after[end + 2..];
        } else {
            break;
        }
    }

    KbTemplateSummary {
        slug: tpl.slug.clone(),
        name,
        rel_path: tpl.rel_path.clone(),
        note_type,
        variables: vars,
    }
}
