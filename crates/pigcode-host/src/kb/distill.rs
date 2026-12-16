//! Deterministic, source-bound excerpts. The stored item sequence, not timeline
//! position or a client-supplied copy of the answer, identifies each message.
use std::collections::{BTreeMap, HashSet};

use chrono::Local;
use pigcode_kb::{KbEngine, TemplateVars, YamlFrontmatter, render_template};
use pigcode_protocol::domain::{HostId, RunId, RunStatus, ThreadId};
use pigcode_protocol::kb::{
    KbDistillCommitParams, KbDistillDraft, KbDistillExtraction, KbDistillPreviewParams,
    KbNoteSource, KbPropertyDiagnostic,
};
use serde_json::Value;

use super::convert::{diagnostic_to_wire, template_def_to_wire};
use super::manager::KbManagerError;
use crate::storage::{StorageError, StorageHandle, ThreadItemKind, items::ExcerptItem};

const MAX_ITEM_EXCERPT_CHARS: usize = 2_000;
const MAX_DISTILLED_ITEMS: usize = 32;

fn main_answer(item: &ExcerptItem) -> bool {
    item.kind == ThreadItemKind::AssistantMessage
}

async fn check_run(
    storage: &StorageHandle,
    thread: &ThreadId,
    id: &RunId,
) -> Result<RunStatus, StorageError> {
    storage
        .get_run(id.clone())
        .await?
        .filter(|r| &r.thread_id == thread)
        .map(|r| r.status)
        .ok_or_else(|| {
            StorageError::InvalidInput("原运行不属于当前会话或已不可用，请重新选择。".into())
        })
}

