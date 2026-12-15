//! Monochrome Batch KB Diff Approval Card for Slice 6 Agent KB write tools
//! (`kb_propose_batch`, `kb_write_note`, `kb_rename_note`, `kb_delete_note`, `kb_upsert_schema`).
//!
//! Renders inside `ui/thread.rs:build_live_pending_request_card` whenever a live `Approval`
//! pending request targets a Knowledge Base write tool. Supports:
//! - Single-card multi-note review with expandable per-item unified diff blocks
//! - Per-item include/exclude checkboxes for `kb_propose_batch` (`excludedIndices`)
//! - Explicit high-risk indicator for delete & schema mutation ops
//! - Clean monochrome graphite hairline layout matching Pigcode's Obsidian Simplicity aesthetic.

use pigcode_protocol::{ApprovalDecision as ProtoApprovalDecision, PendingRequestView};
use rune::{Color, El, col, el, hairline, icon, row, text};
use serde_json::{Value, json};

use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::kb::ICON_BOOK_OPEN;
use crate::ui::settings::{instant_interactive, pill_primary_btn, pill_secondary_btn};
use crate::ui::theme::PigcodeTheme;

/// Canonical KB write tool names that should render with the Batch KB Diff Approval Card.
const KB_WRITE_TOOLS: &[&str] = &[
    "kb_propose_batch",
    "kb_write_note",
    "kb_rename_note",
    "kb_delete_note",
    "kb_upsert_schema",
];

/// Returns the canonical unprefixed KB tool name if `tool_name` is a KB write tool
/// (handles plain `"kb_propose_batch"` as well as MCP-prefixed `"mcp__pigcode__kb_propose_batch"`
/// or `"pigcode:kb_propose_batch"`).
#[must_use]
pub fn canonical_kb_write_tool(tool_name: &str) -> Option<&'static str> {
    let trimmed = tool_name.trim();
    for &canonical in KB_WRITE_TOOLS {
        if trimmed == canonical
            || trimmed.ends_with(&format!("__{canonical}"))
            || trimmed.ends_with(&format!(":{canonical}"))
            || trimmed.ends_with(&format!("/{canonical}"))
        {
            return Some(canonical);
        }
    }
    None
}

/// Returns `true` when `req` is an Approval request for a Knowledge Base write tool
/// (matches either canonical KB write tool names OR `input.kind == "kb_batch_diff"`).
#[must_use]
pub fn is_kb_write_approval(req: &PendingRequestView) -> bool {
    let Some(approval) = req.approval.as_ref() else {
        return false;
    };
    if canonical_kb_write_tool(&approval.tool_name).is_some() {
        return true;
    }
    approval
        .input
        .as_ref()
        .and_then(|v| v.get("kind").and_then(Value::as_str))
        == Some("kb_batch_diff")
}

/// Parsed operation item displayed inside the Batch KB Diff Approval Card.
#[derive(Debug, Clone)]
pub struct KbApprovalOpPreview {
    pub index: usize,
    pub op_label: String,
    pub path_label: String,
    pub unified_diff: String,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub high_risk: bool,
    pub diagnostics: Vec<String>,
}

/// Parsed batch/single KB write approval payload extracted from `ApprovalPayload`.
#[derive(Debug, Clone)]
pub struct KbApprovalCardData {
    pub is_batch: bool,
    pub kb_label: String,
    pub summary: String,
    pub high_risk: bool,
    pub items: Vec<KbApprovalOpPreview>,
}

