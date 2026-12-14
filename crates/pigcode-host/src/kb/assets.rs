//! Chunked Knowledge Base asset upload & read helpers adhering to the Noise 64 KiB frame limit
//! (`KB_ASSET_MAX_CHUNK_BYTES = 32 KiB` raw payload per chunk, `sha256` integrity verification,
//! and `ifNoneMatchSha256` client LRU cache short-circuit).

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
pub use pigcode_kb::index::hash_file_sha256;
use pigcode_protocol::kb::{
    KB_ASSET_MAX_CHUNK_BYTES as PROTOCOL_MAX_CHUNK_BYTES, KbAssetReadChunkResult, KbAssetSummary,
    KbAssetUploadChunkResult,
};
use thiserror::Error;

use super::path::{
    KbPathError, is_reserved_internal_rel_path, normalize_kb_rel_path,
    resolve_confined_existing_path, resolve_confined_path,
};

/// Maximum raw payload size per asset transfer chunk (`32 KiB`), guaranteeing the base64-encoded
/// JSON-RPC message fits cleanly within a single 64 KiB Noise transport frame.
pub const KB_ASSET_MAX_CHUNK_BYTES: usize = PROTOCOL_MAX_CHUNK_BYTES;

/// Maximum total assembled asset size accepted via chunked upload (`50 MiB`).
pub const KB_ASSET_MAX_TOTAL_BYTES: u64 = 50 * 1024 * 1024;

