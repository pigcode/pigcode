//! Only the scheduler can supply attributable changes. A dirty working tree
//! or a tool's intention to edit a file is not a change report.
use super::{Error, KnowledgeBaseManager};
use crate::agents::RunCompletionReport;
use pigcode_protocol::{ProjectId, WorktreeStatus, kb::KbId};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tracing::warn;

impl KnowledgeBaseManager {
    pub(crate) async fn review_run_changes(
        &self,
        id: &ProjectId,
        workspace: &Path,
        report: &RunCompletionReport,
    ) {
        if report.shared_worktree
            || report.baseline_checkpoint_id.is_none()
            || report.final_checkpoint_id.is_none()
            || report.changed_paths.as_ref().is_none_or(Vec::is_empty)
        {
            return;
        }
        if self.match_run(id, workspace, report).await.is_err() {
            warn!(run_id=%report.run_id.0,"skipped unavailable KB review scope");
        }
    }

    async fn match_run(
        &self,
        id: &ProjectId,
        workspace: &Path,
        report: &RunCompletionReport,
    ) -> Result<(), Error> {
        let visible = self
            .storage()
            .list_visible_kbs_for_project(Some(id.clone()))
            .await?;
        if visible.is_empty() {
            return Ok(());
        }
        let Some(thread) = self
            .storage()
            .get_thread(report.thread_id.clone())
            .await?
            .filter(|t| &t.project_id == id && t.archived_at.is_none())
        else {
            return Ok(());
        };
        let Some(project) = self
            .storage()
            .get_project(id.clone())
            .await?
            .filter(|p| p.archived_at.is_none())
        else {
            return Ok(());
        };
        let expected = if let Some(worktree) = thread.worktree_id {
            self.storage()
                .get_worktree(worktree)
                .await?
                .filter(|w| &w.project_id == id && w.status == WorktreeStatus::Active)
                .map(|w| w.cwd.unwrap_or(w.path))
        } else {
            project.root_path
        };
        // Reject an explicit run directory outside the verified project, even if
        // it happens to have the same relative path.
        if expected.map(PathBuf::from).as_deref() != Some(workspace) {
            return Ok(());
        }
        let paths = Arc::new(report.changed_paths.clone().unwrap_or_default());
        for v in visible {
            let Ok(managed) = self.attach_engine_for_record(&v.kb).await else {
                continue;
            };
            let engine = Arc::clone(&managed.engine);
            let paths = Arc::clone(&paths);
            let project = id.0.clone();
            let run = report.run_id.0.clone();
            let updated = tokio::task::spawn_blocking(move || {
                engine
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .record_run_changes(&project, &run, &paths)
            })
            .await;
            match updated {
                Ok(Ok(0)) => {}
                Ok(Ok(_)) => self.notify_review(&KbId(v.kb.id)).await,
                _ => warn!(kb_id=%v.kb.id,"KB review change could not be recorded"),
            }
        }
        Ok(())
    }
}
