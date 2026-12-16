//! A prepared receipt and the exact preimage snapshot are committed to the
//! private index together, before publication. Retry never reapplies an edit.
use super::*;
use crate::{
    KbEngine, SnapshotReason, SnapshotStore,
    ulid::{normalize_note_path, resolve_path_within_root},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy)]
pub struct ManualWrite<'a> {
    pub id: &'a str,
    pub owner: &'a str,
    pub project: &'a str,
    pub actor: &'a str,
    pub metadata: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualReceipt {
    pub id: String,
    pub note_key: String,
    pub rel_path: String,
    pub revision: i64,
    pub before: String,
    pub after: String,
    pub snapshot_id: String,
    pub created_at: String,
    pub metadata: String,
}

#[derive(Debug)]
pub struct ManualSaved {
    pub receipt: ManualReceipt,
    pub replayed: bool,
    /// An acknowledged update stays acknowledged after another edit or undo.
    pub current: bool,
}

impl ManualReceipt {
    pub fn matches(&self, note: &NoteDetail) -> bool {
        self.note_key == note.note_key
            && self.rel_path == note.rel_path
            && self.revision == note.revision
            && self.after == note.content_sha256
    }
}

impl KbEngine {
    fn reserved_manual(
        &self,
        id: &str,
        owner: &str,
        project: &str,
    ) -> Result<Option<(ManualReceipt, bool)>, EngineError> {
        let row = self
            .index()
            .conn()
            .query_row(
                "SELECT owner,project,receipt,confirmed FROM manual_receipts WHERE review_id=?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, bool>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((device, scope, raw, confirmed)) = row else {
            return Ok(None);
        };
        if device != owner || scope != project {
            return Err(invalid("找不到当前设备与项目的更新回执。"));
        }
        Ok(Some((serde_json::from_str(&raw)?, confirmed)))
    }

    fn confirm_manual(&self, id: &str) -> Result<(), EngineError> {
        self.index().conn().execute(
            "UPDATE manual_receipts SET confirmed=1 WHERE review_id=?1",
            [id],
        )?;
        Ok(())
    }

    pub fn manual_receipt(
        &mut self,
        id: &str,
        owner: &str,
        project: &str,
    ) -> Result<Option<ManualSaved>, EngineError> {
        let Some((receipt, confirmed)) = self.reserved_manual(id, owner, project)? else {
            return Ok(None);
        };
        let note = self.read_note(&receipt.rel_path);
        let current = note.as_ref().is_ok_and(|n| receipt.matches(n));
        if !confirmed {
            let note = note?;
            if !current {
                if note.content_sha256 == receipt.before
                    && note.note_key == receipt.note_key
                    && note.revision == receipt.revision - 1
                {
                    return Ok(None);
                }
                return Err(invalid(
                    "上次提交后文件已变化，请打开手册和历史核对，不会重复写入。",
                ));
            }
            self.confirm_manual(id)?;
        }
        Ok(Some(ManualSaved {
            receipt,
            current,
            replayed: true,
        }))
    }