/// Errors returned during chunked asset upload or read.
#[derive(Debug, Error)]
pub enum KbAssetError {
    #[error(transparent)]
    Path(#[from] KbPathError),

    #[error("forbidden asset path `{path}`: cannot write inside reserved metadata directory")]
    ReservedPath { path: String },

    #[error("invalid asset transfer parameters: {0}")]
    InvalidParams(String),

    #[error("asset payload too large: {size_bytes} bytes exceeds maximum {max_bytes} bytes")]
    PayloadTooLarge { size_bytes: u64, max_bytes: u64 },

    #[error("asset transfer conflict: {0}")]
    Conflict(String),

    #[error("asset not found: {0}")]
    NotFound(String),

    #[error("asset I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Request payload for uploading a single asset chunk.
#[derive(Debug, Clone)]
pub struct AssetUploadChunkInput {
    pub kb_id: String,
    pub kb_root: PathBuf,
    pub kb_data_dir: PathBuf,
    pub assets_dir: String,
    pub upload_id: String,
    pub file_name: String,
    pub mime_type: String,
    pub total_bytes: u64,
    pub offset: u64,
    pub data_base64: String,
    pub sha256: String,
    pub is_final: bool,
}

#[derive(Debug)]
struct ActiveUpload {
    kb_id: String,
    rel_path: String,
    mime_type: String,
    total_bytes: u64,
    written_bytes: u64,
    staging_path: tempfile::TempPath,
}

/// Stateful staged chunked asset store isolating in-flight uploads inside
/// `<profileDir>/kb/<kb-id>/asset-staging/` until final verification and atomic commit.
#[derive(Debug, Default)]
pub struct KbAssetStore {
    uploads: Mutex<HashMap<String, ActiveUpload>>,
    reads: Mutex<HashMap<PathBuf, (FileStamp, Arc<str>)>>,
}

#[derive(Debug, PartialEq, Eq)]
struct FileStamp {
    bytes: u64,
    changed: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl FileStamp {
    fn new(meta: &fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            bytes: meta.len(),
            changed: meta.modified().ok()?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}

impl KbAssetStore {
    /// Always hash at offset zero. Later chunks share a digest only while
    /// the file identity and modification stamp match the initial read.
    fn digest(
        &self,
        path: &Path,
        file: &mut File,
        offset: u64,
        stamp: Option<&FileStamp>,
    ) -> Result<String, KbAssetError> {
        if offset > 0
            && let Some(expected) = stamp
            && let Some((_, digest)) = self
                .reads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(path)
                .filter(|(saved, _)| saved == expected)
        {
            return Ok(digest.to_string());
        }
        let mut hash = Sha256::new();
        std::io::copy(file, &mut hash)?;
        let value = format!("{:x}", hash.finalize());
        let after = FileStamp::new(&file.metadata()?);
        if stamp != after.as_ref() {
            return Err(KbAssetError::Conflict("读取期间图片已修改，请重试".into()));
        }
        if let Some(current) = after {
            let mut reads = self
                .reads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if reads.len() >= 64 {
                reads.clear();
            }
            reads.insert(path.into(), (current, Arc::from(value.as_str())));
        }
        Ok(value)
    }
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Discards any in-flight staged uploads belonging to `kb_id` (e.g. on unregister).
    pub fn clear_for_kb(&self, kb_id: &str) {
        let mut guard = self
            .uploads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, upload| upload.kb_id != kb_id);
    }

    /// Resolves a client-supplied `file_name` (either a bare filename placed into `assets_dir` or
    /// an explicit safe POSIX relative path inside `kb_root`) and validates confinement.
    pub fn resolve_upload_rel_path(
        kb_root: &Path,
        assets_dir: &str,
        file_name: &str,
    ) -> Result<(String, PathBuf), KbAssetError> {
        let normalized_name = normalize_kb_rel_path(file_name)?;
        let candidate_rel = if normalized_name.contains('/') {
            normalized_name
        } else {
            let clean_dir = assets_dir.trim().trim_matches('/');
            if clean_dir.is_empty() {
                normalized_name
            } else {
                format!("{clean_dir}/{normalized_name}")
            }
        };
        let (normalized_rel, target_abs) = resolve_confined_path(kb_root, &candidate_rel)?;
        if is_reserved_internal_rel_path(&normalized_rel) {
            return Err(KbAssetError::ReservedPath {
                path: normalized_rel,
            });
        }
        if normalized_rel.to_ascii_lowercase().ends_with(".md") {
            return Err(KbAssetError::InvalidParams(
                "请使用新建笔记或导入功能添加 Markdown 文件".into(),
            ));
        }
        Ok((normalized_rel, target_abs))
    }

    /// Appends one chunk (`<= 32 KiB` raw) to an active upload session, verifying `sha256` and
    /// committing atomically to `<kb-root>/<rel_path>` when `is_final == true`.
    pub fn upload_chunk(
        &self,
        input: AssetUploadChunkInput,
    ) -> Result<KbAssetUploadChunkResult, KbAssetError> {
        let upload_id = input.upload_id.trim().to_owned();
        if upload_id.is_empty()
            || upload_id.contains('/')
            || upload_id.contains('\\')
            || upload_id.contains("..")
            || upload_id.bytes().any(|b| b == 0 || b < 0x20)
        {
            return Err(KbAssetError::InvalidParams(
                "uploadId must be a non-empty safe identifier".to_owned(),
            ));
        }

        let (normalized_rel, target_abs) =
            Self::resolve_upload_rel_path(&input.kb_root, &input.assets_dir, &input.file_name)?;

        if input.total_bytes > KB_ASSET_MAX_TOTAL_BYTES {
            return Err(KbAssetError::PayloadTooLarge {
                size_bytes: input.total_bytes,
                max_bytes: KB_ASSET_MAX_TOTAL_BYTES,
            });
        }

        let trimmed_b64 = input.data_base64.trim();
        let max_b64_len = KB_ASSET_MAX_CHUNK_BYTES.div_ceil(3) * 4 + 4;
        if trimmed_b64.len() > max_b64_len {
            return Err(KbAssetError::PayloadTooLarge {
                size_bytes: (trimmed_b64.len() * 3 / 4) as u64,
                max_bytes: KB_ASSET_MAX_CHUNK_BYTES as u64,
            });
        }

        let raw_bytes = BASE64_STANDARD
            .decode(trimmed_b64)
            .map_err(|err| KbAssetError::InvalidParams(format!("invalid base64 chunk: {err}")))?;
        if raw_bytes.len() > KB_ASSET_MAX_CHUNK_BYTES {
            return Err(KbAssetError::PayloadTooLarge {
                size_bytes: raw_bytes.len() as u64,
                max_bytes: KB_ASSET_MAX_CHUNK_BYTES as u64,
            });
        }

        let chunk_len = raw_bytes.len() as u64;
        let end_offset = input
            .offset
            .checked_add(chunk_len)
            .ok_or_else(|| KbAssetError::InvalidParams("chunk offset overflow".to_owned()))?;
        if end_offset > input.total_bytes {
            return Err(KbAssetError::InvalidParams(format!(
                "chunk end offset {end_offset} exceeds totalBytes {}",
                input.total_bytes
            )));
        }

        let staging_dir = input.kb_data_dir.join("asset-staging");
        fs::create_dir_all(&staging_dir)?;

        let effective_mime = if input.mime_type.trim().is_empty() {
            infer_asset_mime(&normalized_rel)
        } else {
            input.mime_type.trim().to_owned()
        };

        let mut guard = self
            .uploads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if input.offset == 0 && !guard.contains_key(&upload_id) {
            let staging_path = tempfile::Builder::new()
                .prefix("upload-")
                .suffix(".part")
                .tempfile_in(&staging_dir)?
                .into_temp_path();
            guard.insert(
                upload_id.clone(),
                ActiveUpload {
                    kb_id: input.kb_id.clone(),
                    rel_path: normalized_rel.clone(),
                    mime_type: effective_mime,
                    total_bytes: input.total_bytes,
                    written_bytes: 0,
                    staging_path,
                },
            );
        }

        let Some(active) = guard.get_mut(&upload_id) else {
            return Err(KbAssetError::NotFound(format!(
                "unknown asset upload session `{upload_id}` (offset {} requires active upload)",
                input.offset
            )));
        };

        if active.kb_id != input.kb_id || active.rel_path != normalized_rel {
            return Err(KbAssetError::Conflict(format!(
                "upload `{upload_id}` is bound to `{}/{}`",
                active.kb_id, active.rel_path
            )));
        }
        if active.total_bytes != input.total_bytes {
            return Err(KbAssetError::Conflict(format!(
                "upload `{upload_id}` totalBytes mismatch (expected {}, got {})",
                active.total_bytes, input.total_bytes
            )));
        }
        if input.offset != active.written_bytes {
            return Err(KbAssetError::Conflict(format!(
                "upload `{upload_id}` expected offset {}, got {}",
                active.written_bytes, input.offset
            )));
        }

        let mut file = OpenOptions::new().append(true).open(&active.staging_path)?;
        file.write_all(&raw_bytes)?;
        file.flush()?;
        drop(file);
        active.written_bytes = end_offset;

        if !input.is_final {
            if active.written_bytes > active.total_bytes {
                return Err(KbAssetError::InvalidParams(
                    "written bytes exceed totalBytes".to_owned(),
                ));
            }
            return Ok(KbAssetUploadChunkResult {
                upload_id,
                bytes_received: active.written_bytes,
                completed: false,
                asset: None,
            });
        }

        if active.written_bytes != active.total_bytes {
            let written = active.written_bytes;
            let expected = active.total_bytes;
            guard.remove(&upload_id);
            return Err(KbAssetError::Conflict(format!(
                "upload `{upload_id}` marked final at {written} bytes, expected {expected} bytes"
            )));
        }

        let completed = guard.remove(&upload_id).expect("active upload present");
        drop(guard);

        let actual_sha256 = hash_file_sha256(&completed.staging_path)?;
        let expected_sha = input.sha256.trim();
        if !expected_sha.is_empty() && !actual_sha256.eq_ignore_ascii_case(expected_sha) {
            return Err(KbAssetError::Conflict(format!(
                "asset sha256 mismatch: expected {expected_sha}, got {actual_sha256}"
            )));
        }

        if let Some(parent) = target_abs.parent() {
            fs::create_dir_all(parent)?;
        }
        let normalized_rel =
            commit_staged_file(&input.kb_root, &normalized_rel, &completed, &actual_sha256)?;

        let summary = KbAssetSummary {
            rel_path: normalized_rel,
            mime_type: completed.mime_type,
            byte_size: completed.total_bytes,
            sha256: actual_sha256,
        };

        Ok(KbAssetUploadChunkResult {
            upload_id,
            bytes_received: completed.total_bytes,
            completed: true,
            asset: Some(summary),
        })
    }

    /// Reads one chunk (`<= 32 KiB` raw) from an existing confined asset file inside `kb_root`,
    /// returning `not_modified = true` when `if_none_match_sha256` matches the Host file digest.
    pub fn read_chunk(
        kb_root: &Path,
        rel_path: &str,
        offset: u64,
        max_bytes: Option<u32>,
        if_none_match_sha256: Option<&str>,
    ) -> Result<KbAssetReadChunkResult, KbAssetError> {
        Self::new().read_cached_chunk(kb_root, rel_path, offset, max_bytes, if_none_match_sha256)
    }

    pub(super) fn read_cached_chunk(
        &self,
        kb_root: &Path,
        rel_path: &str,
        offset: u64,
        max_bytes: Option<u32>,
        if_none_match_sha256: Option<&str>,
    ) -> Result<KbAssetReadChunkResult, KbAssetError> {
        let normalized_check = normalize_kb_rel_path(rel_path)?;
        if is_reserved_internal_rel_path(&normalized_check) {
            return Err(KbAssetError::ReservedPath {
                path: normalized_check,
            });
        }
        let (normalized_rel, target_abs) = match resolve_confined_existing_path(kb_root, rel_path) {
            Ok(pair) => pair,
            Err(KbPathError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                return Err(KbAssetError::NotFound(rel_path.to_owned()));
            }
            Err(err) => return Err(KbAssetError::Path(err)),
        };

        let mut file = File::open(&target_abs)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(KbAssetError::InvalidParams(format!(
                "asset `{normalized_rel}` is not a regular file"
            )));
        }

        let total_size = meta.len();
        let stamp = FileStamp::new(&meta);
        let sha256 = self.digest(&target_abs, &mut file, offset, stamp.as_ref())?;
        let asset = KbAssetSummary {
            rel_path: normalized_rel.clone(),
            mime_type: infer_asset_mime(&normalized_rel),
            byte_size: total_size,
            sha256: sha256.clone(),
        };

        if let Some(cached) = if_none_match_sha256
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && cached.eq_ignore_ascii_case(&sha256)
        {
            return Ok(KbAssetReadChunkResult {
                asset,
                offset,
                chunk_bytes: 0,
                data_base64: String::new(),
                has_more: false,
                next_offset: None,
                not_modified: true,
            });
        }

        if offset > total_size {
            return Err(KbAssetError::InvalidParams(format!(
                "offset {offset} exceeds asset size {total_size}"
            )));
        }

        let limit = max_bytes
            .map(|n| n as usize)
            .unwrap_or(KB_ASSET_MAX_CHUNK_BYTES)
            .clamp(1, KB_ASSET_MAX_CHUNK_BYTES);
        let remaining = total_size.saturating_sub(offset);
        let to_read = usize::try_from(remaining.min(limit as u64)).unwrap_or(limit);

        let mut buf = vec![0u8; to_read];
        if to_read > 0 {
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut buf)?;
            if stamp != FileStamp::new(&file.metadata()?) {
                return Err(KbAssetError::Conflict("读取期间图片已修改，请重试".into()));
            }
        }

        let next_off = offset.saturating_add(to_read as u64);
        let has_more = next_off < total_size;
        let data_base64 = BASE64_STANDARD.encode(&buf);

        Ok(KbAssetReadChunkResult {
            asset,
            offset,
            chunk_bytes: to_read as u32,
            data_base64,
            has_more,
            next_offset: has_more.then_some(next_off),
            not_modified: false,
        })
    }
}

/// Uploading a new attachment must never silently replace bytes referenced by
/// existing notes. Reuse an identical file or claim a free sibling name.
fn commit_staged_file(
    root: &Path,
    rel: &str,
    upload: &ActiveUpload,
    digest: &str,
) -> Result<String, KbAssetError> {
    let source = Path::new(rel);
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| KbAssetError::InvalidParams("附件文件名为空".into()))?;
    let ext = source
        .extension()
        .and_then(|s| s.to_str())
        .map_or_else(String::new, |s| format!(".{s}"));
    let prefix = rel
        .rsplit_once('/')
        .map_or("", |(dir, _)| &rel[..=dir.len()]);
    let mut staged = None;
    for number in 1u32.. {
        let name = if number == 1 {
            rel.to_owned()
        } else {
            format!("{prefix}{stem} {number}{ext}")
        };
        let (normalized, target) = resolve_confined_path(root, &name)?;
        if let Ok(meta) = fs::symlink_metadata(&target) {
            if meta.is_file()
                && meta.len() == upload.total_bytes
                && hash_file_sha256(&target)? == digest
            {
                return Ok(normalized);
            }
            continue;
        }
        let temp = match staged.take() {
            Some(temp) => temp,
            None => {
                let parent = target.parent().unwrap_or(root);
                let mut temp = tempfile::Builder::new()
                    .prefix(".pigcode-kb-tmp-")
                    .tempfile_in(parent)?;
                std::io::copy(&mut File::open(&upload.staging_path)?, &mut temp)?;
                temp.as_file().sync_data()?;
                temp
            }
        };
        match temp.persist_noclobber(&target) {
            Ok(_) => return Ok(normalized),
            Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => {
                staged = Some(err.file)
            }
            Err(err) => return Err(err.error.into()),
        }
    }
    Err(KbAssetError::Conflict("找不到可用的附件文件名".into()))
}