/// Scope selection and prioritisation happen before any character or record budget.
pub async fn build_distill_preview(
    storage: &StorageHandle,
    host_id: HostId,
    params: &KbDistillPreviewParams,
    default_folder: Option<&str>,
    default_properties: BTreeMap<String, Value>,
    diagnostics: Vec<KbPropertyDiagnostic>,
) -> Result<KbDistillDraft, StorageError> {
    let thread = storage
        .get_thread(params.thread_id.clone())
        .await?
        .ok_or_else(|| StorageError::InvalidInput("原会话已不可用，请重新选择。".into()))?;
    let items = storage
        .excerpt_items(thread.id.clone(), params.run_id.clone())
        .await?;
    let selected = params
        .selected_seq
        .map(|seq| {
            items
                .iter()
                .find(|i| i.updated_seq == seq && main_answer(i))
                .ok_or_else(|| {
                    StorageError::InvalidInput(
                        "所选回复不属于本次运行或已失效，请重新选择。".into(),
                    )
                })
        })
        .transpose()?;
    let scoped_run = params
        .run_id
        .as_ref()
        .or_else(|| selected.and_then(|i| i.run_id.as_ref()));
    let mut eligible: Vec<_> = items
        .iter()
        .filter(|i| {
            if let Some(run) = scoped_run {
                if i.run_id.as_ref() != Some(run) {
                    return false;
                }
            } else if let Some(chosen) = selected {
                // A reply from an older thread without run IDs must not absorb other turns.
                return i.updated_seq == chosen.updated_seq;
            }
            true
        })
        .collect();
    let run_id = scoped_run.cloned().or_else(|| {
        let first = eligible.first()?.run_id.as_ref()?;
        eligible
            .iter()
            .all(|i| i.run_id.as_ref() == Some(first))
            .then(|| first.clone())
    });
    let run_status = match run_id.as_ref() {
        Some(id) => Some(check_run(storage, &thread.id, id).await?),
        None => None,
    };
    let final_seq = eligible
        .iter()
        .rev()
        .find(|i| main_answer(i))
        .map(|i| i.updated_seq);
    let total = eligible.len();
    if !params.full_text && total > MAX_DISTILLED_ITEMS {
        let priority = |i: &ExcerptItem| match i.kind {
            ThreadItemKind::AssistantMessage
                if Some(i.updated_seq) == final_seq
                    || Some(i.updated_seq) == params.selected_seq =>
            {
                0
            }
            ThreadItemKind::UserMessage | ThreadItemKind::AssistantMessage => 1,
            _ => 2,
        };
        eligible.sort_by_key(|i| (priority(i), std::cmp::Reverse(i.position)));
        eligible.truncate(MAX_DISTILLED_ITEMS);
        eligible.sort_by_key(|i| i.position);
    }
    // Show the latest correction above the fold, even when a user pinned an
    // earlier answer. Keep supporting messages in their original order.
    eligible.sort_by_key(|i| {
        if Some(i.updated_seq) == final_seq {
            0
        } else if Some(i.updated_seq) == params.selected_seq {
            1
        } else if i.kind == ThreadItemKind::FileChange {
            3
        } else {
            2
        }
    });
    let mut extraction = KbDistillExtraction {
        run_status,
        omitted_items: (total - eligible.len()) as u32,
        truncated_items: 0,
        applied_template: None,
    };
    let mut source = KbNoteSource {
        host_id: Some(host_id),
        project_id: Some(thread.project_id),
        thread_id: Some(thread.id),
        run_id,
        selected_seq: params.selected_seq,
        final_seq,
        item_seqs: eligible.iter().map(|i| i.updated_seq).collect(),
        partial: None,
    };
    let body = format_distill_body(params, &eligible, &source, &mut extraction);
    // An explicit false also distinguishes an empty, checked preview (e.g.
    // tools only) from a legacy client that carries no excerpt information.
    source.partial = Some(extraction.omitted_items > 0 || extraction.truncated_items > 0);
    let title = params
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| (!thread.title.trim().is_empty()).then(|| thread.title.trim()))
        .unwrap_or("会话摘录")
        .to_owned();
    let file = format!(
        "{}-{}.md",
        Local::now().format("%Y-%m-%d"),
        slugify_note_name(&title)
    );
    let folder = default_folder.unwrap_or("inbox").trim().trim_matches('/');
    Ok(KbDistillDraft {
        kb_id: params.kb_id.clone(),
        suggested_rel_path: if folder.is_empty() {
            file
        } else {
            format!("{folder}/{file}")
        },
        title,
        note_type: params.note_type.clone(),
        tags: vec!["distilled".into()],
        properties: default_properties,
        body,
        source,
        diagnostics,
        extraction: Some(extraction),
    })
}

fn format_distill_body(
    params: &KbDistillPreviewParams,
    items: &[&ExcerptItem],
    source: &KbNoteSource,
    info: &mut KbDistillExtraction,
) -> String {
    let mut sections = Vec::new();
    if let Some(note) = params
        .instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sections.push(format!("> 备注　{}", note.replace('\n', "\n> ")));
    }
    if let Some(status) = info.run_status {
        let state = match status {
            RunStatus::Failed => Some("运行失败"),
            RunStatus::Interrupted => Some("运行中断"),
            RunStatus::Completed => None,
            _ => Some("运行尚未结束"),
        };
        if let Some(state) = state {
            sections.push(format!("> {state}，以下为当前摘录。"));
        }
    }
    if source.final_seq.is_none() {
        sections.push("> 暂无主回答，可手动补充内容或返回会话重选。".into());
    }
    // File changes are supporting material.
    let mut changes = Vec::new();
    for item in items {
        let file = matches!(item.kind, ThreadItemKind::FileChange);
        let raw = item.text.trim();
        let limit = if file { 240 } else { MAX_ITEM_EXCERPT_CHARS };
        let text = if !params.full_text && raw.chars().nth(limit).is_some() {
            info.truncated_items += 1;
            let head = raw.chars().take(limit / 2).collect::<String>();
            let tail = raw
                .char_indices()
                .rev()
                .nth(limit / 2 - 1)
                .map_or("", |(n, _)| &raw[n..]);
            format!("{head}\n\n…（中间内容已省略）…\n\n{tail}")
        } else {
            raw.to_owned()
        };
        if file {
            changes.push(format!(
                "- {} · #{}",
                text.replace('\n', " "),
                item.updated_seq
            ));
            continue;
        }
        let chosen = source.selected_seq == Some(item.updated_seq);
        let last = source.final_seq == Some(item.updated_seq);
        let heading = match (item.kind, chosen, last) {
            (ThreadItemKind::UserMessage, ..) => "用户提问",
            (_, true, true) => "所选回答（最后回复）",
            (_, true, false) => "所选回答（后续有回复）",
            (_, false, true) if source.run_id.is_some() => "本次运行最后回复",
            (_, false, true) => "最后回复",
            _ => "早期回复",
        };
        sections.push(format!("## {heading} · #{}\n\n{text}", item.updated_seq));
    }
    if !changes.is_empty() {
        sections.push(format!("## 文件变化\n\n{}", changes.join("\n")));
    }
    if info.omitted_items > 0 || info.truncated_items > 0 {
        sections.insert(
            0,
            format!(
                "> 部分摘录，省略 {} 项，截短 {} 项。",
                info.omitted_items, info.truncated_items
            ),
        );
    }
    sections.join("\n\n") + "\n"
}

