//! Backlinks, outlinks, local N-hop graph, and global knowledge graph queries.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::Path;

use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::index::KbIndex;
use crate::model::clamp_to_char_boundary;
use crate::ulid::resolve_path_within_root;

/// An incoming link pointing to a target note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BacklinkItem {
    pub source_note_key: String,
    pub source_rel_path: String,
    pub source_title: String,
    pub raw_target: String,
    pub subpath: Option<String>,
    pub alias: Option<String>,
    pub kind: String,
    pub byte_start: Option<usize>,
    pub byte_end: Option<usize>,
    pub context_snippet: String,
}

/// An outgoing link originating from a source note (resolved or ghost).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutlinkItem {
    pub target_note_key: Option<String>,
    pub target_rel_path: Option<String>,
    pub target_title: String,
    pub is_ghost: bool,
    pub raw_target: String,
    pub normalized_key: String,
    pub subpath: Option<String>,
    pub alias: Option<String>,
    pub kind: String,
    pub byte_start: Option<usize>,
    pub byte_end: Option<usize>,
}

/// A node in a local or global knowledge graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphNode {
    pub id: String,
    pub label: String,
    pub rel_path: Option<String>,
    pub note_type: Option<String>,
    pub folder: Option<String>,
    pub is_ghost: bool,
    pub in_degree: usize,
    pub out_degree: usize,
    pub tags: Vec<String>,
}

/// A directed edge between two nodes in a knowledge graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    pub kind: String,
    pub weight: usize,
}

/// Knowledge graph query result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GraphResult {
    pub center_id: Option<String>,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

/// Queries all incoming backlinks for `target_note_key`, attaching line context snippets from disk.
pub fn query_backlinks(
    index: &KbIndex,
    kb_root: &Path,
    target_note_key: &str,
) -> Result<Vec<BacklinkItem>, EngineError> {
    let mut stmt = index.conn().prepare(
        "SELECT l.source_note_key, n.rel_path, n.title, l.raw_target, l.subpath,
                l.alias, l.kind, l.byte_start, l.byte_end
         FROM links l
         JOIN notes n ON n.note_key = l.source_note_key
         WHERE l.target_note_key = ?1
         ORDER BY n.rel_path ASC, l.id ASC",
    )?;
    let rows = stmt.query_map(params![target_note_key], |row| {
        let bs: Option<i64> = row.get(7)?;
        let be: Option<i64> = row.get(8)?;
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<String>>(5)?,
            row.get::<_, String>(6)?,
            bs.map(|v| v.max(0) as usize),
            be.map(|v| v.max(0) as usize),
        ))
    })?;

    let mut file_cache: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();
    for r in rows {
        let (src_key, src_path, src_title, raw_target, subpath, alias, kind, byte_start, byte_end) =
            r?;
        let context_snippet = if let (Some(bs), Some(be)) = (byte_start, byte_end) {
            let content = file_cache.entry(src_path.clone()).or_insert_with(|| {
                resolve_path_within_root(kb_root, &src_path)
                    .ok()
                    .and_then(|p| fs::read_to_string(p).ok())
                    .unwrap_or_default()
            });
            extract_line_context(content, bs, be)
        } else {
            format!("Property relation -> {raw_target}")
        };
        out.push(BacklinkItem {
            source_note_key: src_key,
            source_rel_path: src_path,
            source_title: src_title,
            raw_target,
            subpath,
            alias,
            kind,
            byte_start,
            byte_end,
            context_snippet,
        });
    }
    Ok(out)
}

// Attachments have their own index and are not ghost notes. Check
// membership at read time so a later upload/delete needs no note rewrite.
fn existing_asset(
    index: &KbIndex,
    source: &str,
    raw: &str,
    kind: &str,
) -> Result<bool, EngineError> {
    if !matches!(kind, "embed" | "markdown_link" | "wikilink") {
        return Ok(false);
    }
    let exists = |path: &str| -> Result<bool, EngineError> {
        Ok(index
            .conn()
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM assets WHERE rel_path=?1)")?
            .query_row([path], |row| row.get::<_, bool>(0))?)
    };
    if kind != "markdown_link" && exists(raw.trim_start_matches('/'))? {
        return Ok(true);
    }
    let mut folder = index
        .conn()
        .prepare_cached("SELECT folder FROM notes WHERE note_key=?1")?;
    let folder = folder.query_row([source], |r| r.get::<_, String>(0))?;
    let Some(path) = crate::index::resolve_markdown_path(&folder, raw) else {
        return Ok(false);
    };
    exists(&path)
}

