//! Pure-Rust image magic-byte & dimension sniffer plus atomic disk + SQLite attachment storage.
//!
//! Supported formats (zero external image crate dependencies):
//! - PNG (`image/png`, IHDR)
//! - JPEG (`image/jpeg`, SOF0 / SOF1 / SOF2 & standard SOF markers)
//! - WebP (`image/webp`, `VP8 `, `VP8L`, `VP8X`)
//! - GIF (`image/gif`, `GIF87a` / `GIF89a`)

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use pigcode_protocol::{
    AttachmentId, DESKTOP_MAX_IMAGE_BYTES, ImageAttachmentRef, MAX_MESSAGE_ATTACHMENTS, ThreadId,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use tracing::debug;
use uuid::Uuid;

use super::threads::ensure_thread_exists_conn;
use super::{StorageError, StorageHandle, i64_to_u64, map_sqlite_err, now_utc_iso8601, u64_to_i64};

/// Maximum UTF-8 byte length permitted for a sanitized attachment display filename.
pub const MAX_ATTACHMENT_FILE_NAME_BYTES: usize = 255;

/// Default expiration window for unreferenced staging attachments (`thread_id IS NULL`).
pub const DEFAULT_STAGING_ATTACHMENT_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Detected image format and pixel dimensions produced by [`inspect_image_bytes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InspectedImage {
    pub mime_type: &'static str,
    pub ext: &'static str,
    pub width: u32,
    pub height: u32,
}

/// Stored attachment metadata paired with its validated host-local filesystem path.
///
/// NOTE: `path` is strictly host-internal and MUST NEVER be serialized into `ThreadEvent`
/// payloads or RPC responses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAttachment {
    pub meta: ImageAttachmentRef,
    pub path: PathBuf,
    pub thread_id: Option<ThreadId>,
    pub sha256: String,
    pub created_at: String,
}

struct AttachmentRow {
    id: AttachmentId,
    thread_id: Option<ThreadId>,
    storage_name: String,
    mime_type: String,
    file_name: String,
    size_bytes: u64,
    width: Option<u32>,
    height: Option<u32>,
    sha256: String,
    created_at: String,
}

impl AttachmentRow {
    fn into_resolved(self, attachments_dir: &Path) -> Result<ResolvedAttachment, StorageError> {
        validate_storage_name(&self.storage_name)?;
        let path = attachments_dir.join(&self.storage_name);
        Ok(ResolvedAttachment {
            meta: ImageAttachmentRef {
                id: self.id,
                mime_type: self.mime_type,
                file_name: self.file_name,
                size_bytes: self.size_bytes,
                width: self.width,
                height: self.height,
            },
            path,
            thread_id: self.thread_id,
            sha256: self.sha256,
            created_at: self.created_at,
        })
    }
}

/// Inspects raw image bytes using pure-Rust magic-byte and header dimension parsing.
///
/// Rejects empty payloads, payloads exceeding [`DESKTOP_MAX_IMAGE_BYTES`], unknown or malformed
/// image headers, zero dimensions, and mismatched declared `mime_type`.
pub fn inspect_image_bytes(
    bytes: &[u8],
    declared_mime_type: Option<&str>,
) -> Result<InspectedImage, StorageError> {
    if bytes.is_empty() {
        return Err(StorageError::InvalidInput(
            "image attachment payload must not be empty".to_owned(),
        ));
    }
    if bytes.len() > DESKTOP_MAX_IMAGE_BYTES {
        return Err(StorageError::PayloadTooLarge {
            size_bytes: bytes.len(),
            max_bytes: DESKTOP_MAX_IMAGE_BYTES,
        });
    }

    let inspected = if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        parse_png_dimensions(bytes)?
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        parse_gif_dimensions(bytes)?
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        parse_jpeg_dimensions(bytes)?
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        parse_webp_dimensions(bytes)?
    } else {
        return Err(StorageError::InvalidInput(
            "unsupported or unrecognized image format (supported: PNG, JPEG, WebP, GIF)".to_owned(),
        ));
    };

    if let Some(declared_raw) = declared_mime_type {
        let declared = declared_raw.trim().to_ascii_lowercase();
        if declared.is_empty() || declared != inspected.mime_type {
            return Err(StorageError::InvalidInput(format!(
                "declared mimeType `{declared_raw}` does not match detected image type `{}`",
                inspected.mime_type
            )));
        }
    }

    Ok(inspected)
}

fn parse_png_dimensions(bytes: &[u8]) -> Result<InspectedImage, StorageError> {
    // 8B signature + 4B IHDR length (13) + 4B "IHDR" + 13B IHDR data + 4B CRC = 33B minimum.
    if bytes.len() < 33 {
        return Err(StorageError::InvalidInput(
            "malformed PNG header: truncated IHDR chunk".to_owned(),
        ));
    }
    let ihdr_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if ihdr_len != 13 || &bytes[12..16] != b"IHDR" {
        return Err(StorageError::InvalidInput(
            "malformed PNG header: missing valid IHDR chunk".to_owned(),
        ));
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 {
        return Err(StorageError::InvalidInput(
            "malformed PNG header: width and height must be positive".to_owned(),
        ));
    }
    Ok(InspectedImage {
        mime_type: "image/png",
        ext: "png",
        width,
        height,
    })
}

fn parse_gif_dimensions(bytes: &[u8]) -> Result<InspectedImage, StorageError> {
    // 6B header ("GIF87a" / "GIF89a") + 7B Logical Screen Descriptor = 13B minimum.
    if bytes.len() < 13 {
        return Err(StorageError::InvalidInput(
            "malformed GIF header: truncated logical screen descriptor".to_owned(),
        ));
    }
    let width = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
    let height = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
    if width == 0 || height == 0 {
        return Err(StorageError::InvalidInput(
            "malformed GIF header: width and height must be positive".to_owned(),
        ));
    }
    Ok(InspectedImage {
        mime_type: "image/gif",
        ext: "gif",
        width,
        height,
    })
}

fn parse_jpeg_dimensions(bytes: &[u8]) -> Result<InspectedImage, StorageError> {
    let mut pos = 2usize;
    while pos < bytes.len() {
        if bytes[pos] != 0xFF {
            return Err(StorageError::InvalidInput(
                "malformed JPEG stream: expected 0xFF marker prefix".to_owned(),
            ));
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;

        match marker {
            // Standalone markers with no length field.
            0x01 | 0xD0..=0xD8 => continue,
            // EOI or SOS before any SOF frame -> malformed / incomplete JPEG.
            0xD9 | 0xDA | 0x00 => {
                return Err(StorageError::InvalidInput(
                    "malformed JPEG stream: missing SOF dimension frame".to_owned(),
                ));
            }
            _ => {}
        }

        if pos + 2 > bytes.len() {
            return Err(StorageError::InvalidInput(
                "malformed JPEG stream: truncated segment length".to_owned(),
            ));
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[pos], bytes[pos + 1]]));
        if seg_len < 2 || pos + seg_len > bytes.len() {
            return Err(StorageError::InvalidInput(
                "malformed JPEG stream: invalid segment length".to_owned(),
            ));
        }

        // SOF0 (0xC0), SOF1 (0xC1), SOF2 (0xC2), and remaining standard SOF markers
        // (excluding DHT=0xC4, JPG=0xC8, DAC=0xCC).
        if matches!(
            marker,
            0xC0 | 0xC1
                | 0xC2
                | 0xC3
                | 0xC5
                | 0xC6
                | 0xC7
                | 0xC9
                | 0xCA
                | 0xCB
                | 0xCD
                | 0xCE
                | 0xCF
        ) {
            if seg_len < 7 {
                return Err(StorageError::InvalidInput(
                    "malformed JPEG SOF segment: truncated dimensions".to_owned(),
                ));
            }
            let height = u32::from(u16::from_be_bytes([bytes[pos + 3], bytes[pos + 4]]));
            let width = u32::from(u16::from_be_bytes([bytes[pos + 5], bytes[pos + 6]]));
            if width == 0 || height == 0 {
                return Err(StorageError::InvalidInput(
                    "malformed JPEG SOF segment: width and height must be positive".to_owned(),
                ));
            }
            return Ok(InspectedImage {
                mime_type: "image/jpeg",
                ext: "jpg",
                width,
                height,
            });
        }

        pos += seg_len;
    }

    Err(StorageError::InvalidInput(
        "malformed JPEG stream: no SOF marker found".to_owned(),
    ))
}

fn parse_webp_dimensions(bytes: &[u8]) -> Result<InspectedImage, StorageError> {
    // Minimum RIFF header (12B) + 8B chunk header.
    if bytes.len() < 20 {
        return Err(StorageError::InvalidInput(
            "malformed WebP header: truncated RIFF container".to_owned(),
        ));
    }

    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let fourcc = &bytes[pos..pos + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let data_start = pos + 8;
        let Some(data_end) = data_start.checked_add(chunk_size) else {
            return Err(StorageError::InvalidInput(
                "malformed WebP chunk: length overflow".to_owned(),
            ));
        };
        if data_end > bytes.len() {
            return Err(StorageError::InvalidInput(
                "malformed WebP chunk: truncated payload".to_owned(),
            ));
        }
        let chunk = &bytes[data_start..data_end];

        match fourcc {
            b"VP8 " => {
                if chunk.len() < 10 {
                    return Err(StorageError::InvalidInput(
                        "malformed WebP VP8 chunk: truncated frame header".to_owned(),
                    ));
                }
                // Bit 0 of byte 0 must be 0 (keyframe); bytes 3..6 must equal VP8 start code.
                if (chunk[0] & 0x01) != 0 || chunk[3..6] != [0x9D, 0x01, 0x2A] {
                    return Err(StorageError::InvalidInput(
                        "malformed WebP VP8 chunk: invalid keyframe signature".to_owned(),
                    ));
                }
                let width = u32::from(u16::from_le_bytes([chunk[6], chunk[7]]) & 0x3FFF);
                let height = u32::from(u16::from_le_bytes([chunk[8], chunk[9]]) & 0x3FFF);
                if width == 0 || height == 0 {
                    return Err(StorageError::InvalidInput(
                        "malformed WebP VP8 chunk: width and height must be positive".to_owned(),
                    ));
                }
                return Ok(InspectedImage {
                    mime_type: "image/webp",
                    ext: "webp",
                    width,
                    height,
                });
            }
            b"VP8L" => {
                if chunk.len() < 5 || chunk[0] != 0x2F {
                    return Err(StorageError::InvalidInput(
                        "malformed WebP VP8L chunk: invalid lossless header".to_owned(),
                    ));
                }
                let bits = u32::from_le_bytes([chunk[1], chunk[2], chunk[3], chunk[4]]);
                let width = (bits & 0x3FFF) + 1;
                let height = ((bits >> 14) & 0x3FFF) + 1;
                return Ok(InspectedImage {
                    mime_type: "image/webp",
                    ext: "webp",
                    width,
                    height,
                });
            }
            b"VP8X" => {
                if chunk.len() < 10 {
                    return Err(StorageError::InvalidInput(
                        "malformed WebP VP8X chunk: truncated extended header".to_owned(),
                    ));
                }
                let width = (u32::from(chunk[4])
                    | (u32::from(chunk[5]) << 8)
                    | (u32::from(chunk[6]) << 16))
                    + 1;
                let height = (u32::from(chunk[7])
                    | (u32::from(chunk[8]) << 8)
                    | (u32::from(chunk[9]) << 16))
                    + 1;
                return Ok(InspectedImage {
                    mime_type: "image/webp",
                    ext: "webp",
                    width,
                    height,
                });
            }
            _ => {
                // RIFF chunks are padded to an even byte boundary.
                pos = data_end.saturating_add(chunk_size & 1);
            }
        }
    }

    Err(StorageError::InvalidInput(
        "malformed WebP container: missing VP8/VP8L/VP8X chunk".to_owned(),
    ))
}

/// Sanitizes a caller-provided attachment filename by extracting the final path segment,
/// stripping path separators and control characters, rejecting `.` / `..`, clamping to 255 UTF-8
/// bytes, and falling back to `image.<ext>`.
#[must_use]
pub fn sanitize_attachment_file_name(raw: Option<&str>, ext: &str) -> String {
    let fallback = format!("image.{ext}");
    let Some(raw) = raw else {
        return fallback;
    };

    // Take only the last segment after any Unix or Windows path separator.
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return fallback;
    }

    if trimmed.len() <= MAX_ATTACHMENT_FILE_NAME_BYTES {
        return trimmed.to_owned();
    }

    // Truncate cleanly at a UTF-8 char boundary, preserving short `.ext` suffix when present.
    if let Some((stem, suffix)) = trimmed.rsplit_once('.')
        && !stem.is_empty()
        && !suffix.is_empty()
        && suffix.len() <= 16
        && suffix.len() + 2 <= MAX_ATTACHMENT_FILE_NAME_BYTES
    {
        let budget = MAX_ATTACHMENT_FILE_NAME_BYTES - suffix.len() - 1;
        let truncated_stem = truncate_utf8_bytes(stem, budget);
        if !truncated_stem.is_empty() && truncated_stem != "." && truncated_stem != ".." {
            return format!("{truncated_stem}.{suffix}");
        }
    }

    let truncated = truncate_utf8_bytes(trimmed, MAX_ATTACHMENT_FILE_NAME_BYTES);
    if truncated.is_empty() || truncated == "." || truncated == ".." {
        fallback
    } else {
        truncated.to_owned()
    }
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    &s[..end]
}

/// Strictly validates a persisted attachment `storage_name` against traversal or unsafe path characters.
pub fn validate_storage_name(name: &str) -> Result<(), StorageError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\0')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(StorageError::DataCorruption(format!(
            "unsafe attachment storage_name `{name}`"
        )));
    }
    Ok(())
}

fn write_attachment_file_atomic(
    attachments_dir: &Path,
    storage_name: &str,
    bytes: &[u8],
) -> Result<PathBuf, StorageError> {
    validate_storage_name(storage_name)?;
    ensure_attachments_dir(attachments_dir)?;

    let final_path = attachments_dir.join(storage_name);
    let tmp_name = format!(".tmp.{storage_name}.{}", Uuid::new_v4().simple());
    let tmp_path = attachments_dir.join(tmp_name);

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp_path, &final_path)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        if let Err(rm_err) = fs::remove_file(&tmp_path)
            && rm_err.kind() != std::io::ErrorKind::NotFound
        {
            debug!(
                path = %tmp_path.display(),
                error = %rm_err,
                "best-effort cleanup of temp attachment file failed"
            );
        }
        return Err(StorageError::Io(err));
    }

    Ok(final_path)
}

fn ensure_attachments_dir(dir: &Path) -> Result<(), StorageError> {
    if !dir.exists() {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(err) = fs::set_permissions(dir, fs::Permissions::from_mode(0o700)) {
                debug!(
                    dir = %dir.display(),
                    error = %err,
                    "best-effort 0700 permission tighten on attachments dir failed"
                );
            }
        }
    }
    Ok(())
}

fn row_to_attachment(row: &Row<'_>) -> Result<AttachmentRow, StorageError> {
    let size_raw: i64 = row.get(5)?;
    let width_raw: Option<i64> = row.get(6)?;
    let height_raw: Option<i64> = row.get(7)?;
    let width = width_raw
        .map(|v| {
            u32::try_from(v).map_err(|_| {
                StorageError::DataCorruption(format!("invalid attachments.width value: {v}"))
            })
        })
        .transpose()?;
    let height = height_raw
        .map(|v| {
            u32::try_from(v).map_err(|_| {
                StorageError::DataCorruption(format!("invalid attachments.height value: {v}"))
            })
        })
        .transpose()?;

    Ok(AttachmentRow {
        id: AttachmentId(row.get(0)?),
        thread_id: row.get::<_, Option<String>>(1)?.map(ThreadId),
        storage_name: row.get(2)?,
        mime_type: row.get(3)?,
        file_name: row.get(4)?,
        size_bytes: i64_to_u64(size_raw, "attachments.size_bytes")?,
        width,
        height,
        sha256: row.get(8)?,
        created_at: row.get(9)?,
    })
}

fn get_attachment_row_conn(
    conn: &Connection,
    id: &AttachmentId,
) -> Result<Option<AttachmentRow>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, storage_name, mime_type, file_name, size_bytes,
                width, height, sha256, created_at
         FROM attachments
         WHERE id = ?1",
    )?;
    let row = stmt
        .query_row(params![id.0], |r| Ok(row_to_attachment(r)))
        .optional()?;
    row.transpose()
}

impl StorageHandle {
    /// Inspects, atomically persists on disk (`0600` on Unix), and records a new image attachment
    /// either in staging (`thread_id: None`) or bound to an existing `thread_id`.
    pub async fn save_staging(
        &self,
        bytes: Vec<u8>,
        file_name: Option<String>,
        declared_mime_type: Option<String>,
        thread_id: Option<ThreadId>,
    ) -> Result<ImageAttachmentRef, StorageError> {
        if thread_id
            .as_ref()
            .is_some_and(|tid| tid.0.trim().is_empty())
        {
            return Err(StorageError::InvalidInput(
                "threadId must not be empty".to_owned(),
            ));
        }

        let inspected = inspect_image_bytes(&bytes, declared_mime_type.as_deref())?;
        let sanitized_name = sanitize_attachment_file_name(file_name.as_deref(), inspected.ext);
        let size_bytes = bytes.len() as u64;
        let sha256 = hex::encode(Sha256::digest(&bytes));
        let id = AttachmentId(format!("att_{}", Uuid::new_v4().simple()));
        let storage_name = format!("{}.{}", id.0, inspected.ext);
        validate_storage_name(&storage_name)?;

        let attachments_dir = self.attachments_dir().to_path_buf();
        let created_at = now_utc_iso8601();

        self.run(move |conn| {
            if let Some(ref tid) = thread_id {
                ensure_thread_exists_conn(conn, tid)?;
            }

            let written_path =
                write_attachment_file_atomic(&attachments_dir, &storage_name, &bytes)?;

            let insert_res = (|| -> Result<(), StorageError> {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if let Some(ref tid) = thread_id {
                    ensure_thread_exists_conn(&tx, tid)?;
                }
                tx.execute(
                    "INSERT INTO attachments (
                        id, thread_id, storage_name, mime_type, file_name,
                        size_bytes, width, height, sha256, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        id.0,
                        thread_id.as_ref().map(|t| t.0.as_str()),
                        storage_name,
                        inspected.mime_type,
                        sanitized_name,
                        u64_to_i64(size_bytes, "attachments.size_bytes")?,
                        i64::from(inspected.width),
                        i64::from(inspected.height),
                        sha256,
                        created_at,
                    ],
                )
                .map_err(|err| map_sqlite_err(err, "attachment"))?;
                tx.commit()?;
                Ok(())
            })();

            if let Err(err) = insert_res {
                if let Err(rm_err) = fs::remove_file(&written_path)
                    && rm_err.kind() != std::io::ErrorKind::NotFound
                {
                    debug!(
                        path = %written_path.display(),
                        error = %rm_err,
                        "best-effort cleanup of attachment blob after DB insert error failed"
                    );
                }
                return Err(err);
            }

            Ok(ImageAttachmentRef {
                id,
                mime_type: inspected.mime_type.to_owned(),
                file_name: sanitized_name,
                size_bytes,
                width: Some(inspected.width),
                height: Some(inspected.height),
            })
        })
        .await
    }

    /// Validates and atomically binds up to [`MAX_MESSAGE_ATTACHMENTS`] attachments to `thread_id`.
    ///
    /// Every attachment ID must exist on disk and in SQLite, and must currently be either in
    /// staging (`thread_id IS NULL`) or already bound to `thread_id` (enforcing strict cross-thread
    /// isolation).
    pub async fn commit_for_thread(
        &self,
        ids: Vec<AttachmentId>,
        thread_id: ThreadId,
    ) -> Result<Vec<ResolvedAttachment>, StorageError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        if thread_id.0.trim().is_empty() {
            return Err(StorageError::InvalidInput(
                "threadId must not be empty".to_owned(),
            ));
        }
        if ids.len() > MAX_MESSAGE_ATTACHMENTS {
            return Err(StorageError::InvalidInput(format!(
                "too many attachments: {} exceeds maximum {MAX_MESSAGE_ATTACHMENTS}",
                ids.len()
            )));
        }
        let mut seen = HashSet::with_capacity(ids.len());
        for id in &ids {
            if id.0.trim().is_empty() {
                return Err(StorageError::InvalidInput(
                    "attachmentId must not be empty".to_owned(),
                ));
            }
            if !seen.insert(id.0.as_str()) {
                return Err(StorageError::InvalidInput(format!(
                    "duplicate attachmentId `{}` in message",
                    id.0
                )));
            }
        }

        let attachments_dir = self.attachments_dir().to_path_buf();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            ensure_thread_exists_conn(&tx, &thread_id)?;

            let mut resolved = Vec::with_capacity(ids.len());
            for id in ids {
                let mut row = get_attachment_row_conn(&tx, &id)?.ok_or_else(|| {
                    StorageError::NotFound {
                        entity: "attachment",
                        id: id.0.clone(),
                    }
                })?;

                match row.thread_id.as_ref() {
                    None => {}
                    Some(owner) if owner == &thread_id => {}
                    Some(_) => {
                        return Err(StorageError::Forbidden(format!(
                            "attachment `{}` belongs to a different thread",
                            id.0
                        )));
                    }
                }

                let item = {
                    validate_storage_name(&row.storage_name)?;
                    let path = attachments_dir.join(&row.storage_name);
                    if !path.is_file() {
                        return Err(StorageError::NotFound {
                            entity: "attachment",
                            id: id.0.clone(),
                        });
                    }
                    if row.thread_id.is_none() {
                        tx.execute(
                            "UPDATE attachments SET thread_id = ?1 WHERE id = ?2 AND thread_id IS NULL",
                            params![thread_id.0, id.0],
                        )
                        .map_err(|err| map_sqlite_err(err, "attachment"))?;
                        row.thread_id = Some(thread_id.clone());
                    }
                    row.into_resolved(&attachments_dir)?
                };
                resolved.push(item);
            }

            tx.commit()?;
            Ok(resolved)
        })
        .await
    }

    /// Resolves a single attachment with strict thread isolation:
    /// - A thread-bound attachment (`row.thread_id == Some(t)`) can ONLY be read when
    ///   `expected_thread_id == Some(t)`.
    /// - A staging attachment (`row.thread_id == None`) can ONLY be read when
    ///   `expected_thread_id == None`.
    pub async fn get_attachment(
        &self,
        id: AttachmentId,
        expected_thread_id: Option<ThreadId>,
    ) -> Result<ResolvedAttachment, StorageError> {
        if id.0.trim().is_empty() {
            return Err(StorageError::InvalidInput(
                "attachmentId must not be empty".to_owned(),
            ));
        }
        if expected_thread_id
            .as_ref()
            .is_some_and(|tid| tid.0.trim().is_empty())
        {
            return Err(StorageError::InvalidInput(
                "threadId must not be empty".to_owned(),
            ));
        }

        let attachments_dir = self.attachments_dir().to_path_buf();
        self.run(move |conn| {
            let row =
                get_attachment_row_conn(conn, &id)?.ok_or_else(|| StorageError::NotFound {
                    entity: "attachment",
                    id: id.0.clone(),
                })?;

            if row.thread_id != expected_thread_id {
                return Err(StorageError::Forbidden(format!(
                    "attachment `{}` is not accessible for the requested thread scope",
                    id.0
                )));
            }

            let resolved = row.into_resolved(&attachments_dir)?;
            if !resolved.path.is_file() {
                return Err(StorageError::NotFound {
                    entity: "attachment",
                    id: id.0,
                });
            }
            Ok(resolved)
        })
        .await
    }

    /// Unbinds attachments back to staging (`thread_id = NULL`) for a newly created thread that is
    /// being rolled back before its initial run starts.
    pub async fn unbind_thread_attachments(
        &self,
        thread_id: ThreadId,
    ) -> Result<usize, StorageError> {
        self.run(move |conn| {
            let affected = conn
                .execute(
                    "UPDATE attachments SET thread_id = NULL WHERE thread_id = ?1",
                    params![thread_id.0],
                )
                .map_err(|err| map_sqlite_err(err, "attachment"))?;
            Ok(affected)
        })
        .await
    }

    /// Deletes expired staging attachments (`thread_id IS NULL`) older than `ttl` from both SQLite
    /// and the local attachments directory.
    pub async fn cleanup_expired_staging(&self, ttl: Duration) -> Result<usize, StorageError> {
        let chrono_ttl = chrono::Duration::from_std(ttl).map_err(|err| {
            StorageError::InvalidInput(format!("invalid staging cleanup TTL: {err}"))
        })?;
        let cutoff = (Utc::now() - chrono_ttl).to_rfc3339_opts(SecondsFormat::Millis, true);
        let attachments_dir = self.attachments_dir().to_path_buf();

        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let expired: Vec<(String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT id, storage_name
                     FROM attachments
                     WHERE thread_id IS NULL AND created_at <= ?1",
                )?;
                let mut rows = stmt.query(params![cutoff])?;
                let mut out = Vec::new();
                while let Some(row) = rows.next()? {
                    out.push((row.get(0)?, row.get(1)?));
                }
                out
            };

            if expired.is_empty() {
                tx.commit()?;
                return Ok(0);
            }

            for (id, _) in &expired {
                tx.execute(
                    "DELETE FROM attachments WHERE id = ?1 AND thread_id IS NULL",
                    params![id],
                )
                .map_err(|err| map_sqlite_err(err, "attachment"))?;
            }
            tx.commit()?;

            for (_, storage_name) in &expired {
                if validate_storage_name(storage_name).is_ok() {
                    let path = attachments_dir.join(storage_name);
                    if let Err(err) = fs::remove_file(&path)
                        && err.kind() != std::io::ErrorKind::NotFound
                    {
                        debug!(
                            path = %path.display(),
                            error = %err,
                            "best-effort removal of expired staging attachment file failed"
                        );
                    }
                }
            }

            Ok(expired.len())
        })
        .await
    }
}