/// Resolve the effective template and type on the owning host. A template can supply
/// its own type, but it cannot replace a conflicting user selection or note identity.
pub(super) fn apply_template(
    kb: &KbEngine,
    params: &KbDistillPreviewParams,
    project: String,
    draft: &mut KbDistillDraft,
) -> Result<(), KbManagerError> {
    let types = kb.list_types().map_err(|_| {
        KbManagerError::InvalidParams("无法读取笔记类型，请检查知识库设置。".into())
    })?;
    let schema_for = |name: &str| types.iter().find(|s| s.slug == name);
    let explicit_type = params.note_type.as_deref();
    if let Some(t) = explicit_type
        && schema_for(t).is_none()
    {
        return Err(KbManagerError::InvalidParams(format!(
            "笔记类型「{t}」不存在，请重新选择。"
        )));
    }
    let slug = if params.plain {
        None
    } else {
        params.template_slug.as_deref().or_else(|| {
            explicit_type
                .and_then(schema_for)
                .and_then(|s| s.default_template.as_deref())
        })
    };
    let mut fm = YamlFrontmatter::new();
    if let Some(slug) = slug {
        let tpl = kb.read_template(slug).ok().flatten().ok_or_else(|| {
            KbManagerError::InvalidParams(format!(
                "无法读取模板「{slug}」，请重选模板或选择普通摘录。"
            ))
        })?;
        let meta = template_def_to_wire(&tpl);
        if let Some(kind) = meta.note_type.as_deref() {
            if explicit_type.is_some_and(|t| t != kind) || schema_for(kind).is_none() {
                return Err(KbManagerError::InvalidParams(format!(
                    "模板「{slug}」需要笔记类型「{kind}」，请更换类型或选择普通摘录。"
                )));
            }
            draft.note_type = Some(kind.to_owned());
        }
        let unknown: Vec<_> = meta
            .variables
            .iter()
            .filter(|k| {
                !matches!(
                    k.as_str(),
                    "title" | "date" | "time" | "YYYY" | "MM" | "DD" | "project" | "content"
                )
            })
            .cloned()
            .collect();
        if !unknown.is_empty() {
            return Err(KbManagerError::InvalidParams(format!(
                "模板缺少变量「{}」的值，请修改模板或选择普通摘录。",
                unknown.join("、")
            )));
        }
        // The template picker accepts surrounding whitespace in variable
        // names. Normalize only the template, never the quoted messages.
        let normalized = normalize_placeholders(&tpl.content)?;
        let (header, _, body) = YamlFrontmatter::split_markdown(&normalized);
        if let Some(header) = header {
            fm = header;
        }
        let vars = TemplateVars {
            title: Some(draft.title.clone()),
            project: Some(project),
            ..Default::default()
        };
        // Expand scalar values after parsing. A title must not become another YAML key.
        for (key, mut value) in fm.to_json_map() {
            if pigcode_kb::is_internal_frontmatter_key(&key) {
                fm.remove(&key);
                continue;
            }
            expand_fields(&mut value, &vars)?;
            fm.set(key, value);
        }
        let body = body.trim_start();
        let body = if let Some((first, rest)) = body.split_once('\n')
            && first.trim() == "# {{title}}"
        {
            rest.trim_start()
        } else if body.trim() == "# {{title}}" {
            ""
        } else {
            body
        };
        // The excerpt is never treated as template code.
        let mut parts = body.split("{{content}}");
        let before = render_template(parts.next().unwrap_or_default(), &vars);
        let after = parts.next().map(|s| render_template(s, &vars));
        if parts.next().is_some() {
            return Err(KbManagerError::InvalidParams(
                "模板正文只能使用一次 {{content}}。".into(),
            ));
        }
        draft.body = match after {
            Some(suffix) => format!("{before}{}{suffix}", draft.body.trim_end()),
            None if before.trim().is_empty() => std::mem::take(&mut draft.body),
            None => format!("{}\n\n## 会话摘录\n\n{}", before.trim_end(), draft.body),
        };
        if let Some(info) = &mut draft.extraction {
            info.applied_template = Some(slug.to_owned());
        }
    }
    let manifest = kb
        .manifest()
        .map_err(|_| KbManagerError::InvalidParams("无法读取知识库写作设置。".into()))?;
    let mut folder = if manifest.inbox.enabled {
        manifest.inbox.dir
    } else {
        String::new()
    };
    if let Some(t) = draft.note_type.as_deref()
        && let Some(schema) = schema_for(t)
    {
        if let Some(dir) = schema.default_folder.as_ref() {
            folder.clone_from(dir);
        }
        fm.set("type", Value::String(t.into()));
        for field in &schema.fields {
            if fm.get(&field.key).is_none()
                && let Some(v) = &field.default
            {
                fm.set(&field.key, v.clone());
            }
        }
        let props = fm.to_json_map();
        draft.diagnostics = pigcode_kb::validate_note_properties(Some(&fm), schema, |_| true)
            .iter()
            .map(|d| diagnostic_to_wire(d, Some(&props)))
            .collect();
    }
    let folder = pigcode_kb::normalize_folder_prefix(&folder)
        .map_err(|_| KbManagerError::InvalidParams("请检查笔记的默认目录。".into()))?;
    let file = draft
        .suggested_rel_path
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_owned();
    draft.suggested_rel_path = if folder.is_empty() {
        file
    } else {
        format!("{folder}/{file}")
    };
    for tag in fm.tags() {
        if !draft.tags.contains(&tag) {
            draft.tags.push(tag);
        }
    }
    for (key, value) in fm.to_json_map() {
        if !matches!(key.as_str(), "tags" | "type")
            && !pigcode_kb::is_internal_frontmatter_key(&key)
        {
            draft.properties.insert(key, value);
        }
    }
    Ok(())
}

