//! Idempotent creation of plain Markdown from a device-local draft.
//! Reserve the destination before writing. A retry after a crash between
//! publishing the file and acknowledging the request checks those exact bytes.
use crate::{
    CreateNoteRequest, EngineError, KbEngine, NoteDetail,
    index::{hash_file_sha256, sha256_hex},
    ulid::{normalize_folder_prefix, normalize_note_path, resolve_path_within_root},
};
use rusqlite::{OptionalExtension, params};

pub struct CaptureOutcome {
    pub path: Option<String>,
    pub created: Option<NoteDetail>,
}

impl KbEngine {
    pub fn capture(
        &mut self,
        token: &str,
        input: Option<(&str, &str)>,
        actor: &str,
    ) -> Result<CaptureOutcome, EngineError> {
        let invalid = |message: &str| EngineError::InvalidQuery(message.into());
        let done = |path| {
            Ok(CaptureOutcome {
                path,
                created: None,
            })
        };
        let old = self
            .index()
            .conn()
            .query_row(
                "SELECT rel_path,body_hash,confirmed FROM capture_receipts WHERE capture_id=?1",
                [token],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, bool>(2)?,
                    ))
                },
            )
            .optional()?;
        let path = if let Some((path, digest, confirmed)) = old {
            if let Some((_, body)) = input
                && sha256_hex(body.as_bytes()) != digest
            {
                return Err(invalid("草稿内容已经变化，请重新核对后保存。"));
            }
            if confirmed {
                return done(Some(path));
            }
            let target = resolve_path_within_root(self.kb_root(), &normalize_note_path(&path)?)?;
            if target.try_exists()? {
                if !target.is_file() || hash_file_sha256(&target)? != digest {
                    return Err(invalid(
                        "上次提交的位置已有不同内容，请检查收件箱或换个标题另存。",
                    ));
                }
                self.reindex_file(&path)?;
                self.confirm_capture(token)?;
                return done(Some(path));
            }
            path
        } else {
            let Some((stem, body)) = input else {
                return done(None);
            };
            let stem = stem.trim();
            if stem.trim_matches('.').trim().is_empty()
                || stem.contains(['/', '\\'])
                || body.trim().is_empty()
            {
                return Err(invalid("请检查记录的标题和正文。"));
            }
            let inbox = self.manifest()?.inbox;
            let dir = if inbox.enabled {
                normalize_folder_prefix(inbox.dir.trim())?
            } else {
                String::new()
            };
            let prefix = if dir.is_empty() {
                String::new()
            } else {
                format!("{dir}/")
            };
            let mut number = 1u32;
            let path = loop {
                let suffix = if number == 1 {
                    String::new()
                } else {
                    format!(" {number}")
                };
                let candidate = normalize_note_path(&format!("{prefix}{stem}{suffix}.md"))?;
                if !resolve_path_within_root(self.kb_root(), &candidate)?.try_exists()? {
                    break candidate;
                }
                number = number
                    .checked_add(1)
                    .ok_or_else(|| invalid("同名文件过多，请修改标题。"))?;
            };
            self.index().conn().execute(
                "INSERT INTO capture_receipts(capture_id,body_hash,rel_path) VALUES (?1,?2,?3)",
                params![token, sha256_hex(body.as_bytes()), path],
            )?;
            path
        };
        let Some((_, body)) = input else {
            return done(None);
        };
        let note = self.create_note(CreateNoteRequest {
            rel_path: path.clone(),
            content: body.to_owned(),
            actor: actor.to_owned(),
            ..Default::default()
        })?;
        self.confirm_capture(token)?;
        Ok(CaptureOutcome {
            path: Some(path),
            created: Some(note),
        })
    }

    fn confirm_capture(&self, token: &str) -> Result<(), EngineError> {
        self.index().conn().execute(
            "UPDATE capture_receipts SET confirmed=1 WHERE capture_id=?1",
            [token],
        )?;
        Ok(())
    }
}
