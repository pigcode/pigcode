//! Both clients query one authoritative, paged Markdown task index.
use super::*;
use pigcode_kb::{TaskEdit, TaskQuery};
use pigcode_protocol::kb::{
    KbTaskItem, KbTaskListParams, KbTaskListResult, KbTaskSetCheckedParams, KbTaskSetCheckedResult,
    KbTaskSetDueParams,
};

impl KnowledgeBaseManager {
    pub async fn list_tasks(
        &self,
        params: KbTaskListParams,
    ) -> Result<KbTaskListResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let offset = params.offset.unwrap_or_default();
        let checked = params.checked;
        let kb = params.kb_id.clone();
        let due = params.due.clone();
        let calendar = params.today.is_some();
        let page = tokio::task::spawn_blocking(move || {
            let guard = managed
                .engine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .tasks(&TaskQuery {
                    query: params.query.unwrap_or_default(),
                    today: params.today,
                    due: params.due,
                    checked,
                    offset,
                    limit: params.limit.unwrap_or(40),
                })
                .map_err(|e| map_engine_error(&kb, None, e))
        })
        .await
        .map_err(|e| KbManagerError::Internal(format!("task query failed: {e}")))??;
        let filtered = match (due.as_deref(), checked) {
            (Some("today"), _) => page.due_today,
            (Some("overdue"), _) => page.overdue,
            (_, Some(true)) => page.total.saturating_sub(page.remaining),
            (_, Some(false)) => page.remaining,
            (_, None) => page.total,
        };
        let mut items = Vec::new();
        // Leave envelope and transport headroom for multi-byte filenames.
        let mut bytes = 0;
        for item in page.items {
            let row = KbTaskItem {
                rel_path: item.rel_path,
                revision: item.revision.max(0) as u64,
                content_sha256: item.content_sha256,
                block_index: item.block_index,
                line: item.line,
                label: item.label,
                due_date: item.due_date,
                checked: item.checked,
            };
            bytes += serde_json::to_vec(&row)
                .map_err(|e| KbManagerError::Internal(e.to_string()))?
                .len()
                + 1;
            if bytes > 48 * 1024 && !items.is_empty() {
                break;
            }
            items.push(row);
        }
        let next = offset.saturating_add(items.len() as u32);
        Ok(KbTaskListResult {
            kb_id: params.kb_id,
            items,
            total: page.total,
            remaining: page.remaining,
            due_today: calendar.then_some(page.due_today),
            overdue: calendar.then_some(page.overdue),
            next_offset: (next > offset && u64::from(next) < filtered).then_some(next),
        })
    }

    pub async fn set_task_checked(
        &self,
        params: KbTaskSetCheckedParams,
        actor: &str,
    ) -> Result<KbTaskSetCheckedResult, KbManagerError> {
        self.apply_task_edit(params, TaskMutation::Checked, actor)
            .await
    }

    pub async fn set_task_due(
        &self,
        params: KbTaskSetDueParams,
        actor: &str,
    ) -> Result<KbTaskSetCheckedResult, KbManagerError> {
        self.apply_task_edit(
            params.target,
            TaskMutation::Deadline(params.due_date),
            actor,
        )
        .await
    }

    async fn apply_task_edit(
        &self,
        params: KbTaskSetCheckedParams,
        operation: TaskMutation,
        actor: &str,
    ) -> Result<KbTaskSetCheckedResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let (path, _) = resolve_confined_path(&managed.root_path, &params.rel_path)?;
        require_markdown_note_rel_path(&path)?;
        if is_reserved_internal_rel_path(&path) {
            return Err(KbManagerError::Forbidden("不可修改内部文件".into()));
        }
        let base_revision = i64::try_from(params.base_revision)
            .map_err(|_| KbManagerError::InvalidParams("无效的笔记版本".into()))?;
        if params.expected_sha256.len() != 64
            || !params
                .expected_sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
        {
            return Err(KbManagerError::InvalidParams("缺少有效的笔记校验值".into()));
        }
        let kb_id = params.kb_id;
        let owner = kb_id.clone();
        let actor_owned = actor.to_owned();
        let (rel_path, note_key, revision, content_sha256) =
            tokio::task::spawn_blocking(move || {
                let mut guard = managed
                    .engine
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let edit = TaskEdit {
                    rel_path: &path,
                    actor: &actor_owned,
                    base_revision,
                    expected_sha256: &params.expected_sha256,
                    block_index: params.block_index,
                    checked: params.checked,
                };
                let note = match operation {
                    TaskMutation::Checked => guard.set_task_checked(edit),
                    TaskMutation::Deadline(date) => guard.set_task_due(edit, date.as_deref()),
                }
                .map_err(|e| match e {
                    EngineError::Conflict(_) => KbManagerError::Conflict {
                        message: "笔记已有更新，本次操作未写入，请刷新后重试".into(),
                        detail: None,
                    },
                    other => map_engine_error(&owner, None, other),
                })?;
                Ok::<_, KbManagerError>((
                    note.rel_path,
                    note.note_key,
                    note.revision.max(0) as u64,
                    note.content_sha256,
                ))
            })
            .await
            .map_err(|e| KbManagerError::Internal(format!("task edit failed: {e}")))??;
        if revision != params.base_revision {
            self.suppress_write_sha(&kb_id, &rel_path, &content_sha256);
            self.emit_event(HostEvent::KbNoteChanged {
                kb_id,
                note_key,
                rel_path,
                previous_rel_path: None,
                revision,
                kind: KbNoteChangeKind::Updated,
                actor: actor.to_owned(),
                batch_group_id: None,
            });
        }
        Ok(KbTaskSetCheckedResult {
            revision,
            content_sha256,
        })
    }
}

enum TaskMutation {
    Checked,
    Deadline(Option<String>),
}