/// Queries all outgoing links (resolved notes and unresolved ghost nodes) from `source_note_key`.
pub fn query_outlinks(
    index: &KbIndex,
    source_note_key: &str,
) -> Result<Vec<OutlinkItem>, EngineError> {
    let mut stmt = index.conn().prepare(
        "SELECT l.target_note_key, n.rel_path, n.title, l.raw_target, l.normalized_key,
                l.subpath, l.alias, l.kind, l.byte_start, l.byte_end
         FROM links l
         LEFT JOIN notes n ON n.note_key = l.target_note_key
         WHERE l.source_note_key = ?1
         ORDER BY l.id ASC",
    )?;
    let rows = stmt.query_map(params![source_note_key], |row| {
        let target_key: Option<String> = row.get(0)?;
        let target_path: Option<String> = row.get(1)?;
        let target_title: Option<String> = row.get(2)?;
        let raw_target: String = row.get(3)?;
        let normalized_key: String = row.get(4)?;
        let bs: Option<i64> = row.get(8)?;
        let be: Option<i64> = row.get(9)?;
        let is_ghost = target_key.is_none();
        Ok(OutlinkItem {
            target_note_key: target_key,
            target_rel_path: target_path,
            target_title: target_title.unwrap_or_else(|| raw_target.clone()),
            is_ghost,
            raw_target,
            normalized_key,
            subpath: row.get(5)?,
            alias: row.get(6)?,
            kind: row.get(7)?,
            byte_start: bs.map(|v| v.max(0) as usize),
            byte_end: be.map(|v| v.max(0) as usize),
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        let link = r?;
        if link.is_ghost && existing_asset(index, source_note_key, &link.raw_target, &link.kind)? {
            continue;
        }
        out.push(link);
    }
    Ok(out)
}

/// Builds a local N-hop neighborhood graph around `center_note_key`.
pub fn query_local_graph(
    index: &KbIndex,
    center_note_key: &str,
    depth: u8,
    include_ghosts: bool,
) -> Result<GraphResult, EngineError> {
    let max_depth = depth.clamp(1, 4);
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<(String, u8)> = VecDeque::new();
    visited.insert(center_note_key.to_string());
    queue.push_back((center_note_key.to_string(), 0));

    let mut raw_edges: Vec<(String, String, String, String)> = Vec::new(); // (src, dst, kind, ghost_label)
    let mut ghost_labels: HashMap<String, String> = HashMap::new();

    while let Some((cur, d)) = queue.pop_front() {
        if d >= max_depth || cur.starts_with("ghost:") {
            continue;
        }
        // Outgoing edges
        let mut out_stmt = index.conn().prepare(
            "SELECT target_note_key, normalized_key, raw_target, kind
             FROM links WHERE source_note_key = ?1",
        )?;
        let out_rows = out_stmt.query_map(params![cur], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for r in out_rows {
            let (target_opt, norm_key, raw_target, kind) = r?;
            if let Some(target_key) = target_opt {
                if target_key != cur {
                    raw_edges.push((cur.clone(), target_key.clone(), kind, String::new()));
                    if visited.insert(target_key.clone()) {
                        queue.push_back((target_key, d + 1));
                    }
                }
            } else if include_ghosts
                && !norm_key.is_empty()
                && !existing_asset(index, &cur, &raw_target, &kind)?
            {
                let ghost_id = format!("ghost:{norm_key}");
                ghost_labels
                    .entry(ghost_id.clone())
                    .or_insert_with(|| raw_target.clone());
                raw_edges.push((cur.clone(), ghost_id.clone(), kind, raw_target));
                visited.insert(ghost_id);
            }
        }

        // Incoming edges
        let mut in_stmt = index
            .conn()
            .prepare("SELECT source_note_key, kind FROM links WHERE target_note_key = ?1")?;
        let in_rows = in_stmt.query_map(params![cur], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for r in in_rows {
            let (src_key, kind) = r?;
            if src_key != cur {
                raw_edges.push((src_key.clone(), cur.clone(), kind, String::new()));
                if visited.insert(src_key.clone()) {
                    queue.push_back((src_key, d + 1));
                }
            }
        }
    }

    assemble_graph(
        index,
        Some(center_note_key.to_string()),
        &visited,
        &ghost_labels,
        raw_edges,
    )
}

/// Builds the global knowledge graph (optionally filtered by folder prefix or tag, with ghost nodes).
pub fn query_global_graph(
    index: &KbIndex,
    include_ghosts: bool,
    filter_folder: Option<&str>,
    filter_tag: Option<&str>,
) -> Result<GraphResult, EngineError> {
    let notes = index.list_notes(filter_folder)?;
    let mut allowed: HashSet<String> = HashSet::new();
    let tag_filter = filter_tag
        .map(|t| t.trim().trim_start_matches('#').to_string())
        .filter(|t| !t.is_empty());

    let tag_allowed: Option<HashSet<String>> = if let Some(ref tf) = tag_filter {
        let mut stmt = index
            .conn()
            .prepare("SELECT note_key FROM note_tags WHERE tag = ?1")?;
        let rows = stmt.query_map(params![tf], |r| r.get::<_, String>(0))?;
        let mut set = HashSet::new();
        for r in rows {
            set.insert(r?);
        }
        Some(set)
    } else {
        None
    };

    for n in &notes {
        if let Some(ref set) = tag_allowed
            && !set.contains(&n.note_key)
        {
            continue;
        }
        allowed.insert(n.note_key.clone());
    }

    let mut raw_edges: Vec<(String, String, String, String)> = Vec::new();
    let mut ghost_labels: HashMap<String, String> = HashMap::new();
    let mut node_ids = allowed.clone();

    let mut stmt = index.conn().prepare(
        "SELECT source_note_key, target_note_key, normalized_key, raw_target, kind FROM links",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;

    for r in rows {
        let (src, target_opt, norm_key, raw_target, kind) = r?;
        if !allowed.contains(&src) {
            continue;
        }
        if let Some(dst) = target_opt {
            if allowed.contains(&dst) && src != dst {
                raw_edges.push((src, dst, kind, String::new()));
            }
        } else if include_ghosts
            && !norm_key.is_empty()
            && !existing_asset(index, &src, &raw_target, &kind)?
        {
            let ghost_id = format!("ghost:{norm_key}");
            ghost_labels
                .entry(ghost_id.clone())
                .or_insert_with(|| raw_target.clone());
            node_ids.insert(ghost_id.clone());
            raw_edges.push((src, ghost_id, kind, raw_target));
        }
    }

    assemble_graph(index, None, &node_ids, &ghost_labels, raw_edges)
}

fn assemble_graph(
    index: &KbIndex,
    center_id: Option<String>,
    node_ids: &HashSet<String>,
    ghost_labels: &HashMap<String, String>,
    raw_edges: Vec<(String, String, String, String)>,
) -> Result<GraphResult, EngineError> {
    // Deduplicate & weight edges by `(source, target, kind)`.
    let mut edge_counts: HashMap<(String, String, String), usize> = HashMap::new();
    for (src, dst, kind, _) in raw_edges {
        if node_ids.contains(&src) && node_ids.contains(&dst) {
            *edge_counts.entry((src, dst, kind)).or_insert(0) += 1;
        }
    }

    let mut in_deg: HashMap<String, usize> = HashMap::new();
    let mut out_deg: HashMap<String, usize> = HashMap::new();
    let mut edges: Vec<GraphEdge> = edge_counts
        .into_iter()
        .map(|((source, target, kind), weight)| {
            *out_deg.entry(source.clone()).or_insert(0) += 1;
            *in_deg.entry(target.clone()).or_insert(0) += 1;
            GraphEdge {
                source,
                target,
                kind,
                weight,
            }
        })
        .collect();
    edges.sort_by(|a, b| {
        a.source
            .cmp(&b.source)
            .then_with(|| a.target.cmp(&b.target))
            .then_with(|| a.kind.cmp(&b.kind))
    });

    let mut nodes: Vec<GraphNode> = Vec::with_capacity(node_ids.len());
    if node_ids.len() > 16 {
        // Bulk-load note metadata and tags in 2 queries instead of 2*N queries for large graphs.
        let mut note_meta: HashMap<String, (String, String, String, Option<String>)> =
            HashMap::new();
        {
            let mut stmt = index
                .conn()
                .prepare("SELECT note_key, title, rel_path, folder, note_type FROM notes")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            })?;
            for r in rows {
                let (k, title, rel_path, folder, note_type) = r?;
                if node_ids.contains(&k) {
                    note_meta.insert(k, (title, rel_path, folder, note_type));
                }
            }
        }
        let mut tags_by_note: HashMap<String, Vec<String>> = HashMap::new();
        {
            let mut stmt = index
                .conn()
                .prepare("SELECT note_key, tag FROM note_tags ORDER BY tag ASC")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for r in rows {
                let (k, t) = r?;
                if node_ids.contains(&k) {
                    tags_by_note.entry(k).or_default().push(t);
                }
            }
        }

        for id in node_ids {
            if let Some(ghost_suffix) = id.strip_prefix("ghost:") {
                let label = ghost_labels
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| ghost_suffix.to_string());
                nodes.push(GraphNode {
                    id: id.clone(),
                    label,
                    rel_path: None,
                    note_type: None,
                    folder: None,
                    is_ghost: true,
                    in_degree: in_deg.get(id).copied().unwrap_or(0),
                    out_degree: out_deg.get(id).copied().unwrap_or(0),
                    tags: Vec::new(),
                });
            } else if let Some((title, rel_path, folder, note_type)) = note_meta.remove(id) {
                let tags = tags_by_note.remove(id).unwrap_or_default();
                nodes.push(GraphNode {
                    id: id.clone(),
                    label: title,
                    rel_path: Some(rel_path),
                    note_type,
                    folder: Some(folder),
                    is_ghost: false,
                    in_degree: in_deg.get(id).copied().unwrap_or(0),
                    out_degree: out_deg.get(id).copied().unwrap_or(0),
                    tags,
                });
            }
        }
    } else {
        for id in node_ids {
            if let Some(ghost_suffix) = id.strip_prefix("ghost:") {
                let label = ghost_labels
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| ghost_suffix.to_string());
                nodes.push(GraphNode {
                    id: id.clone(),
                    label,
                    rel_path: None,
                    note_type: None,
                    folder: None,
                    is_ghost: true,
                    in_degree: in_deg.get(id).copied().unwrap_or(0),
                    out_degree: out_deg.get(id).copied().unwrap_or(0),
                    tags: Vec::new(),
                });
            } else if let Some(summary) = index.get_note_summary_by_key(id)? {
                let tags = index.note_tags(id)?;
                nodes.push(GraphNode {
                    id: summary.note_key,
                    label: summary.title,
                    rel_path: Some(summary.rel_path),
                    note_type: summary.note_type,
                    folder: Some(summary.folder),
                    is_ghost: false,
                    in_degree: in_deg.get(id).copied().unwrap_or(0),
                    out_degree: out_deg.get(id).copied().unwrap_or(0),
                    tags,
                });
            }
        }
    }

    nodes.sort_by(|a, b| {
        a.is_ghost
            .cmp(&b.is_ghost)
            .then_with(|| b.in_degree.cmp(&a.in_degree))
            .then_with(|| a.id.cmp(&b.id))
    });

    Ok(GraphResult {
        center_id,
        nodes,
        edges,
    })
}

fn extract_line_context(content: &str, byte_start: usize, byte_end: usize) -> String {
    if content.is_empty() {
        return String::new();
    }
    let start = clamp_to_char_boundary(content, byte_start);
    let end = clamp_to_char_boundary(content, byte_end.max(start));
    let line_start = content[..start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = content[end..].find('\n').map_or(content.len(), |i| end + i);
    content[line_start..line_end].trim().to_string()
}