/// Extracts structured preview items from a live `PendingRequestView`'s `ApprovalPayload`.
///
/// Aligns 1:1 with `pigcode-host` Slice 6 contract (`kind == "kb_batch_diff"`, unified `items[]`
/// array across all 5 write tools, `relPath` + `targetRelPath` for renames, `schemaKind` /
/// `schemaSlug` for `upsert_type` / `delete_type` / `upsert_view` / `delete_view`, and
/// `allowPartialExclusion` flag).
#[must_use]
pub fn parse_kb_approval_data(req: &PendingRequestView) -> Option<KbApprovalCardData> {
    let approval = req.approval.as_ref()?;
    let input = approval.input.as_ref();
    let canonical_tool = canonical_kb_write_tool(&approval.tool_name).or_else(|| {
        input
            .and_then(|v| v.get("tool").and_then(Value::as_str))
            .and_then(canonical_kb_write_tool)
    })?;

    let kb_label = input
        .and_then(|v| {
            str_field(v, &["kbName", "kb_name", "kbTitle"])
                .or_else(|| str_field(v, &["kbId", "kb_id"]))
        })
        .unwrap_or_else(|| "知识库".to_owned());

    let mut items: Vec<KbApprovalOpPreview> = Vec::new();

    // ALL 5 KB write tools emit `input["items"]` (1 item for single-op tools, N for `kb_propose_batch`).
    let raw_arr = input.and_then(|v| {
        v.get("items")
            .or_else(|| v.get("previews"))
            .or_else(|| v.get("ops"))
            .or_else(|| v.get("operations"))
            .and_then(Value::as_array)
    });
    if let Some(arr) = raw_arr {
        for (pos, entry) in arr.iter().enumerate() {
            let idx = entry
                .get("index")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(pos);
            items.push(parse_single_op_entry(idx, entry));
        }
    }

    // Defensive fallback if an older/custom tool input omits `items`.
    if items.is_empty() {
        let op_kind = match canonical_tool {
            "kb_write_note" => input
                .and_then(|v| str_field(v, &["op", "mode", "action"]))
                .unwrap_or_else(|| "update_note".to_owned()),
            "kb_rename_note" => "rename_note".to_owned(),
            "kb_delete_note" => "delete_note".to_owned(),
            "kb_upsert_schema" => "upsert_type".to_owned(),
            _ => "update_note".to_owned(),
        };
        let mut synthetic = input.cloned().unwrap_or_else(|| json!({}));
        if let Some(obj) = synthetic.as_object_mut()
            && !obj.contains_key("op")
            && !obj.contains_key("kind")
            && !obj.contains_key("action")
        {
            obj.insert("op".into(), Value::String(op_kind));
        }
        items.push(parse_single_op_entry(0, &synthetic));
    }

    let allow_partial = input
        .and_then(|v| {
            v.get("allowPartialExclusion")
                .or_else(|| v.get("allow_partial_exclusion"))
                .and_then(Value::as_bool)
        })
        .unwrap_or(canonical_tool == "kb_propose_batch");
    let is_batch = allow_partial && items.len() > 1;
    let high_risk = input
        .and_then(|v| {
            v.get("highRisk")
                .or_else(|| v.get("high_risk"))
                .and_then(Value::as_bool)
        })
        .unwrap_or(false)
        || canonical_tool == "kb_delete_note"
        || canonical_tool == "kb_upsert_schema"
        || items.iter().any(|it| it.high_risk);

    let summary = input
        .and_then(|v| str_field(v, &["summary"]))
        .or_else(|| {
            approval
                .summary
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| match canonical_tool {
            "kb_propose_batch" => format!("批量修改知识库（{} 项变更）", items.len()),
            "kb_write_note" => "写入或更新知识库笔记".to_owned(),
            "kb_rename_note" => "重命名笔记并重构双链".to_owned(),
            "kb_delete_note" => "将笔记移入回收站".to_owned(),
            "kb_upsert_schema" => "变更知识库笔记类型 / 视图定义".to_owned(),
            _ => "修改知识库".to_owned(),
        });

    Some(KbApprovalCardData {
        is_batch,
        kb_label,
        summary,
        high_risk,
        items,
    })
}

fn parse_single_op_entry(index: usize, v: &Value) -> KbApprovalOpPreview {
    let op_kind = str_field(v, &["op", "action", "kind", "type", "mode"])
        .unwrap_or_else(|| "update_note".to_owned())
        .to_lowercase();

    let (op_label, inferred_high_risk) = match op_kind.as_str() {
        "create" | "create_note" => ("新建".to_owned(), false),
        "update" | "update_note" | "write" | "upsert" => ("修改".to_owned(), false),
        "patch_properties" | "properties" => ("改属性".to_owned(), false),
        "rename" | "rename_note" | "move" => ("重命名".to_owned(), false),
        "delete" | "delete_note" | "trash" => ("移入回收站".to_owned(), true),
        "upsert_type" => ("改类型".to_owned(), true),
        "delete_type" => ("删类型".to_owned(), true),
        "upsert_view" => ("改视图".to_owned(), true),
        "delete_view" => ("删视图".to_owned(), true),
        "upsert_schema" | "schema" | "type" | "view" => ("改结构".to_owned(), true),
        other => (other.to_owned(), false),
    };

    let rel_path = str_field(v, &["relPath", "rel_path", "path"]);
    let target_rel_path = str_field(
        v,
        &[
            "targetRelPath",
            "target_rel_path",
            "toRelPath",
            "to_rel_path",
        ],
    );
    let from_path = str_field(v, &["fromRelPath", "from_rel_path", "fromPath"]);
    let schema_slug = str_field(v, &["schemaSlug", "schema_slug", "slug"]);
    let schema_kind = str_field(v, &["schemaKind", "schema_kind"]);

    let path_label = match (from_path.or_else(|| rel_path.clone()), target_rel_path) {
        (Some(f), Some(t)) => format!("{f} → {t}"),
        (Some(p), None) => p,
        (None, Some(t)) => t,
        (None, None) => match (schema_kind, schema_slug) {
            (Some(k), Some(s)) => {
                let prefix = if k == "note_type" {
                    "笔记类型"
                } else if k == "data_view" {
                    "数据视图"
                } else {
                    &k
                };
                format!("{prefix}：{s}")
            }
            (None, Some(s)) => s,
            _ => {
                str_field(v, &["name", "title"]).unwrap_or_else(|| format!("变更项 #{}", index + 1))
            }
        },
    };

    let unified_diff = str_field(v, &["unifiedDiff", "unified_diff", "diff", "previewDiff"])
        .unwrap_or_else(|| {
            if let Some(body) = str_field(v, &["body", "content", "rawContent"]) {
                let mut lines = Vec::new();
                lines.push(format!("+++ {path_label}"));
                for line in body.lines().take(48) {
                    lines.push(format!("+{line}"));
                }
                lines.join("\n")
            } else {
                String::new()
            }
        });

    let (computed_add, computed_del) = count_diff_lines(&unified_diff);
    let added_lines = v
        .get("addedLines")
        .or_else(|| v.get("added_lines"))
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(computed_add);
    let removed_lines = v
        .get("removedLines")
        .or_else(|| v.get("removed_lines"))
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(computed_del);

    let affected_backlinks = v
        .get("affectedBacklinks")
        .or_else(|| v.get("affected_backlinks"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let high_risk = v
        .get("highRisk")
        .or_else(|| v.get("high_risk"))
        .and_then(Value::as_bool)
        .unwrap_or(inferred_high_risk || affected_backlinks > 5);

    let mut diagnostics = Vec::new();
    if let Some(arr) = v.get("diagnostics").and_then(Value::as_array) {
        for diag in arr {
            if let Some(msg) = diag
                .as_str()
                .map(str::to_owned)
                .or_else(|| str_field(diag, &["message", "reason"]))
            {
                diagnostics.push(msg);
            }
        }
    }
    if affected_backlinks > 0 {
        diagnostics.push(format!("将自动重构 {affected_backlinks} 处关联双链"));
    }

    KbApprovalOpPreview {
        index,
        op_label,
        path_label,
        unified_diff,
        added_lines,
        removed_lines,
        high_risk,
        diagnostics,
    }
}

fn str_field(v: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = v.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn count_diff_lines(diff: &str) -> (usize, usize) {
    let mut added = 0usize;
    let mut removed = 0usize;
    for line in diff.lines() {
        if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
    }
    (added, removed)
}

/// Encodes partial-exclusion indices into the `run.respondApproval` `reason` payload expected by
/// `pigcode-host` (`kb_propose_batch`), returning `None` when approving all items cleanly.
#[must_use]
pub fn encode_kb_batch_approval_reason(excluded_indices: &[usize]) -> Option<String> {
    if excluded_indices.is_empty() {
        return None;
    }
    let mut sorted = excluded_indices.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    Some(json!({ "excludedIndices": sorted }).to_string())
}

/// Builds the monochrome single-card Batch KB Diff Approval view rendered directly in the thread
/// timeline for any KB write approval request.
pub fn build_kb_batch_approval_card(
    req: &PendingRequestView,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let Some(data) = parse_kb_approval_data(req) else {
        return el();
    };
    let cursor = t.interactive_cursor();
    let req_id_str = req.id.0.clone();
    let ui_active = state.kb.approval_ui.request_id.as_deref() == Some(req_id_str.as_str());

    let excluded_count = if ui_active {
        data.items
            .iter()
            .filter(|it| state.kb.approval_ui.excluded_indices.contains(&it.index))
            .count()
    } else {
        0
    };
    let total_count = data.items.len();
    let selected_count = total_count.saturating_sub(excluded_count);

    // Card Header
    let mut header = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            icon(&ICON_BOOK_OPEN, 14.0)
                .color(if data.high_risk {
                    t.danger
                } else {
                    t.text_primary
                })
                .a11y_hidden(),
        )
        .child(
            text(data.summary.clone())
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(
            text(data.kb_label.clone())
                .font(t.ty_small)
                .color(t.text_muted),
        );

    if data.high_risk {
        header = header.child(
            el().px(6.0)
                .py(2.0)
                .radius(5.0)
                .fill(t.danger.alpha(if t.dark { 0.18 } else { 0.10 }))
                .child(text("高危操作").font(t.ty_small).color(t.danger)),
        );
    }

    // Items list (flat hairline rows — ZERO nested bordered cards)
    let mut items_col = col().key("kb-approval-items").w_full();
    for (pos, item) in data.items.iter().enumerate() {
        if pos > 0 {
            items_col = items_col.child(hairline(t.hairline).w_full().a11y_hidden());
        }
        let idx = item.index;
        let is_excluded = ui_active && state.kb.approval_ui.excluded_indices.contains(&idx);
        let is_expanded = if ui_active {
            state.kb.approval_ui.expanded_indices.contains(&idx)
        } else {
            // Auto-expand the first item's diff on initial display so user immediately sees concrete changes!
            pos == 0 && !item.unified_diff.is_empty()
        };

        let mut row_hdr = row()
            .key(format!("kb-approval-item-row-{idx}"))
            .w_full()
            .min_h(34.0)
            .py(6.0)
            .gap(8.0)
            .center_y();

        // Include/exclude checkbox for multi-item batch approvals
        if data.is_batch {
            let rid_toggle = req_id_str.clone();
            let all_indices: Vec<usize> = data.items.iter().map(|it| it.index).collect();
            let first_diff_idx = data
                .items
                .first()
                .filter(|it| !it.unified_diff.is_empty())
                .map(|it| it.index);
            let checked = !is_excluded;
            row_hdr = row_hdr.child(instant_interactive(
                el().key(format!("kb-approval-item-check-{idx}"))
                    .role("checkbox")
                    .label(format!(
                        "{}变更项 {}",
                        if checked { "取消勾选" } else { "勾选" },
                        item.path_label
                    ))
                    .cursor(cursor)
                    .size(16.0, 16.0)
                    .radius(4.0)
                    .center()
                    .fill(if checked {
                        t.primary_bg
                    } else {
                        Color::TRANSPARENT
                    })
                    .border(
                        1.0,
                        if checked {
                            t.primary_bg
                        } else {
                            t.control_border
                        },
                    )
                    .on_press(move |s: &mut DesktopState| {
                        s.kb_approval_toggle_item_excluded(
                            &rid_toggle,
                            idx,
                            first_diff_idx,
                            &all_indices,
                        );
                    })
                    .children(
                        checked
                            .then(|| icon(&icons::CHECK, 10.5).color(t.primary_fg).a11y_hidden()),
                    ),
            ));
        }

        let op_color = if item.high_risk {
            t.danger
        } else if is_excluded {
            t.text_muted
        } else {
            t.text_secondary
        };

        let stats_text = if item.added_lines > 0 || item.removed_lines > 0 {
            format!("+{} / -{}", item.added_lines, item.removed_lines)
        } else {
            String::new()
        };

        let rid_exp = req_id_str.clone();
        let first_diff_idx = data
            .items
            .first()
            .filter(|it| !it.unified_diff.is_empty())
            .map(|it| it.index);
        let has_diff = !item.unified_diff.is_empty();

        row_hdr = row_hdr
            .child(
                text(item.op_label.clone())
                    .font(t.ty_small)
                    .color(op_color)
                    .min_w(58.0),
            )
            .child(
                text(item.path_label.clone())
                    .font(t.ty_caption)
                    .color(if is_excluded {
                        t.text_muted
                    } else {
                        t.text_primary
                    })
                    .truncate()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
            .children(
                (!stats_text.is_empty())
                    .then(|| text(stats_text).font(t.ty_cv_mono_sm).color(t.text_muted)),
            )
            .children(has_diff.then(|| {
                instant_interactive(
                    row()
                        .key(format!("kb-approval-item-expand-{idx}"))
                        .role("button")
                        .label(format!(
                            "{}差异预览 {}",
                            if is_expanded { "收起" } else { "展开" },
                            item.path_label
                        ))
                        .cursor(cursor)
                        .h(22.0)
                        .px(6.0)
                        .gap(3.0)
                        .center_y()
                        .radius(5.0)
                        .hover(t.hover)
                        .on_press(move |s: &mut DesktopState| {
                            s.kb_approval_toggle_item_expanded(&rid_exp, idx, first_diff_idx);
                        })
                        .child(
                            text(if is_expanded {
                                "收起 Diff"
                            } else {
                                "查看 Diff"
                            })
                            .font(t.ty_small)
                            .color(t.text_muted),
                        )
                        .child(
                            icon(
                                if is_expanded {
                                    &icons::CHEVRON_DOWN
                                } else {
                                    &icons::CHEVRON_RIGHT
                                },
                                10.0,
                            )
                            .color(t.text_muted)
                            .a11y_hidden(),
                        ),
                )
            }));

        let mut item_block = col().w_full().child(row_hdr);

        if !item.diagnostics.is_empty() {
            item_block = item_block.child(
                el().pb(4.0)
                    .pl(if data.is_batch { 24.0 } else { 0.0 })
                    .child(
                        text(item.diagnostics.join(" · "))
                            .font(t.ty_small)
                            .color(t.warning)
                            .wrap(),
                    ),
            );
        }

        if is_expanded && has_diff {
            item_block = item_block.child(
                el().pb(8.0)
                    .pl(if data.is_batch { 24.0 } else { 0.0 })
                    .w_full()
                    .child(super::diff::preview(
                        format!("kb-diff-approval-{req_id_str}-{idx}"),
                        &item.unified_diff,
                        t,
                    )),
            );
        }

        items_col = items_col.child(item_block);
    }

    // Footer status & Approve / Deny actions
    let footer_hint = if data.is_batch {
        format!("已选 {selected_count} / {total_count} 项 · 写入前自动生成可整组回滚快照")
    } else {
        "写入前将自动生成历史快照，支持一键回滚".to_owned()
    };

    let approve_label = if data.is_batch && excluded_count > 0 {
        format!("批准已选 ({selected_count})")
    } else if data.is_batch {
        format!("批准全部 ({total_count})")
    } else {
        "批准写入".to_owned()
    };

    let rid_approve = req_id_str.clone();
    let is_batch_flag = data.is_batch;
    let footer = row()
        .w_full()
        .pt(6.0)
        .gap(8.0)
        .center_y()
        .child(
            text(footer_hint)
                .font(t.ty_small)
                .color(t.text_muted)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(pill_secondary_btn(
            "kb-approval-deny-btn",
            "拒绝",
            None,
            false,
            t,
            |s| {
                s.kb.approval_ui = Default::default();
                s.respond_pending_approval(ProtoApprovalDecision::Deny);
            },
        ))
        .child(pill_primary_btn(
            "kb-approval-approve-btn",
            approve_label,
            t,
            move |s| {
                s.kb_submit_batch_approval(&rid_approve, is_batch_flag, total_count);
            },
        ));

    col()
        .key(format!("kb-batch-approval-card-{}", req.id.0))
        .role("region")
        .label("知识库变更审批卡片")
        .w_full()
        .px(16.0)
        .py(14.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .child(header)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(items_col)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(footer)
}