/// Infers a canonical MIME type from a relative asset path extension.
#[must_use]
pub fn infer_asset_mime(rel_path: &str) -> String {
    let ext = rel_path
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "json" => "application/json",
        "txt" | "log" => "text/plain",
        "md" | "markdown" => "text/markdown",
        _ => "application/octet-stream",
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kb::watcher::sha256_hex;
    use tempfile::TempDir;

    #[test]
    fn asset_uploads_never_overwrite_a_note_or_another_assets_bytes() {
        let root = TempDir::new().unwrap();
        let data = TempDir::new().unwrap();
        let store = KbAssetStore::new();
        fs::create_dir(root.path().join("图片")).unwrap();
        fs::write(root.path().join("图片/说明.md"), "不可丢失").unwrap();
        let upload = |file: &str, payload: &[u8]| {
            store.upload_chunk(AssetUploadChunkInput {
                kb_id: "test".into(),
                kb_root: root.path().into(),
                kb_data_dir: data.path().into(),
                assets_dir: "图片".into(),
                upload_id: "reuse".into(),
                file_name: file.into(),
                mime_type: "image/png".into(),
                total_bytes: payload.len() as u64,
                offset: 0,
                data_base64: BASE64_STANDARD.encode(payload),
                sha256: sha256_hex(payload),
                is_final: true,
            })
        };
        assert!(upload("说明.md", b"test").is_err());
        assert!(upload("图片/NEW.MD", b"test").is_err());
        let file = |data: &[u8]| upload("插图.png", data).unwrap().asset.unwrap().rel_path;
        assert_eq!(file(b"1"), "图片/插图.png");
        assert_eq!(file(b"2"), "图片/插图 2.png");
        assert_eq!(file(b"2"), "图片/插图 2.png");
        assert_eq!(fs::read(root.path().join("图片/插图.png")).unwrap(), b"1");
        assert_eq!(fs::read(root.path().join("图片/插图 2.png")).unwrap(), b"2");
        assert_eq!(
            fs::read_to_string(root.path().join("图片/说明.md")).unwrap(),
            "不可丢失"
        );
        assert_eq!(fs::read_dir(root.path().join("图片")).unwrap().count(), 3);
        assert_eq!(
            fs::read_dir(data.path().join("asset-staging"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn sequential_chunks_share_one_digest_until_the_file_changes() {
        let root = TempDir::new().unwrap();
        let store = KbAssetStore::new();
        let path = root.path().join("preview.png");
        let old = vec![1; 80_000];
        fs::write(&path, &old).unwrap();
        let read = |off| {
            store
                .read_cached_chunk(root.path(), "preview.png", off, None, None)
                .unwrap()
        };
        let digest = || {
            store
                .reads
                .lock()
                .unwrap()
                .values()
                .next()
                .unwrap()
                .1
                .clone()
        };
        assert_eq!(read(0).asset.sha256, sha256_hex(&old));
        let before = digest();
        assert_eq!(read(32_768).asset.sha256, before.as_ref());
        assert!(Arc::ptr_eq(&digest(), &before));
        let new = vec![2; 80_001];
        fs::write(&path, &new).unwrap();
        assert_eq!(read(65_536).asset.sha256, sha256_hex(&new));
        assert!(!Arc::ptr_eq(&digest(), &before));
    }

    #[test]
    fn chunked_asset_upload_read_and_etag_skip_roundtrips_over_64kib() {
        let kb_root = TempDir::new().expect("kb root");
        let data_dir = TempDir::new().expect("data dir");
        let store = KbAssetStore::new();

        // 100 KiB payload > 64 KiB Noise frame, split into 32 KiB chunks.
        let payload: Vec<u8> = (0..(100 * 1024)).map(|i| (i % 251) as u8).collect();
        let expected_sha = sha256_hex(&payload);

        let upload_id = "upl_100k_test".to_owned();
        let mut offset = 0usize;
        let mut final_rel = String::new();
        while offset < payload.len() {
            let end = (offset + KB_ASSET_MAX_CHUNK_BYTES).min(payload.len());
            let is_final = end == payload.len();
            let chunk = &payload[offset..end];
            let res = store
                .upload_chunk(AssetUploadChunkInput {
                    kb_id: "kb_test".to_owned(),
                    kb_root: kb_root.path().to_path_buf(),
                    kb_data_dir: data_dir.path().to_path_buf(),
                    assets_dir: "assets".to_owned(),
                    upload_id: upload_id.clone(),
                    file_name: "diagram.png".to_owned(),
                    mime_type: "image/png".to_owned(),
                    total_bytes: payload.len() as u64,
                    offset: offset as u64,
                    data_base64: BASE64_STANDARD.encode(chunk),
                    sha256: expected_sha.clone(),
                    is_final,
                })
                .expect("upload chunk");
            if !is_final {
                assert!(!res.completed);
                assert_eq!(res.bytes_received, end as u64);
                assert!(res.asset.is_none());
            } else {
                assert!(res.completed);
                let asset = res.asset.expect("completed asset");
                assert_eq!(asset.rel_path, "assets/diagram.png");
                assert_eq!(asset.sha256, expected_sha);
                assert_eq!(asset.mime_type, "image/png");
                assert_eq!(asset.byte_size, payload.len() as u64);
                final_rel = asset.rel_path;
            }
            offset = end;
        }

        // Cache hit short-circuit via if_none_match_sha256.
        let hit = KbAssetStore::read_chunk(
            kb_root.path(),
            &final_rel,
            0,
            Some(KB_ASSET_MAX_CHUNK_BYTES as u32),
            Some(&expected_sha),
        )
        .expect("etag hit");
        assert!(hit.not_modified);
        assert_eq!(hit.chunk_bytes, 0);
        assert!(hit.data_base64.is_empty());

        // Read back in 32 KiB chunks.
        let mut reconstructed = Vec::new();
        let mut read_offset = 0u64;
        loop {
            let chunk = KbAssetStore::read_chunk(
                kb_root.path(),
                &final_rel,
                read_offset,
                Some(KB_ASSET_MAX_CHUNK_BYTES as u32),
                None,
            )
            .expect("read chunk");
            assert!(!chunk.not_modified);
            assert_eq!(chunk.asset.sha256, expected_sha);
            let decoded = BASE64_STANDARD
                .decode(&chunk.data_base64)
                .expect("decode chunk");
            reconstructed.extend_from_slice(&decoded);
            if !chunk.has_more {
                break;
            }
            read_offset = chunk.next_offset.expect("next_offset");
        }
        assert_eq!(reconstructed, payload);

        // Oversized chunk (> 32 KiB) must be rejected.
        let oversized = vec![0u8; KB_ASSET_MAX_CHUNK_BYTES + 1];
        let err = store
            .upload_chunk(AssetUploadChunkInput {
                kb_id: "kb_test".to_owned(),
                kb_root: kb_root.path().to_path_buf(),
                kb_data_dir: data_dir.path().to_path_buf(),
                assets_dir: "assets".to_owned(),
                upload_id: "upl_too_big".to_owned(),
                file_name: "too-big.bin".to_owned(),
                mime_type: "application/octet-stream".to_owned(),
                total_bytes: oversized.len() as u64,
                offset: 0,
                data_base64: BASE64_STANDARD.encode(&oversized),
                sha256: sha256_hex(&oversized),
                is_final: true,
            })
            .expect_err("oversized chunk must fail");
        assert!(matches!(err, KbAssetError::PayloadTooLarge { .. }));

        // Path traversal must be rejected.
        let trav = store.upload_chunk(AssetUploadChunkInput {
            kb_id: "kb_test".to_owned(),
            kb_root: kb_root.path().to_path_buf(),
            kb_data_dir: data_dir.path().to_path_buf(),
            assets_dir: "assets".to_owned(),
            upload_id: "upl_trav".to_owned(),
            file_name: "../escape.png".to_owned(),
            mime_type: "image/png".to_owned(),
            total_bytes: 4,
            offset: 0,
            data_base64: BASE64_STANDARD.encode(b"test"),
            sha256: sha256_hex(b"test"),
            is_final: true,
        });
        assert!(matches!(trav, Err(KbAssetError::Path(_))));
    }
}