    pub fn apply_manual(
        &mut self,
        plan: &ManualPlan,
        write: ManualWrite<'_>,
    ) -> Result<ManualSaved, EngineError> {
        let after = sha256_hex(plan.content().as_bytes());
        let reserved = self.reserved_manual(write.id, write.owner, write.project)?;
        if let Some((r, _)) = &reserved {
            if r.before != plan.before
                || r.after != after
                || r.rel_path != plan.rel_path
                || r.note_key != plan.note_key
                || r.revision != plan.revision + 1
                || r.metadata != write.metadata
            {
                return Err(invalid("该确认标识对应另一份差异，请重新预览。"));
            }
            if let Some(done) = self.manual_receipt(write.id, write.owner, write.project)? {
                return Ok(done);
            }
        }
        let path = normalize_note_path(&plan.rel_path)?;
        let abs = resolve_path_within_root(self.kb_root(), &path)?;
        if abs != self.kb_root().canonicalize()?.join(&path) {
            return Err(invalid("请直接选择手册原文件，不能通过链接更新。"));
        }
        let (summary, original) =
            self.checked_note(&abs, &path, Some(plan.revision), Some(&plan.before))?;
        if summary.note_key != plan.note_key || summary.rel_path != plan.rel_path {
            return Err(changed());
        }
        let receipt = if let Some((existing, _)) = reserved {
            existing
        } else {
            let tx = self.index().conn().unchecked_transaction()?;
            let snapshot = SnapshotStore::new(self.data_dir())
                .capture(
                    self.index(),
                    &summary.note_key,
                    &path,
                    summary.revision,
                    SnapshotReason::Manual,
                    write.actor,
                    None,
                    &original,
                )?
                .ok_or_else(|| invalid("未能创建更新前的历史版本。"))?;
            let receipt = ManualReceipt {
                id: write.id.to_owned(),
                rel_path: path,
                note_key: plan.note_key.clone(),
                revision: plan.revision + 1,
                before: plan.before.clone(),
                after,
                snapshot_id: snapshot.id,
                created_at: snapshot.created_at,
                metadata: write.metadata.to_owned(),
            };
            tx.execute(
                "INSERT INTO manual_receipts(review_id,owner,project,receipt) VALUES (?1,?2,?3,?4)",
                params![
                    write.id,
                    write.owner,
                    write.project,
                    serde_json::to_string(&receipt)?
                ],
            )?;
            tx.commit()?;
            receipt
        };
        let saved = self.publish_revision(&abs, &summary, &original, plan.content())?;
        if !receipt.matches(&saved) {
            return Err(changed());
        }
        self.confirm_manual(write.id)?;
        Ok(ManualSaved {
            receipt,
            current: true,
            replayed: false,
        })
    }
}

impl KbEngine {
    /// A device may return to the same project's updates from another thread.
    pub fn manual_recent(
        &mut self,
        owner: &str,
        project: &str,
        limit: usize,
    ) -> Result<Vec<ManualSaved>, EngineError> {
        let ids=self.index().conn().prepare(
            "SELECT review_id FROM manual_receipts WHERE owner=?1 AND project=?2 ORDER BY rowid DESC LIMIT ?3"
        )?.query_map(params![owner,project,limit.min(20) as i64],|r|r.get::<_,String>(0))?
            .collect::<Result<Vec<_>,_>>()?;
        let mut out = Vec::new();
        for id in ids {
            // A missing or superseded unconfirmed edit must not hide other updates.
            match self.manual_receipt(&id, owner, project) {
                Ok(Some(saved)) => out.push(saved),
                Ok(None) | Err(EngineError::InvalidQuery(_) | EngineError::NoteNotFound(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// Constrain rollback to one receipt and its exact postimage. Never restore
    /// past an intervening edit, even when the text has since been reverted.
    pub fn review_manual_undo(
        &mut self,
        id: &str,
        owner: &str,
        project: &str,
    ) -> Result<(ManualPlan, ManualReceipt), EngineError> {
        let saved = self
            .manual_receipt(id, owner, project)?
            .filter(|s| s.current)
            .ok_or_else(|| {
                invalid("手册已有后续修改或此记录不可用，请在历史中比较，不能直接撤销。")
            })?;
        let r = saved.receipt;
        let note = self.read_note(&r.rel_path)?;
        let (snapshot, old) =
            SnapshotStore::new(self.data_dir()).read_content(self.index(), &r.snapshot_id)?;
        if !r.matches(&note)
            || snapshot.note_key != r.note_key
            || snapshot.rel_path != r.rel_path
            || snapshot.revision != r.revision - 1
            || sha256_hex(old.as_bytes()) != r.before
        {
            return Err(changed());
        }
        Ok((ManualPlan::new(&note, old)?, r))
    }
}
