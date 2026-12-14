use super::*;
use pigcode_protocol::kb::{KbCaptureParams, KbCaptureResult};

impl KnowledgeBaseManager {
    /// A missing payload is a read-only receipt check. The client never has
    /// to send draft text during startup or reconnection.
    pub async fn capture(
        &self,
        params: KbCaptureParams,
        actor: &str,
    ) -> Result<KbCaptureResult, KbManagerError> {
        let token = uuid::Uuid::parse_str(&params.capture_id)
            .map_err(|_| KbManagerError::InvalidParams("快速记录标识无效".into()))?
            .to_string();
        if params.body.is_some() != params.stem.is_some() {
            return Err(KbManagerError::InvalidParams(
                "快速记录的文件名和正文需要同时提供".into(),
            ));
        }
        let kb_id = params.kb_id;
        let (_, managed) = self.resolve_managed(&kb_id).await?;
        let who = actor.to_owned();
        let outcome = tokio::task::spawn_blocking(move || {
            let mut engine = managed
                .engine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            engine.capture(
                &token,
                params.stem.as_deref().zip(params.body.as_deref()),
                &who,
            )
        })
        .await
        .map_err(|e| KbManagerError::Internal(format!("快速记录处理失败，{e}")))?
        .map_err(|e| map_engine_error(&kb_id, None, e))?;
        if let Some(note) = outcome.created {
            self.suppress_write_sha(&kb_id, &note.rel_path, &note.content_sha256);
            self.emit_event(HostEvent::KbNoteChanged {
                kb_id,
                note_key: note.note_key,
                rel_path: note.rel_path,
                previous_rel_path: None,
                revision: note.revision.max(0) as u64,
                kind: KbNoteChangeKind::Created,
                actor: actor.to_owned(),
                batch_group_id: None,
            });
        }
        Ok(KbCaptureResult {
            rel_path: outcome.path,
        })
    }
}