fn normalize_placeholders(mut raw: &str) -> Result<String, KbManagerError> {
    let mut result = String::with_capacity(raw.len());
    while let Some((prefix, tail)) = raw.split_once("{{") {
        let Some((name, rest)) = tail.split_once("}}") else {
            return Err(KbManagerError::InvalidParams(
                "模板中的变量未闭合，请修改模板或选择普通摘录。".into(),
            ));
        };
        let name = name.trim();
        if name.is_empty() || name.len() > 32 {
            return Err(KbManagerError::InvalidParams(
                "模板变量名无效，请修改模板或选择普通摘录。".into(),
            ));
        }
        result.push_str(prefix);
        result.push_str("{{");
        result.push_str(name);
        result.push_str("}}");
        raw = rest;
    }
    result.push_str(raw);
    Ok(result)
}

fn expand_fields(value: &mut Value, vars: &TemplateVars) -> Result<(), KbManagerError> {
    match value {
        Value::String(s) => {
            if s.contains("{{content}}") {
                return Err(KbManagerError::InvalidParams(
                    "请把 {{content}} 放在模板正文里。".into(),
                ));
            }
            *s = render_template(s, vars);
        }
        Value::Array(a) => {
            for v in a {
                expand_fields(v, vars)?;
            }
        }
        Value::Object(m) => {
            for v in m.values_mut() {
                expand_fields(v, vars)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Recheck ownership after editing the draft. A stale reply or a forged run ID
/// must not create a note attributed to a different conversation.
pub(super) async fn validate_commit(
    storage: &StorageHandle,
    host: &HostId,
    params: &KbDistillCommitParams,
) -> Result<(), KbManagerError> {
    let source = &params.source;
    if source.partial == Some(true) && !params.confirm_partial {
        return Err(KbManagerError::InvalidParams(
            "请展开完整内容，或确认仅保存当前摘录。".into(),
        ));
    }
    if params.body.trim().is_empty() {
        return Err(KbManagerError::InvalidParams("请先填写摘录内容。".into()));
    }
    let stale = || {
        KbManagerError::InvalidParams("原会话或回复已失效，请保留手工修改并重新选择来源。".into())
    };
    let thread_id = source.thread_id.as_ref().ok_or_else(stale)?;
    let thread = storage
        .get_thread(thread_id.clone())
        .await?
        .ok_or_else(stale)?;
    if source.host_id.as_ref() != Some(host)
        || source.project_id.as_ref() != Some(&thread.project_id)
    {
        return Err(stale());
    }
    if let Some(run) = &source.run_id {
        check_run(storage, thread_id, run).await?;
    }
    if source.partial.is_some()
        || !source.item_seqs.is_empty()
        || source.selected_seq.is_some()
        || source.final_seq.is_some()
    {
        let items = storage
            .excerpt_items(thread_id.clone(), source.run_id.clone())
            .await?;
        let expected: HashSet<_> = source.item_seqs.iter().copied().collect();
        let mut found = 0;
        let mut last = None;
        for item in &items {
            // Match the preview's narrow scope for an explicitly selected
            // legacy reply without a run, even if the thread has other runs.
            if source.run_id.is_none()
                && let Some(selected) = source.selected_seq
            {
                if item.updated_seq != selected {
                    continue;
                }
                if item.run_id.is_some() {
                    return Err(stale());
                }
            }
            if main_answer(item) {
                last = Some(item.updated_seq);
            }
            if expected.contains(&item.updated_seq) {
                if (source.selected_seq == Some(item.updated_seq)
                    || source.final_seq == Some(item.updated_seq))
                    && !main_answer(item)
                {
                    return Err(stale());
                }
                found += 1;
            }
        }
        if found != expected.len()
            || source.item_seqs.len() != expected.len()
            || source
                .selected_seq
                .is_some_and(|seq| !expected.contains(&seq))
            || source.final_seq.is_some_and(|seq| !expected.contains(&seq))
        {
            return Err(stale());
        }
        if last != source.final_seq {
            return Err(KbManagerError::InvalidParams(
                "会话有新回复，请重新预览后保存。".into(),
            ));
        }
    }
    Ok(())
}

/// Converts an arbitrary title (ASCII or CJK) into a safe POSIX filename stem.
#[must_use]
pub fn slugify_note_name(title: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in title.trim().chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_dash = false;
        } else if (ch.is_whitespace() || ch == '-' || ch == '_') && !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "note".to_owned()
    } else {
        trimmed.chars().take(64).collect()
    }
}
