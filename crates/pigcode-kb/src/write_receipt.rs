//! Reconcile an unacknowledged note write without saving another snapshot.
//! A retry that no longer describes the file on disk must never publish again.
use crate::{EngineError, KbEngine, NoteDetail, index::sha256_hex};
use rusqlite::{OptionalExtension, params};

pub struct Receipt {
    token: String,
    fingerprint: String,
}
impl Receipt {
    pub fn for_write(
        owner: &str,
        method: &str,
        id: &str,
        request: &impl serde::Serialize,
    ) -> Result<Self, EngineError> {
        if id.is_empty()
            || id.len() > 128
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(EngineError::InvalidQuery(
                "保存标识无效，请核对草稿。".into(),
            ));
        }
        Ok(Self {
            token: sha256_hex(&serde_json::to_vec(&(owner, method, id))?),
            fingerprint: sha256_hex(&serde_json::to_vec(request)?),
        })
    }
}

impl KbEngine {
    pub fn write_once(
        &mut self,
        rel: &str,
        receipt: Option<Receipt>,
        write: impl FnOnce(&mut KbEngine) -> Result<NoteDetail, EngineError>,
    ) -> Result<(NoteDetail, bool), EngineError> {
        let Some(receipt) = receipt else {
            return write(self).map(|v| (v, false));
        };
        let previous = self
            .index()
            .conn()
            .query_row(
                "SELECT fingerprint,after_sha,revision FROM note_write_receipts WHERE token=?1",
                [&receipt.token],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        if let Some((input, digest, revision)) = previous {
            if input != receipt.fingerprint {
                return Err(EngineError::InvalidQuery(
                    "提交内容与原回执不同，请核对草稿。".into(),
                ));
            }
            let stale = || {
                EngineError::InvalidQuery(
                    "上次提交已保存，文件随后有变化。请核对原文与本地草稿。".into(),
                )
            };
            let now = self.read_note(rel).map_err(|_| stale())?;
            if now.rel_path != rel || now.revision != revision || now.content_sha256 != digest {
                return Err(stale());
            }
            return Ok((now, true));
        }
        let note = write(self)?;
        self.index().conn().execute(
            "INSERT INTO note_write_receipts(token,fingerprint,after_sha,revision) VALUES(?1,?2,?3,?4)",
            params![receipt.token,receipt.fingerprint,note.content_sha256,note.revision])?;
        Ok((note, false))
    }
}
