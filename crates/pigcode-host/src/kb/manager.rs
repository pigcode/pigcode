//! `KnowledgeBaseManager`: host-side lifecycle, per-KB isolated `KbEngine` pool
//! (`<profileDir>/kb/<kb-id>/`), debounced FS watcher integration, real-time `HostEvent::Kb*`
//! emission, and unified async service facade for Desktop/Mobile RPC and built-in MCP tools.

mod ask;
mod board;
mod capture;
mod manual;
mod references;
mod review;
mod setup;
mod tasks;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Instant;

use chrono::NaiveDate;
use pigcode_kb::{
    CreateNoteRequest, DataViewDef, EngineError, ImportExternalRequest, ImportSourceKind, KbEngine,
    KbManifest as CoreManifest, SearchQuery as CoreSearchQuery, SnapshotStore, TemplateVars,
    UpdateNoteRequest, ViewQueryOptions, import_external_vault, new_kb_id, render_template,
};
use pigcode_protocol::domain::{DeviceRole, HostEvent, HostId, ProjectId, ThreadId};
use pigcode_protocol::kb::{
    KB_DEFAULT_SEARCH_LIMIT, KB_DEFAULT_TRASH_RETENTION_DAYS, KB_DEFAULT_VIEW_PAGE_SIZE,
    KbAgentPolicy, KbAssetReadChunkParams, KbAssetReadChunkResult, KbAssetUploadChunkParams,
    KbAssetUploadChunkResult, KbBookmarksListParams, KbBookmarksListResult, KbBookmarksSetParams,
    KbBookmarksSetResult, KbChangeKind, KbConfigureParams, KbConfigureResult, KbConflictDetail,
    KbCreateParams, KbCreateResult, KbDailyOpenParams, KbDailyOpenResult, KbDataView,
    KbDistillCommitParams, KbDistillCommitResult, KbDistillPreviewParams, KbDistillPreviewResult,
    KbGraphGlobalParams, KbGraphLocalParams, KbGraphResult, KbHistoryDiffParams,
    KbHistoryDiffResult, KbHistoryListParams, KbHistoryListResult, KbHistoryRestoreParams,
    KbHistoryRestoreResult, KbId, KbImportExternalParams, KbImportExternalResult, KbImportReport,
    KbImportSourceKind, KbLinksBacklinksParams, KbLinksBacklinksResult, KbLinksOutlinksParams,
    KbLinksOutlinksResult, KbListParams, KbListResult, KbMountProjectParams, KbMountProjectResult,
    KbNoteChangeKind, KbNoteCreateParams, KbNoteCreateResult, KbNoteDeleteParams,
    KbNoteDeleteResult, KbNoteDetail, KbNoteReadParams, KbNoteReadResult, KbNoteRenameParams,
    KbNoteRenameResult, KbNoteRestoreParams, KbNoteRestoreResult, KbNoteUpdateParams,
    KbNoteUpdateResult, KbProjectMount, KbRegisterParams, KbRegisterResult, KbReindexParams,
    KbReindexResult, KbSchemaChangeKind, KbSearchHit, KbSearchParams, KbSearchQuery,
    KbSearchResult, KbSnapshotId, KbSummary, KbTemplateApplyParams, KbTemplateApplyResult,
    KbTemplateListParams, KbTemplateListResult, KbTrashListParams, KbTrashListResult,
    KbTrashPurgeParams, KbTrashPurgeResult, KbTreeParams, KbTreeResult, KbTypeDeleteParams,
    KbTypeDeleteResult, KbTypeListParams, KbTypeListResult, KbTypeUpsertParams, KbTypeUpsertResult,
    KbUnmountProjectParams, KbUnmountProjectResult, KbUnregisterParams, KbUnregisterResult,
    KbViewDeleteParams, KbViewDeleteResult, KbViewLayout, KbViewListParams, KbViewListResult,
    KbViewQueryParams, KbViewQueryResult, KbViewSource, KbViewUpsertParams, KbViewUpsertResult,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError};
use serde_json::{Map, Value};
use thiserror::Error;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::git::{canonicalize_or_normalize, normalize_git_path};
use crate::storage::{
    KbRecord, KnowledgeBasePatch, NewKnowledgeBase, StorageError, StorageHandle, VisibleKbRecord,
};

use super::assets::{AssetUploadChunkInput, KbAssetError, KbAssetStore};
use super::batch::{
    BatchExecutionOutcome, ExtendedBatchRollback, KbBatchOp, KbDiffPreviewItem, KbWriteNoteInput,
    SingleWriteOutcome, execute_batch_ops_on_engine, execute_write_note_on_engine,
    preview_batch_ops_on_engine, preview_delete_on_engine, preview_rename_on_engine,
    preview_schema_op_on_engine, preview_write_note_on_engine, rollback_batch_on_engine,
};
use super::bookmarks::{KbBookmarksError, load_bookmarks, move_bookmarks, save_bookmarks};
use super::convert::{
    backlink_to_wire, data_view_from_wire, data_view_to_wire, graph_result_to_wire,
    manifest_from_wire, manifest_to_wire, note_detail_to_wire, note_source_to_value,
    note_summary_to_wire, note_type_from_wire, note_type_to_wire, outlink_to_wire,
    snapshot_reason_from_wire, snapshot_summary_to_wire, template_def_to_wire, trash_item_to_wire,
    tree_nodes_to_wire, view_query_result_to_wire, watched_schema_to_wire,
};
use super::distill::{build_distill_preview, slugify_note_name};
use super::path::{
    KbPathError, is_reserved_internal_rel_path, normalize_kb_rel_path, resolve_confined_path,
};
use super::watcher::{DEFAULT_KB_FS_DEBOUNCE, KbFsBatch, KbFsChange, KbFsWatcher};

/// Default broadcast channel capacity for `HostEvent::Kb*` notifications.
const DEFAULT_KB_EVENT_BUS_CAPACITY: usize = 512;

/// Hard upper bound on search or view query page sizes.
const MAX_KB_QUERY_LIMIT: u32 = 500;

/// Errors returned by [`KnowledgeBaseManager`] operations.
#[derive(Debug, Error)]
pub enum KbManagerError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),

    #[error("knowledge base not found: {0}")]
    KbNotFound(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("invalid parameters: {0}")]
    InvalidParams(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("conflict: {message}")]
    Conflict {
        message: String,
        detail: Option<Box<KbConflictDetail>>,
    },

    #[error("payload too large: {0}")]
    PayloadTooLarge(String),

    #[error("method not implemented: {0}")]
    NotImplemented(String),

    #[error("internal knowledge base error: {0}")]
    Internal(String),
}

impl KbManagerError {
    /// Converts this error into a JSON-RPC [`RpcError`], redacting internal host details for Mobile.
    #[must_use]
    pub fn to_rpc_error(&self, role: DeviceRole) -> RpcError {
        match self {
            Self::Storage(err) => {
                if role == DeviceRole::Mobile {
                    match err {
                        StorageError::NotFound { entity, id } => {
                            RpcError::new(ErrorCode::NotFound, format!("{entity} not found: {id}"))
                        }
                        StorageError::Conflict { entity, message } => RpcError::new(
                            ErrorCode::Conflict,
                            format!("{entity} conflict: {message}"),
                        ),
                        StorageError::InvalidInput(msg) | StorageError::InvalidCursor(msg) => {
                            RpcError::new(ErrorCode::InvalidParams, msg.clone())
                        }
                        StorageError::Forbidden(msg) => {
                            RpcError::new(ErrorCode::Forbidden, msg.clone())
                        }
                        StorageError::PayloadTooLarge {
                            size_bytes,
                            max_bytes,
                        } => RpcError::new(
                            ErrorCode::PayloadTooLarge,
                            format!(
                                "payload size {size_bytes} bytes exceeds maximum {max_bytes} bytes"
                            ),
                        ),
                        _ => RpcError::new(ErrorCode::InternalError, "internal storage error"),
                    }
                } else {
                    RpcError::new(err.to_error_code(), err.to_string())
                }
            }
            Self::KbNotFound(id) => RpcError::new(
                ErrorCode::NotFound,
                format!("knowledge base not found: {id}"),
            ),
            Self::NotFound(msg) => {
                let text = if role == DeviceRole::Mobile {
                    redact_mobile_error_message(msg, "requested knowledge base resource not found")
                } else {
                    msg.clone()
                };
                RpcError::new(ErrorCode::NotFound, text)
            }
            Self::InvalidParams(msg) => {
                let text = if role == DeviceRole::Mobile {
                    redact_mobile_error_message(msg, "invalid knowledge base request parameters")
                } else {
                    msg.clone()
                };
                RpcError::new(ErrorCode::InvalidParams, text)
            }
            Self::Forbidden(msg) => {
                let text = if role == DeviceRole::Mobile {
                    redact_mobile_error_message(msg, "operation forbidden")
                } else {
                    msg.clone()
                };
                RpcError::new(ErrorCode::Forbidden, text)
            }
            Self::Conflict { message, detail } => {
                let text = if role == DeviceRole::Mobile {
                    redact_mobile_error_message(
                        message,
                        "conflict updating knowledge base resource",
                    )
                } else {
                    message.clone()
                };
                let mut rpc = RpcError::new(ErrorCode::Conflict, text);
                if let Some(d) = detail
                    && let Ok(val) = serde_json::to_value(d)
                {
                    rpc = rpc.with_details(val);
                }
                rpc
            }
            Self::PayloadTooLarge(msg) => RpcError::new(ErrorCode::PayloadTooLarge, msg.clone()),
            Self::NotImplemented(msg) => RpcError::new(ErrorCode::MethodNotFound, msg.clone()),
            Self::Internal(msg) => {
                if role == DeviceRole::Mobile {
                    RpcError::new(ErrorCode::InternalError, "internal knowledge base error")
                } else {
                    RpcError::new(ErrorCode::InternalError, msg.clone())
                }
            }
        }
    }
}

impl From<KbPathError> for KbManagerError {
    fn from(err: KbPathError) -> Self {
        match err {
            KbPathError::EscapesRoot { path } => Self::Forbidden(format!(
                "path traversal or symlink escape rejected for `{path}`"
            )),
            KbPathError::InvalidPath { path, reason } => {
                Self::InvalidParams(format!("invalid relative path `{path}`: {reason}"))
            }
            KbPathError::InvalidRoot(io) => {
                Self::Internal(format!("knowledge base root inaccessible: {io}"))
            }
            KbPathError::Io { path, source } => {
                if source.kind() == std::io::ErrorKind::NotFound {
                    Self::NotFound(format!("path not found: {path}"))
                } else {
                    Self::Internal(format!("I/O error on `{path}`: {source}"))
                }
            }
        }
    }
}

impl From<KbAssetError> for KbManagerError {
    fn from(err: KbAssetError) -> Self {
        match err {
            KbAssetError::Path(p) => Self::from(p),
            KbAssetError::ReservedPath { path } => Self::Forbidden(format!(
                "cannot write asset inside reserved metadata directory `{path}`"
            )),
            KbAssetError::InvalidParams(msg) => Self::InvalidParams(msg),
            KbAssetError::PayloadTooLarge {
                size_bytes,
                max_bytes,
            } => Self::PayloadTooLarge(format!(
                "asset payload {size_bytes} bytes exceeds maximum {max_bytes} bytes"
            )),
            KbAssetError::Conflict(msg) => Self::Conflict {
                message: msg,
                detail: None,
            },
            KbAssetError::NotFound(msg) => Self::NotFound(msg),
            KbAssetError::Io(io) => Self::Internal(format!("asset I/O error: {io}")),
        }
    }
}

impl From<KbBookmarksError> for KbManagerError {
    fn from(err: KbBookmarksError) -> Self {
        match err {
            KbBookmarksError::Path(p) => Self::from(p),
            KbBookmarksError::InvalidItem(msg) => Self::InvalidParams(msg),
            KbBookmarksError::Io(io) => Self::Internal(format!("bookmarks I/O error: {io}")),
            KbBookmarksError::Serde(err) => Self::Internal(format!("bookmarks JSON error: {err}")),
        }
    }
}

fn map_engine_error(
    kb_id: &KbId,
    engine: Option<&mut KbEngine>,
    err: EngineError,
) -> KbManagerError {
    match err {
        EngineError::InvalidPath { path, reason } => {
            KbManagerError::InvalidParams(format!("invalid relative path `{path}`: {reason}"))
        }
        EngineError::PathTraversal { path } => KbManagerError::Forbidden(format!(
            "path traversal or symlink escape rejected for `{path}`"
        )),
        EngineError::InvalidSlug { slug, reason } => {
            KbManagerError::InvalidParams(format!("invalid slug `{slug}`: {reason}"))
        }
        EngineError::NoteNotFound(target) => {
            KbManagerError::NotFound(format!("note not found: {target}"))
        }
        EngineError::NotFound(msg) => KbManagerError::NotFound(msg),
        EngineError::AlreadyExists(path) => KbManagerError::Conflict {
            message: format!("note or file already exists: {path}"),
            detail: None,
        },
        EngineError::Conflict(detail) => {
            let message = format!(
                "optimistic concurrency conflict on `{}` (expected rev {}, current rev {})",
                detail.rel_path, detail.expected_revision, detail.current_revision
            );
            let remote_note = engine.and_then(|eng| {
                eng.read_note(&detail.rel_path)
                    .ok()
                    .map(|d| note_detail_to_wire(eng.index(), d))
            });
            let wire_detail = remote_note.map(|remote| {
                Box::new(KbConflictDetail {
                    kb_id: kb_id.clone(),
                    note_key: remote.summary.note_key.clone(),
                    rel_path: remote.summary.rel_path.clone(),
                    expected_revision: detail.expected_revision.max(0) as u64,
                    current_revision: remote.summary.revision,
                    remote_note: remote,
                })
            });
            KbManagerError::Conflict {
                message,
                detail: wire_detail,
            }
        }
        EngineError::ReviewConflict(message) => KbManagerError::Conflict {
            message: message.to_owned(),
            detail: None,
        },
        EngineError::InvalidQuery(msg) => KbManagerError::InvalidParams(msg),
        EngineError::YamlError(msg) => {
            KbManagerError::InvalidParams(format!("invalid YAML frontmatter: {msg}"))
        }
        EngineError::Json(err) => KbManagerError::InvalidParams(format!("JSON error: {err}")),
        EngineError::Sqlite(err) => {
            KbManagerError::Internal(format!("KB index SQLite error: {err}"))
        }
        EngineError::Io(err) => KbManagerError::Internal(format!("KB filesystem error: {err}")),
    }
}

/// Resolved per-run visible Knowledge Base entry used by MCP tools.
#[derive(Debug, Clone)]
pub struct VisibleKbEntry {
    pub record: KbRecord,
    pub effective_policy: KbAgentPolicy,
    pub explicitly_mounted: bool,
}

struct ManagedKb {
    root_path: PathBuf,
    data_dir: PathBuf,
    engine: Arc<Mutex<KbEngine>>,
    /// Registry restore installs the watcher immediately. The first client of
    /// this library reconciles downtime changes before using its saved index.
    reconciled: tokio::sync::OnceCell<()>,
}

/// Called under the same per-KB lock as explicit bookmark edits. A damaged
/// preferences file must not turn an already committed rename into a failed RPC.
fn sync_moved_bookmarks<'a>(
    engine: &KbEngine,
    moves: impl IntoIterator<Item = (&'a str, &'a str)>,
) {
    if let Err(err) = move_bookmarks(engine.data_dir(), moves) {
        warn!(error = %err, "failed to update KB bookmarks after moving notes");
    }
}

/// Only an explicit, empty typed note from a client asks for the type's
/// defaults. Preserve authored content and never change approved batch plans.
fn apply_blank_note_defaults(
    engine: &KbEngine,
    mut request: CreateNoteRequest,
) -> Result<CreateNoteRequest, EngineError> {
    let Some(slug) = request
        .note_type
        .as_deref()
        .filter(|_| request.content.is_empty())
    else {
        return Ok(request);
    };
    let Some(schema) = pigcode_kb::MetaStore::read_type(engine.kb_root(), slug)? else {
        return Ok(request);
    };
    if let Some(template) = schema
        .default_template
        .as_deref()
        .filter(|name| !name.trim().is_empty())
    {
        let tpl = engine.read_template(template)?.ok_or_else(|| {
            EngineError::NotFound(format!("未找到默认模板「{template}」，请检查笔记类型设置"))
        })?;
        request.content = render_template(
            &tpl.content,
            &TemplateVars {
                title: Some(pigcode_kb::stem_of_rel_path(&request.rel_path).into()),
                ..Default::default()
            },
        );
    }
    let (header, _, _) = pigcode_kb::YamlFrontmatter::split_markdown(&request.content);
    let props = request.properties.get_or_insert_with(Map::new);
    for field in schema.fields {
        if props.contains_key(&field.key)
            || header
                .as_ref()
                .is_some_and(|fm| fm.get(&field.key).is_some())
        {
            continue;
        }
        if let Some(value) = field.default {
            props.insert(field.key, value);
        } else if field.kind == pigcode_kb::FieldKind::Select
            && field.required
            && let Some(option) = field.options.first()
        {
            props.insert(field.key, Value::String(option.value.clone()));
        }
    }
    // The source tags are constraints on a view. Merge them with the template.
    if let Some(header) = header
        && let Some(Value::Array(tags)) = props.get_mut("tags")
    {
        for tag in header.tags() {
            if !tags.iter().any(|v| v.as_str() == Some(&tag)) {
                tags.push(Value::String(tag));
            }
        }
    }
    Ok(request)
}

struct ManagerInner {
    ask: ask::Sessions,
    manual: manual::Reviews,
    setup: setup::Plans,
    run_references: Mutex<references::Bindings>,
    profile_dir: PathBuf,
    storage: StorageHandle,
    host_id: HostId,
    engines: RwLock<HashMap<String, Arc<ManagedKb>>>,
    assets: Arc<KbAssetStore>,
    watcher: Option<KbFsWatcher>,
    events_tx: broadcast::Sender<HostEvent>,
    shutdown_tx: watch::Sender<bool>,
    watcher_task: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for ManagerInner {
    fn drop(&mut self) {
        let _prev = self.shutdown_tx.send_replace(true);
    }
}

/// Host-wide Knowledge Base manager coordinating registration in `pigcode.db`, isolated per-KB
/// `KbEngine` instances under `<profileDir>/kb/<kb-id>/`, real-time FS watching, and `HostEvent`
/// broadcasting.
#[derive(Clone)]
pub struct KnowledgeBaseManager {
    inner: Arc<ManagerInner>,
}

impl fmt::Debug for KnowledgeBaseManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let open_count = self
            .inner
            .engines
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("KnowledgeBaseManager")
            .field("profile_dir", &self.inner.profile_dir)
            .field("host_id", &self.inner.host_id)
            .field("open_engines", &open_count)
            .finish()
    }
}

impl KnowledgeBaseManager {
    /// Starts a new [`KnowledgeBaseManager`] for `profile_dir` + `storage` + `host_id` with a live
    /// 150ms-debounced filesystem watcher.
    #[must_use]
    pub fn start(profile_dir: PathBuf, storage: StorageHandle, host_id: HostId) -> Self {
        let (events_tx, _) = broadcast::channel(DEFAULT_KB_EVENT_BUS_CAPACITY);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (batch_tx, batch_rx) = mpsc::unbounded_channel::<KbFsBatch>();

        let watcher = match KbFsWatcher::start(batch_tx, DEFAULT_KB_FS_DEBOUNCE) {
            Ok(w) => Some(w),
            Err(err) => {
                warn!(error = %err, "failed to initialize KB filesystem watcher; external FS live watch disabled");
                None
            }
        };

        let inner = Arc::new(ManagerInner {
            ask: ask::Sessions::new(&profile_dir),
            manual: manual::Reviews::default(),
            setup: Default::default(),
            run_references: Mutex::default(),
            profile_dir,
            storage,
            host_id,
            engines: RwLock::new(HashMap::new()),
            assets: Arc::new(KbAssetStore::new()),
            watcher,
            events_tx,
            shutdown_tx,
            watcher_task: Mutex::new(None),
        });

        let manager = Self { inner };

        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let weak_inner = Arc::downgrade(&manager.inner);
            let handle = rt.spawn(run_watcher_batch_consumer(
                weak_inner,
                batch_rx,
                shutdown_rx,
            ));
            *manager
                .inner
                .watcher_task
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
        }

        manager
    }

    /// Loads all previously registered KBs from `pigcode.db`, lazily attaches watches for existing
    /// directories without modifying any disk files.
    pub async fn attach_persisted_kbs(&self) {
        let records = match self.inner.storage.list_knowledge_bases().await {
            Ok(list) => list,
            Err(err) => {
                warn!(error = %err, "failed loading persisted knowledge bases on startup");
                return;
            }
        };

        for rec in records {
            let kb_id = KbId(rec.id.clone());
            if let Err(err) = self.attach_engine_for_record(&rec).await {
                warn!(
                    kb_id = %kb_id.0,
                    root = %rec.root_path,
                    error = %err,
                    "skipping unavailable persisted knowledge base on startup"
                );
            }
        }
    }

    /// Subscribes to the authoritative [`HostEvent`] broadcast bus for `kb.changed`,
    /// `kb.noteChanged`, and `kb.schemaChanged`.
    #[must_use]
    pub fn subscribe_events(&self) -> broadcast::Receiver<HostEvent> {
        self.inner.events_tx.subscribe()
    }

    /// Returns the host-private data directory `<profileDir>/kb/<kb-id>/` for `kb_id`.
    #[must_use]
    pub fn kb_data_dir(&self, kb_id: &KbId) -> PathBuf {
        self.inner.profile_dir.join("kb").join(&kb_id.0)
    }

    /// Returns the Host ID associated with this manager.
    #[must_use]
    pub fn host_id(&self) -> HostId {
        self.inner.host_id.clone()
    }

    /// Returns a reference to the backing [`StorageHandle`].
    #[must_use]
    pub fn storage(&self) -> &StorageHandle {
        &self.inner.storage
    }

    /// Gracefully stops the FS watcher and releases all open `KbEngine` SQLite handles.
    pub async fn shutdown(&self) {
        let _prev = self.inner.shutdown_tx.send_replace(true);
        if let Some(ref watcher) = self.inner.watcher {
            watcher.shutdown().await;
        }
        let handle = {
            let mut guard = self
                .inner
                .watcher_task
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.take()
        };
        if let Some(join) = handle {
            let _joined = join.await;
        }
        let mut engines = self
            .inner
            .engines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        engines.clear();
    }

    fn emit_event(&self, event: HostEvent) {
        if self.inner.events_tx.send(event).is_err() {
            debug!("no active KnowledgeBaseManager event subscribers");
        }
    }

    fn suppress_write_bytes(&self, kb_id: &KbId, rel_path: &str, bytes: &[u8]) {
        if let Some(ref watcher) = self.inner.watcher {
            watcher.suppress_write_bytes(&kb_id.0, rel_path, bytes);
        }
    }

    fn suppress_write_sha(&self, kb_id: &KbId, rel_path: &str, sha256: &str) {
        if let Some(ref watcher) = self.inner.watcher {
            watcher.suppress_write(&kb_id.0, rel_path, sha256);
        }
    }

    fn suppress_delete(&self, kb_id: &KbId, rel_path: &str) {
        if let Some(ref watcher) = self.inner.watcher {
            watcher.suppress_delete(&kb_id.0, rel_path);
        }
    }

    async fn get_record_or_err(&self, kb_id: &KbId) -> Result<KbRecord, KbManagerError> {
        let id = kb_id.0.trim();
        if id.is_empty() {
            return Err(KbManagerError::InvalidParams(
                "kbId must not be empty".to_owned(),
            ));
        }
        self.inner
            .storage
            .get_knowledge_base(id.to_owned())
            .await?
            .ok_or_else(|| KbManagerError::KbNotFound(id.to_owned()))
    }

    async fn ensure_engine_for_record(
        &self,
        record: &KbRecord,
    ) -> Result<Arc<ManagedKb>, KbManagerError> {
        let managed = self.attach_engine_for_record(record).await?;
        // Do not stall unrelated host startup or serve the old index while
        // simultaneous tree/search requests race the first disk scan.
        managed
            .reconciled
            .get_or_try_init(|| async {
                let engine = Arc::clone(&managed.engine);
                tokio::task::spawn_blocking(move || {
                    engine
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .reindex_all(false)
                        .map(|_| ())
                })
                .await
                .map_err(|err| KbManagerError::Internal(format!("KB refresh join error: {err}")))?
                .map_err(|err| map_engine_error(&KbId(record.id.clone()), None, err))
            })
            .await?;
        Ok(managed)
    }

    async fn attach_engine_for_record(
        &self,
        record: &KbRecord,
    ) -> Result<Arc<ManagedKb>, KbManagerError> {
        {
            let guard = self
                .inner
                .engines
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = guard.get(&record.id)
                && existing.root_path.is_dir()
            {
                return Ok(Arc::clone(existing));
            }
        }
        // Evict stale cached engine if the underlying root directory disappeared on disk.
        {
            let mut guard = self
                .inner
                .engines
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = guard.get(&record.id)
                && !existing.root_path.is_dir()
            {
                guard.remove(&record.id);
                if let Some(ref watcher) = self.inner.watcher {
                    watcher.unwatch_kb(&record.id);
                }
            }
        }

        let kb_id = KbId(record.id.clone());
        let root_path = PathBuf::from(&record.root_path);
        if !root_path.is_dir() {
            return Err(KbManagerError::NotFound(
                "knowledge base directory is currently unavailable on host".to_owned(),
            ));
        }
        let data_dir = self.kb_data_dir(&kb_id);
        let fallback_name = record.name.clone();

        let (engine, ignore_globs) = tokio::task::spawn_blocking(move || {
            let eng = KbEngine::open(&root_path, &data_dir, fallback_name)?;
            let globs = eng
                .manifest()
                .map(|m| m.ignore_globs)
                .unwrap_or_else(|_| pigcode_kb::default_ignore_globs());
            Ok::<_, EngineError>((eng, globs))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB open join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        let managed = Arc::new(ManagedKb {
            root_path: PathBuf::from(&record.root_path),
            data_dir: self.kb_data_dir(&kb_id),
            engine: Arc::new(Mutex::new(engine)),
            reconciled: tokio::sync::OnceCell::new(),
        });

        let mut guard = self
            .inner
            .engines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard
            .entry(record.id.clone())
            .or_insert_with(|| Arc::clone(&managed));
        let chosen = Arc::clone(entry);
        drop(guard);

        if let Some(ref watcher) = self.inner.watcher
            && let Err(err) = watcher.watch_kb(&record.id, &chosen.root_path, ignore_globs)
        {
            warn!(
                kb_id = %record.id,
                error = %err,
                "failed attaching filesystem watcher to knowledge base"
            );
        }

        Ok(chosen)
    }

    async fn resolve_managed(
        &self,
        kb_id: &KbId,
    ) -> Result<(KbRecord, Arc<ManagedKb>), KbManagerError> {
        let record = self.get_record_or_err(kb_id).await?;
        let managed = self.ensure_engine_for_record(&record).await?;
        Ok((record, managed))
    }

    async fn build_summary(&self, record: &KbRecord) -> Result<KbSummary, KbManagerError> {
        let mounts: Vec<KbProjectMount> = self
            .inner
            .storage
            .list_kb_project_mounts(record.id.clone())
            .await?
            .into_iter()
            .map(|m| m.to_wire())
            .collect();

        let (has_meta_layer, note_count, manifest, counts) =
            match self.ensure_engine_for_record(record).await {
                Ok(managed) => {
                    let engine_arc = Arc::clone(&managed.engine);
                    tokio::task::spawn_blocking(move || {
                        let guard = engine_arc
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let has_meta = guard.has_meta_dir();
                        let count = guard.index().note_count().unwrap_or(0);
                        let manifest = guard
                            .manifest()
                            .ok()
                            .map(|m| Box::new(manifest_to_wire(&m)));
                        (
                            has_meta,
                            count,
                            manifest,
                            guard.review_counts().unwrap_or_default(),
                        )
                    })
                    .await
                    .unwrap_or_default()
                }
                Err(_) => (
                    Path::new(&record.root_path).join(".pigcode-kb").is_dir(),
                    0,
                    None,
                    Vec::new(),
                ),
            };
        let review_counts = self.visible_review_counts(record, &mounts, counts).await?;
        Ok(KbSummary {
            id: KbId(record.id.clone()),
            host_id: self.inner.host_id.clone(),
            name: record.name.clone(),
            root_path: Some(record.root_path.clone()),
            description: record.description.clone(),
            global_enabled: record.global_enabled,
            default_agent_policy: record.default_agent_policy.into(),
            trash_retention_days: record.trash_retention_days,
            has_meta_layer,
            inbox_dir: manifest.as_ref().and_then(|m| {
                if !m.inbox.enabled {
                    return Some(String::new());
                }
                let dir = pigcode_kb::normalize_folder_prefix(m.inbox.dir.trim()).ok()?;
                if dir.is_empty() {
                    Some(dir)
                } else {
                    pigcode_kb::normalize_user_rel_path(&dir).ok()
                }
            }),
            manifest,
            note_count,
            review_counts,
            mounted_projects: mounts,
            created_at: record.created_at.clone(),
            updated_at: record.updated_at.clone(),
        })
    }

    // -----------------------------------------------------------------------
    // Desktop-Only Lifecycle & Registry Operations
    // -----------------------------------------------------------------------

    /// `kb.create` — creates a brand-new KB directory, initializes `.pigcode-kb/manifest.json`,
    /// registers in `pigcode.db`, starts FS watching, and broadcasts `kb.changed`.
    pub async fn create_kb(
        &self,
        params: KbCreateParams,
    ) -> Result<KbCreateResult, KbManagerError> {
        let name = params.name.trim().to_owned();
        if name.is_empty() {
            return Err(KbManagerError::InvalidParams(
                "knowledge base name must not be empty".to_owned(),
            ));
        }

        let target_dir = match params
            .root_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(explicit) => PathBuf::from(explicit),
            None => {
                let slug = slugify_note_name(&name);
                self.inner.profile_dir.join("knowledge-bases").join(slug)
            }
        };

        if target_dir.exists() {
            if !target_dir.is_dir() {
                return Err(KbManagerError::InvalidParams(format!(
                    "target rootPath `{}` exists and is not a directory",
                    target_dir.display()
                )));
            }
            let mut entries = fs::read_dir(&target_dir).map_err(|err| {
                KbManagerError::InvalidParams(format!(
                    "cannot inspect target rootPath `{}`: {err}",
                    target_dir.display()
                ))
            })?;
            if entries.next().is_some() {
                return Err(KbManagerError::Conflict {
                    message: format!(
                        "target directory `{}` is not empty; use `kb.register` for existing directories",
                        target_dir.display()
                    ),
                    detail: None,
                });
            }
        } else {
            fs::create_dir_all(&target_dir).map_err(|err| {
                KbManagerError::InvalidParams(format!(
                    "failed to create knowledge base directory `{}`: {err}",
                    target_dir.display()
                ))
            })?;
        }

        let canonical = canonicalize_or_normalize(&target_dir);
        let normalized_root = normalize_git_path(&canonical);

        if self
            .inner
            .storage
            .get_knowledge_base_by_root_path(normalized_root.clone())
            .await?
            .is_some()
        {
            return Err(KbManagerError::Conflict {
                message: format!("knowledge base already registered at `{normalized_root}`"),
                detail: None,
            });
        }

        let description = params.description.unwrap_or_default();
        let record = self
            .inner
            .storage
            .create_knowledge_base(NewKnowledgeBase {
                id: None,
                name: name.clone(),
                root_path: normalized_root,
                description: description.clone(),
                global_enabled: params.global_enabled.unwrap_or(false),
                default_agent_policy: params.default_agent_policy.unwrap_or_default().into(),
                trash_retention_days: Some(
                    params
                        .trash_retention_days
                        .unwrap_or(KB_DEFAULT_TRASH_RETENTION_DAYS),
                ),
                created_at: None,
            })
            .await?;

        let kb_id = KbId(record.id.clone());
        let data_dir = self.kb_data_dir(&kb_id);
        let root_for_init = PathBuf::from(&record.root_path);
        let manifest = CoreManifest::default_with_name(&name, &description);
        let manifest_bytes = serialize_meta_json(&manifest);
        let ignore_globs = manifest.ignore_globs.clone();

        let init_res = tokio::task::spawn_blocking(move || {
            let mut eng = KbEngine::init_new(&root_for_init, &data_dir, &manifest)?;
            let _ = eng.reindex_all(false)?;
            Ok::<_, EngineError>(eng)
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB init join error: {err}")))?;

        let engine = match init_res {
            Ok(eng) => eng,
            Err(err) => {
                let _deleted = self
                    .inner
                    .storage
                    .delete_knowledge_base(record.id.clone())
                    .await;
                return Err(map_engine_error(&kb_id, None, err));
            }
        };

        let managed = Arc::new(ManagedKb {
            root_path: PathBuf::from(&record.root_path),
            data_dir: self.kb_data_dir(&kb_id),
            engine: Arc::new(Mutex::new(engine)),
            reconciled: tokio::sync::OnceCell::new_with(Some(())),
        });

        self.inner
            .engines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(record.id.clone(), Arc::clone(&managed));

        self.suppress_write_bytes(&kb_id, ".pigcode-kb/manifest.json", &manifest_bytes);
        if let Some(ref watcher) = self.inner.watcher
            && let Err(err) = watcher.watch_kb(&record.id, &managed.root_path, ignore_globs)
        {
            warn!(kb_id = %record.id, error = %err, "failed watching newly created KB");
        }

        let summary = self.build_summary(&record).await?;
        self.emit_event(HostEvent::KbChanged {
            kb_id,
            kind: KbChangeKind::Created,
            kb: Some(summary.clone()),
            indexed_notes: Some(summary.note_count),
            total_notes: Some(summary.note_count),
        });

        Ok(KbCreateResult { kb: summary })
    }

    /// `kb.importExternal` — one-way read-only import from an external Obsidian Vault or plain
    /// Markdown directory into a new Pigcode Knowledge Base, performing link/asset normalization,
    /// single-transaction full indexing, registration in `pigcode.db`, and delayed watcher start.
    pub async fn import_external(
        &self,
        params: KbImportExternalParams,
    ) -> Result<KbImportExternalResult, KbManagerError> {
        let source_raw = params.source_path.trim();
        if source_raw.is_empty() {
            return Err(KbManagerError::InvalidParams(
                "sourcePath must not be empty".to_owned(),
            ));
        }
        let target_name = params.target_name.trim().to_owned();
        if target_name.is_empty() {
            return Err(KbManagerError::InvalidParams(
                "targetName must not be empty".to_owned(),
            ));
        }

        let target_dir = match params
            .target_root_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(explicit) => PathBuf::from(explicit),
            None => {
                let slug = slugify_note_name(&target_name);
                self.inner.profile_dir.join("knowledge-bases").join(slug)
            }
        };

        // Pre-check whether target path is already registered in pigcode.db before touching disk.
        let precheck_root = normalize_git_path(&canonicalize_or_normalize(&target_dir));
        if self
            .inner
            .storage
            .get_knowledge_base_by_root_path(precheck_root.clone())
            .await?
            .is_some()
        {
            return Err(KbManagerError::Conflict {
                message: format!("knowledge base already registered at `{precheck_root}`"),
                detail: None,
            });
        }

        let kb_id = KbId(new_kb_id());
        let data_dir = self.kb_data_dir(&kb_id);
        let source_root = PathBuf::from(source_raw);
        let source_kind = match params.source_kind {
            KbImportSourceKind::ObsidianVault => ImportSourceKind::ObsidianVault,
            KbImportSourceKind::MarkdownFolder => ImportSourceKind::MarkdownFolder,
        };
        let existed_before = target_dir.exists();

        let target_for_blocking = target_dir.clone();
        let data_for_blocking = data_dir.clone();
        let name_for_blocking = target_name.clone();

        let import_res = tokio::task::spawn_blocking(move || {
            let outcome = import_external_vault(&ImportExternalRequest {
                source_root,
                source_kind,
                target_root: target_for_blocking.clone(),
                target_name: name_for_blocking.clone(),
                description: String::new(),
            })?;

            // Open engine and index the entire imported vault in a single SQLite transaction
            // BEFORE attaching the filesystem watcher (avoids watcher event storm).
            let mut engine =
                KbEngine::open(&target_for_blocking, &data_for_blocking, name_for_blocking)?;
            let _ = engine.reindex_all(false)?;
            let canonical_target = canonicalize_or_normalize(&target_for_blocking);
            Ok::<_, EngineError>((outcome, engine, canonical_target))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB import join error: {err}")))?;

        let (outcome, engine, canonical_target) = match import_res {
            Ok(v) => v,
            Err(err) => {
                let _cleanup_data = fs::remove_dir_all(&data_dir);
                if !existed_before {
                    let _cleanup_target = fs::remove_dir_all(&target_dir);
                }
                return Err(map_engine_error(&kb_id, None, err));
            }
        };

        let normalized_root = normalize_git_path(&canonical_target);
        if self
            .inner
            .storage
            .get_knowledge_base_by_root_path(normalized_root.clone())
            .await?
            .is_some()
        {
            drop(engine);
            let _cleanup_data = fs::remove_dir_all(&data_dir);
            if !existed_before {
                let _cleanup_target = fs::remove_dir_all(&target_dir);
            }
            return Err(KbManagerError::Conflict {
                message: format!("knowledge base already registered at `{normalized_root}`"),
                detail: None,
            });
        }

        let record = match self
            .inner
            .storage
            .create_knowledge_base(NewKnowledgeBase {
                id: Some(kb_id.0.clone()),
                name: target_name,
                root_path: normalized_root,
                description: outcome.manifest.description.clone(),
                global_enabled: params.global_enabled.unwrap_or(false),
                default_agent_policy: params
                    .default_agent_policy
                    .unwrap_or(KbAgentPolicy::ReadOnly)
                    .into(),
                trash_retention_days: Some(KB_DEFAULT_TRASH_RETENTION_DAYS),
                created_at: None,
            })
            .await
        {
            Ok(rec) => rec,
            Err(err) => {
                drop(engine);
                let _cleanup_data = fs::remove_dir_all(&data_dir);
                if !existed_before {
                    let _cleanup_target = fs::remove_dir_all(&target_dir);
                }
                return Err(KbManagerError::Storage(err));
            }
        };

        let manifest_bytes = serialize_meta_json(&outcome.manifest);
        let ignore_globs = outcome.manifest.ignore_globs.clone();

        let managed = Arc::new(ManagedKb {
            root_path: PathBuf::from(&record.root_path),
            data_dir: self.kb_data_dir(&kb_id),
            engine: Arc::new(Mutex::new(engine)),
            reconciled: tokio::sync::OnceCell::new_with(Some(())),
        });

        self.inner
            .engines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(record.id.clone(), Arc::clone(&managed));

        // Suppress manifest write echo and ONLY NOW attach filesystem watcher after full import+index.
        self.suppress_write_bytes(&kb_id, ".pigcode-kb/manifest.json", &manifest_bytes);
        if let Some(ref watcher) = self.inner.watcher
            && let Err(err) = watcher.watch_kb(&record.id, &managed.root_path, ignore_globs)
        {
            warn!(kb_id = %record.id, error = %err, "failed watching newly imported KB");
        }

        let summary = self.build_summary(&record).await?;
        self.emit_event(HostEvent::KbChanged {
            kb_id,
            kind: KbChangeKind::Created,
            kb: Some(summary.clone()),
            indexed_notes: Some(summary.note_count),
            total_notes: Some(summary.note_count),
        });

        Ok(KbImportExternalResult {
            report: KbImportReport {
                kb: summary,
                notes_imported: outcome.notes_imported,
                assets_imported: outcome.assets_imported,
                links_rewritten: outcome.links_rewritten,
                warnings: outcome.warnings,
            },
        })
    }

    /// `kb.register` — registers an existing local directory with **strict zero-intrusion**:
    /// NEVER creates `.pigcode-kb/` and NEVER modifies existing `.md` files on disk.
    pub async fn register_kb(
        &self,
        params: KbRegisterParams,
    ) -> Result<KbRegisterResult, KbManagerError> {
        let raw_path = params.root_path.trim();
        if raw_path.is_empty() {
            return Err(KbManagerError::InvalidParams(
                "rootPath must not be empty".to_owned(),
            ));
        }

        let path = Path::new(raw_path);
        let meta = fs::metadata(path).map_err(|err| {
            KbManagerError::InvalidParams(format!(
                "knowledge base rootPath `{raw_path}` is not accessible: {err}"
            ))
        })?;
        if !meta.is_dir() {
            return Err(KbManagerError::InvalidParams(format!(
                "knowledge base rootPath `{raw_path}` is not a directory"
            )));
        }

        let canonical = canonicalize_or_normalize(path);
        let normalized_root = normalize_git_path(&canonical);

        if self
            .inner
            .storage
            .get_knowledge_base_by_root_path(normalized_root.clone())
            .await?
            .is_some()
        {
            return Err(KbManagerError::Conflict {
                message: format!("knowledge base already registered at `{normalized_root}`"),
                detail: None,
            });
        }

        let default_name = canonical
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Knowledge Base")
            .to_owned();
        let name = params
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or(default_name, ToOwned::to_owned);

        let record = self
            .inner
            .storage
            .create_knowledge_base(NewKnowledgeBase {
                id: None,
                name: name.clone(),
                root_path: normalized_root,
                description: params.description.unwrap_or_default(),
                global_enabled: params.global_enabled.unwrap_or(false),
                default_agent_policy: params.default_agent_policy.unwrap_or_default().into(),
                trash_retention_days: Some(
                    params
                        .trash_retention_days
                        .unwrap_or(KB_DEFAULT_TRASH_RETENTION_DAYS),
                ),
                created_at: None,
            })
            .await?;

        let kb_id = KbId(record.id.clone());
        let data_dir = self.kb_data_dir(&kb_id);
        let root_for_open = PathBuf::from(&record.root_path);

        let open_res = tokio::task::spawn_blocking(move || {
            let mut eng = KbEngine::open(&root_for_open, &data_dir, name)?;
            let report = eng.reindex_all(false)?;
            let globs = eng
                .manifest()
                .map(|m| m.ignore_globs)
                .unwrap_or_else(|_| pigcode_kb::default_ignore_globs());
            Ok::<_, EngineError>((eng, report, globs))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB register join error: {err}")))?;

        let (engine, _report, ignore_globs) = match open_res {
            Ok(tuple) => tuple,
            Err(err) => {
                let _deleted = self
                    .inner
                    .storage
                    .delete_knowledge_base(record.id.clone())
                    .await;
                return Err(map_engine_error(&kb_id, None, err));
            }
        };

        let managed = Arc::new(ManagedKb {
            root_path: PathBuf::from(&record.root_path),
            data_dir: self.kb_data_dir(&kb_id),
            engine: Arc::new(Mutex::new(engine)),
            reconciled: tokio::sync::OnceCell::new_with(Some(())),
        });

        self.inner
            .engines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(record.id.clone(), Arc::clone(&managed));

        if let Some(ref watcher) = self.inner.watcher
            && let Err(err) = watcher.watch_kb(&record.id, &managed.root_path, ignore_globs)
        {
            warn!(kb_id = %record.id, error = %err, "failed watching registered KB");
        }

        let summary = self.build_summary(&record).await?;
        self.emit_event(HostEvent::KbChanged {
            kb_id,
            kind: KbChangeKind::Registered,
            kb: Some(summary.clone()),
            indexed_notes: Some(summary.note_count),
            total_notes: Some(summary.note_count),
        });

        Ok(KbRegisterResult { kb: summary })
    }

    /// `kb.unregister` — removes registration and host-private `<profileDir>/kb/<kb-id>/`.
    /// NEVER deletes disk files under `root_path` unless `delete_files == true` AND `confirm_name`
    /// matches the KB name verbatim!
    pub async fn unregister_kb(
        &self,
        params: KbUnregisterParams,
    ) -> Result<KbUnregisterResult, KbManagerError> {
        let Some(record) = self
            .inner
            .storage
            .get_knowledge_base(params.kb_id.0.clone())
            .await?
        else {
            return Ok(KbUnregisterResult {
                unregistered: false,
                deleted_files: false,
            });
        };

        if params.delete_files {
            let confirmed = params
                .confirm_name
                .as_deref()
                .is_some_and(|c| c == record.name);
            if !confirmed {
                return Err(KbManagerError::InvalidParams(format!(
                    "deleteFiles=true requires confirmName to exactly match `{}`",
                    record.name
                )));
            }
        }

        if let Some(ref watcher) = self.inner.watcher {
            watcher.unwatch_kb(&record.id);
        }
        self.inner.assets.clear_for_kb(&record.id);
        {
            let mut engines = self
                .inner
                .engines
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            engines.remove(&record.id);
        }

        let unregistered = self
            .inner
            .storage
            .delete_knowledge_base(record.id.clone())
            .await?;

        // Clean up host-private index/snapshots/trash/bookmarks dir (only after verifying safe ID).
        if record
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            let data_dir = self.kb_data_dir(&params.kb_id);
            if data_dir.exists()
                && let Err(err) = fs::remove_dir_all(&data_dir)
            {
                warn!(
                    kb_id = %record.id,
                    dir = %data_dir.display(),
                    error = %err,
                    "best-effort cleanup of host-private KB data dir failed"
                );
            }
        }

        let mut deleted_files = false;
        if params.delete_files {
            let root = PathBuf::from(&record.root_path);
            if root.exists() {
                fs::remove_dir_all(&root).map_err(|err| {
                    KbManagerError::Internal(format!(
                        "failed deleting knowledge base directory `{}`: {err}",
                        root.display()
                    ))
                })?;
                deleted_files = true;
            }
        }

        if unregistered {
            self.emit_event(HostEvent::KbChanged {
                kb_id: params.kb_id,
                kind: KbChangeKind::Unregistered,
                kb: None,
                indexed_notes: None,
                total_notes: None,
            });
        }

        Ok(KbUnregisterResult {
            unregistered,
            deleted_files,
        })
    }

    /// `kb.configure` — updates persisted KB registry settings and optional `.pigcode-kb/manifest.json`.
    pub async fn configure_kb(
        &self,
        params: KbConfigureParams,
    ) -> Result<KbConfigureResult, KbManagerError> {
        let kb_id = params.kb_id.clone();
        let updated = self
            .inner
            .storage
            .update_knowledge_base(
                kb_id.0.clone(),
                KnowledgeBasePatch {
                    name: params.name,
                    description: params.description,
                    global_enabled: params.global_enabled,
                    default_agent_policy: params.default_agent_policy.map(Into::into),
                    trash_retention_days: params.trash_retention_days,
                },
            )
            .await?;

        let mut manifest_written = false;
        if let Some(ref wire_manifest) = params.manifest {
            let managed = self.ensure_engine_for_record(&updated).await?;
            let core_manifest = manifest_from_wire(wire_manifest);
            let ignore_globs = core_manifest.ignore_globs.clone();
            let engine_arc = Arc::clone(&managed.engine);
            let kb_id_clone = kb_id.clone();
            let manifest_bytes = serialize_meta_json(&core_manifest);
            self.suppress_write_bytes(&kb_id, ".pigcode-kb/manifest.json", &manifest_bytes);

            let written = tokio::task::spawn_blocking(move || {
                let guard = engine_arc
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                pigcode_kb::MetaStore::write_manifest_bytes(guard.kb_root(), &core_manifest)
            })
            .await
            .map_err(|err| KbManagerError::Internal(format!("manifest write join error: {err}")))?
            .map_err(|err| map_engine_error(&kb_id_clone, None, err))?;

            if written != manifest_bytes {
                self.suppress_write_bytes(&kb_id, ".pigcode-kb/manifest.json", &written);
            }
            if let Some(ref watcher) = self.inner.watcher {
                watcher.update_ignore_globs(&kb_id.0, ignore_globs);
            }
            manifest_written = true;
        }

        let summary = self.build_summary(&updated).await?;
        self.emit_event(HostEvent::KbChanged {
            kb_id: kb_id.clone(),
            kind: KbChangeKind::Updated,
            kb: Some(summary.clone()),
            indexed_notes: Some(summary.note_count),
            total_notes: Some(summary.note_count),
        });
        if manifest_written {
            self.emit_event(HostEvent::KbSchemaChanged {
                kb_id,
                kind: KbSchemaChangeKind::Manifest,
                slug: None,
                removed: false,
            });
        }

        Ok(KbConfigureResult { kb: summary })
    }

    /// `kb.mountProject` — mounts a Knowledge Base onto a same-host project with optional policy override.
    pub async fn mount_project(
        &self,
        params: KbMountProjectParams,
    ) -> Result<KbMountProjectResult, KbManagerError> {
        let mount_rec = self
            .inner
            .storage
            .mount_kb_to_project(
                params.project_id,
                params.kb_id.0.clone(),
                params.agent_policy_override.map(Into::into),
            )
            .await?;
        let record = self.get_record_or_err(&params.kb_id).await?;
        let summary = self.build_summary(&record).await?;

        self.emit_event(HostEvent::KbChanged {
            kb_id: params.kb_id,
            kind: KbChangeKind::MountChanged,
            kb: Some(summary.clone()),
            indexed_notes: Some(summary.note_count),
            total_notes: Some(summary.note_count),
        });

        Ok(KbMountProjectResult {
            kb: summary,
            mount: mount_rec.to_wire(),
        })
    }

    /// `kb.unmountProject` — unmounts a Knowledge Base from a project.
    pub async fn unmount_project(
        &self,
        params: KbUnmountProjectParams,
    ) -> Result<KbUnmountProjectResult, KbManagerError> {
        let record = self.get_record_or_err(&params.kb_id).await?;
        let unmounted = self
            .inner
            .storage
            .unmount_kb_from_project(params.project_id, params.kb_id.0.clone())
            .await?;
        let summary = self.build_summary(&record).await?;

        if unmounted {
            self.emit_event(HostEvent::KbChanged {
                kb_id: params.kb_id,
                kind: KbChangeKind::MountChanged,
                kb: Some(summary.clone()),
                indexed_notes: Some(summary.note_count),
                total_notes: Some(summary.note_count),
            });
        }

        Ok(KbUnmountProjectResult {
            unmounted,
            kb: summary,
        })
    }

    /// `kb.reindex` — triggers incremental or full index rebuild on `<profileDir>/kb/<kb-id>/index.sqlite`.
    pub async fn reindex_kb(
        &self,
        params: KbReindexParams,
    ) -> Result<KbReindexResult, KbManagerError> {
        let (record, managed) = self.resolve_managed(&params.kb_id).await?;
        let engine_arc = Arc::clone(&managed.engine);
        let kb_id = params.kb_id.clone();
        let full_rebuild = params.full_rebuild;
        let started = Instant::now();

        let (indexed_notes, indexed_assets, total_notes) = tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let report = guard.reindex_all(full_rebuild)?;
            let total = guard.index().note_count()?;
            Ok::<_, EngineError>((
                report.indexed_notes as u64,
                report.indexed_assets as u64,
                total,
            ))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB reindex join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        let duration_ms = started.elapsed().as_millis() as u64;
        let summary = self.build_summary(&record).await?;
        self.emit_event(HostEvent::KbChanged {
            kb_id: kb_id.clone(),
            kind: KbChangeKind::ReindexCompleted,
            kb: Some(summary),
            indexed_notes: Some(total_notes),
            total_notes: Some(total_notes),
        });

        Ok(KbReindexResult {
            kb_id,
            indexed_notes: if indexed_notes > 0 {
                indexed_notes
            } else {
                total_notes
            },
            indexed_assets,
            duration_ms,
        })
    }

    // -----------------------------------------------------------------------
    // Shared Discovery, Tree & Note CRUD
    // -----------------------------------------------------------------------

    /// `kb.list` — lists registered KBs (optionally filtered to those visible to `project_id`),
    /// strictly applying `KbSummary::for_role(role)` so Mobile NEVER sees host `rootPath`.
    pub async fn list_kbs(
        &self,
        params: KbListParams,
        role: DeviceRole,
    ) -> Result<KbListResult, KbManagerError> {
        let records = match params.project_id.clone() {
            Some(pid) => self
                .inner
                .storage
                .list_visible_kbs_for_project(Some(pid))
                .await?
                .into_iter()
                .map(|v| v.kb)
                .collect(),
            None => self.inner.storage.list_knowledge_bases().await?,
        };

        let mut kbs = Vec::with_capacity(records.len());
        for rec in &records {
            let mut summary = self.build_summary(rec).await?;
            if params.project_id.is_some() {
                summary
                    .review_counts
                    .retain(|c| c.project_id == params.project_id);
            }
            kbs.push(summary.for_role(role));
        }

        Ok(KbListResult {
            kbs,
            supports_turn_refs: true,
        })
    }

    /// `kb.tree` — returns the hierarchical folder/note/asset tree using canonical POSIX `relPath`.
    pub async fn tree(&self, params: KbTreeParams) -> Result<KbTreeResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let engine_arc = Arc::clone(&managed.engine);
        let kb_id = params.kb_id.clone();
        let include_assets = params.include_assets.unwrap_or(true);
        let folder_prefix = params
            .folder_prefix
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_kb_rel_path)
            .transpose()?;

        let (root, total_notes) = tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tree = guard.tree()?;
            let mut wire = tree_nodes_to_wire(guard.index(), tree, include_assets);
            if let Some(ref prefix) = folder_prefix {
                wire = filter_tree_by_prefix(wire, prefix);
            }
            let total = guard.list_notes(folder_prefix.as_deref())?.len() as u64;
            Ok::<_, EngineError>((wire, total))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB tree join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        Ok(KbTreeResult {
            kb_id,
            root,
            total_notes,
        })
    }

    /// `kb.note.read` — reads a single note by `relPath` or `noteKey`, optionally narrowing `body`
    /// to an `#heading` or `^block-id` anchor.
    pub async fn read_note(
        &self,
        params: KbNoteReadParams,
    ) -> Result<KbNoteReadResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let target = match (
            params
                .rel_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            params
                .note_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            (Some(rel), _) => {
                // Host-side confinement, reserved metadata, and `.md` extension check before entering engine.
                let (clean, _) = resolve_confined_path(&managed.root_path, rel)?;
                if is_reserved_internal_rel_path(&clean) {
                    return Err(KbManagerError::Forbidden(format!(
                        "cannot read reserved metadata file `{clean}`"
                    )));
                }
                require_markdown_note_rel_path(&clean)?;
                clean
            }
            (None, Some(key)) => {
                if !key.starts_with("nt_") {
                    let rel_candidate = key.strip_prefix("path:").unwrap_or(key);
                    let (clean, _) = resolve_confined_path(&managed.root_path, rel_candidate)?;
                    if is_reserved_internal_rel_path(&clean) {
                        return Err(KbManagerError::Forbidden(format!(
                            "cannot read reserved metadata file `{clean}`"
                        )));
                    }
                    require_markdown_note_rel_path(&clean)?;
                }
                key.to_owned()
            }
            (None, None) => {
                return Err(KbManagerError::InvalidParams(
                    "either relPath or noteKey is required".to_owned(),
                ));
            }
        };

        let engine_arc = Arc::clone(&managed.engine);
        let kb_id = params.kb_id.clone();
        let anchor = params
            .anchor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let note = tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let detail = guard.read_note(&target)?;
            let mut wire = note_detail_to_wire(guard.index(), detail);
            if let Some(ref sub) = anchor {
                // One immutable version for the excerpt, identity and digest.
                // In particular rawContent must not include the other sections.
                let section = pigcode_kb::passage::excerpt(&wire.body, &wire.content_sha256, sub)?;
                wire.raw_content.clone_from(&section);
                wire.body = section;
                wire.properties.clear();
                wire.anchors.clear();
                wire.diagnostics.clear();
                wire.source = None;
            }
            Ok::<_, EngineError>(wire)
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB read_note join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        Ok(KbNoteReadResult { note })
    }

    /// `kb.note.create` — creates a new Markdown note safely within `kb_root` and emits `kb.noteChanged`.
    pub async fn create_note(
        &self,
        params: KbNoteCreateParams,
        actor: &str,
    ) -> Result<KbNoteCreateResult, KbManagerError> {
        self.create_note_owned(params, actor, actor).await
    }

    pub(crate) async fn create_note_owned(
        &self,
        params: KbNoteCreateParams,
        actor: &str,
        owner: &str,
    ) -> Result<KbNoteCreateResult, KbManagerError> {
        let receipt = params
            .receipt_id
            .as_deref()
            .map(|key| pigcode_kb::write_receipt::Receipt::for_write(owner, "create", key, &params))
            .transpose()
            .map_err(|e| map_engine_error(&params.kb_id, None, e))?;
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let (clean_rel, _) = resolve_confined_path(&managed.root_path, &params.rel_path)?;
        if is_reserved_internal_rel_path(&clean_rel) {
            return Err(KbManagerError::Forbidden(format!(
                "cannot create note inside reserved metadata directory `{clean_rel}`"
            )));
        }
        require_markdown_note_rel_path(&clean_rel)?;

        // Filename stem IS the canonical title (Spec §3.2); never inject redundant YAML `title:`.
        let _ignored_title = params.title;
        let mut props_map: Map<String, Value> =
            params.properties.unwrap_or_default().into_iter().collect();
        if !params.tags.is_empty() {
            props_map.insert(
                "tags".to_owned(),
                Value::Array(params.tags.into_iter().map(Value::String).collect()),
            );
        }
        if !params.aliases.is_empty() {
            props_map.insert(
                "aliases".to_owned(),
                Value::Array(params.aliases.into_iter().map(Value::String).collect()),
            );
        }
        if let Some(ref src) = params.source {
            props_map.insert("source".to_owned(), note_source_to_value(src));
        }

        let properties = (!props_map.is_empty()).then_some(props_map);
        let req = CreateNoteRequest {
            rel_path: clean_rel.clone(),
            content: params.body,
            note_type: params.note_type,
            properties,
            actor: actor.to_owned(),
        };

        let engine_arc = Arc::clone(&managed.engine);
        let kb_id = params.kb_id.clone();

        let (note, replayed) = tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (detail, replayed) = guard.write_once(&clean_rel, receipt, move |engine| {
                let req = apply_blank_note_defaults(engine, req)?;
                engine.create_note(req)
            })?;
            Ok::<_, EngineError>((note_detail_to_wire(guard.index(), detail), replayed))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB create_note join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        if !replayed {
            self.suppress_write_sha(&kb_id, &note.summary.rel_path, &note.content_sha256);
            self.emit_event(HostEvent::KbNoteChanged {
                kb_id,
                note_key: note.summary.note_key.clone(),
                rel_path: note.summary.rel_path.clone(),
                previous_rel_path: None,
                revision: note.summary.revision,
                kind: KbNoteChangeKind::Created,
                actor: actor.to_owned(),
                batch_group_id: None,
            });
        }
        Ok(KbNoteCreateResult { note })
    }

    /// `kb.note.update` — updates a note with strict `baseRevision` optimistic concurrency,
    /// returning `ErrorCode::Conflict` + full `KbConflictDetail` on mismatch.
    pub async fn update_note(
        &self,
        params: KbNoteUpdateParams,
        actor: &str,
    ) -> Result<KbNoteUpdateResult, KbManagerError> {
        self.update_note_owned(params, actor, actor).await
    }

    pub(crate) async fn update_note_owned(
        &self,
        mut params: KbNoteUpdateParams,
        actor: &str,
        owner: &str,
    ) -> Result<KbNoteUpdateResult, KbManagerError> {
        let reason = params.snapshot_reason.take();
        let receipt = params
            .receipt_id
            .as_deref()
            .map(|key| pigcode_kb::write_receipt::Receipt::for_write(owner, "update", key, &params))
            .transpose()
            .map_err(|e| map_engine_error(&params.kb_id, None, e))?;
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let (clean_rel, _) = resolve_confined_path(&managed.root_path, &params.rel_path)?;
        if is_reserved_internal_rel_path(&clean_rel) {
            return Err(KbManagerError::Forbidden(format!(
                "cannot update reserved metadata file `{clean_rel}`"
            )));
        }
        require_markdown_note_rel_path(&clean_rel)?;

        let mut props_patch: Option<Map<String, Value>> =
            params.properties.map(|m| m.into_iter().collect());
        if let Some(nt) = params.note_type {
            let map = props_patch.get_or_insert_with(Map::new);
            map.insert("type".to_owned(), Value::String(nt));
        }

        let expected_sha256 = params
            .expected_sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let base_rev_i64 = i64::try_from(params.base_revision).map_err(|_| {
            KbManagerError::InvalidParams("baseRevision exceeds i64 range".to_owned())
        })?;
        let reason = reason.map(snapshot_reason_from_wire);
        let actor_owned = actor.to_owned();
        let kb_id = params.kb_id.clone();
        let kb_id_bg = kb_id.clone();
        let engine_arc = Arc::clone(&managed.engine);

        let (note, snapshot_id, replayed) = tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            let prev_latest_snap = guard
                .list_history(&clean_rel, 1)
                .ok()
                .and_then(|v| v.into_iter().next())
                .map(|s| s.id);

            let req = UpdateNoteRequest {
                rel_path: clean_rel.clone(),
                base_revision: Some(base_rev_i64),
                content: params.raw_content,
                body: params.body,
                properties_patch: props_patch,
                remove_null_properties: true,
                reason,
                batch_group_id: None,
                actor: actor_owned,
            };

            let (detail, replayed) = match guard.write_once(&clean_rel, receipt, move |engine| {
                engine.update_note_if_match(req, expected_sha256.as_deref())
            }) {
                Ok(d) => d,
                Err(err) => return Err(map_engine_error(&kb_id_bg, Some(&mut guard), err)),
            };
            let new_latest_snap = guard
                .list_history(&detail.note_key, 1)
                .ok()
                .and_then(|v| v.into_iter().next())
                .map(|s| s.id);
            let created_snap = if new_latest_snap != prev_latest_snap {
                new_latest_snap.map(KbSnapshotId)
            } else {
                None
            };
            let wire = note_detail_to_wire(guard.index(), detail);
            Ok((wire, created_snap, replayed))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB update_note join error: {err}")))??;

        if !replayed {
            self.suppress_write_sha(&kb_id, &note.summary.rel_path, &note.content_sha256);
            self.emit_event(HostEvent::KbNoteChanged {
                kb_id,
                note_key: note.summary.note_key.clone(),
                rel_path: note.summary.rel_path.clone(),
                previous_rel_path: None,
                revision: note.summary.revision,
                kind: KbNoteChangeKind::Updated,
                actor: actor.to_owned(),
                batch_group_id: None,
            });
        }
        Ok(KbNoteUpdateResult { note, snapshot_id })
    }

    /// `kb.note.rename` — renames/moves a note with backlink auto-refactor and batch snapshot,
    /// broadcasting `kb.noteChanged` for both the moved note and all refactored referencing notes.
    pub async fn rename_note(
        &self,
        params: KbNoteRenameParams,
        actor: &str,
    ) -> Result<KbNoteRenameResult, KbManagerError> {
        self.rename_note_reviewed(params, actor, None).await
    }

    pub(super) async fn rename_note_reviewed(
        &self,
        params: KbNoteRenameParams,
        actor: &str,
        reviewed_paths: Option<Vec<String>>,
    ) -> Result<KbNoteRenameResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let (from_rel, _) = resolve_confined_path(&managed.root_path, &params.from_rel_path)?;
        let (to_rel, _) = resolve_confined_path(&managed.root_path, &params.to_rel_path)?;
        if is_reserved_internal_rel_path(&from_rel) || is_reserved_internal_rel_path(&to_rel) {
            return Err(KbManagerError::Forbidden(
                "cannot rename files inside reserved metadata directories".to_owned(),
            ));
        }
        require_markdown_note_rel_path(&from_rel)?;
        require_markdown_note_rel_path(&to_rel)?;

        let kb_id = params.kb_id.clone();
        let kb_id_bg = kb_id.clone();
        let actor_owned = actor.to_owned();
        let base_rev = params.base_revision;
        let update_links = params.update_links;
        let engine_arc = Arc::clone(&managed.engine);

        let (wire_note, rename_res, refactored_shas) = tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            if let Some(expected) = base_rev {
                let current = guard
                    .read_note(&from_rel)
                    .map_err(|err| map_engine_error(&kb_id_bg, None, err))?;
                if current.revision.max(0) as u64 != expected {
                    let wire_remote = note_detail_to_wire(guard.index(), current);
                    return Err(KbManagerError::Conflict {
                        message: format!(
                            "optimistic concurrency conflict on rename `{from_rel}` (expected rev {expected}, current rev {})",
                            wire_remote.summary.revision
                        ),
                        detail: Some(Box::new(KbConflictDetail {
                            kb_id: kb_id_bg.clone(),
                            note_key: wire_remote.summary.note_key.clone(),
                            rel_path: wire_remote.summary.rel_path.clone(),
                            expected_revision: expected,
                            current_revision: wire_remote.summary.revision,
                            remote_note: wire_remote,
                        })),
                    });
                }
            }

            let rename_res = guard
                .rename_note_reviewed(&from_rel,&to_rel,update_links,&actor_owned,reviewed_paths.as_deref())
                .map_err(|err| map_engine_error(&kb_id_bg, Some(&mut guard), err))?;
            sync_moved_bookmarks(&guard, [(from_rel.as_str(), to_rel.as_str())]);
            let moved_detail = guard
                .read_note(&rename_res.new_rel_path)
                .map_err(|err| map_engine_error(&kb_id_bg, None, err))?;
            let wire_note = note_detail_to_wire(guard.index(), moved_detail);

            let mut refactored_shas = Vec::with_capacity(rename_res.updated_files.len());
            for rf in &rename_res.updated_files {
                if let Ok(Some(sum)) = guard.index().get_note_summary_by_path(&rf.rel_path) {
                    refactored_shas.push((rf.rel_path.clone(), sum.content_sha256));
                }
            }
            Ok((wire_note, rename_res, refactored_shas))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB rename_note join error: {err}")))??;

        self.suppress_delete(&kb_id, &rename_res.old_rel_path);
        self.suppress_write_sha(
            &kb_id,
            &wire_note.summary.rel_path,
            &wire_note.content_sha256,
        );
        for (rf_path, rf_sha) in &refactored_shas {
            self.suppress_write_sha(&kb_id, rf_path, rf_sha);
        }

        let batch_group_id = Some(rename_res.batch_group_id.clone());
        self.emit_event(HostEvent::KbNoteChanged {
            kb_id: kb_id.clone(),
            note_key: wire_note.summary.note_key.clone(),
            rel_path: wire_note.summary.rel_path.clone(),
            previous_rel_path: Some(rename_res.old_rel_path.clone()),
            revision: wire_note.summary.revision,
            kind: KbNoteChangeKind::Renamed,
            actor: actor.to_owned(),
            batch_group_id: batch_group_id.clone(),
        });

        let mut affected_paths = Vec::with_capacity(rename_res.updated_files.len());
        for rf in rename_res.updated_files {
            affected_paths.push(rf.rel_path.clone());
            self.emit_event(HostEvent::KbNoteChanged {
                kb_id: kb_id.clone(),
                note_key: rf.note_key,
                rel_path: rf.rel_path,
                previous_rel_path: None,
                revision: rf.new_revision.max(0) as u64,
                kind: KbNoteChangeKind::Updated,
                actor: actor.to_owned(),
                batch_group_id: batch_group_id.clone(),
            });
        }

        Ok(KbNoteRenameResult {
            note: wire_note,
            updated_backlinks: rename_res.updated_link_count as u64,
            affected_paths,
            batch_group_id,
        })
    }

    /// `kb.note.delete` — soft-deletes a note to `<profileDir>/kb/<kb-id>/trash/` with a forced
    /// pre-delete snapshot and emits `kb.noteChanged`.
    pub async fn delete_note(
        &self,
        params: KbNoteDeleteParams,
        actor: &str,
    ) -> Result<KbNoteDeleteResult, KbManagerError> {
        let (record, managed) = self.resolve_managed(&params.kb_id).await?;
        let (clean_rel, _) = resolve_confined_path(&managed.root_path, &params.rel_path)?;
        if is_reserved_internal_rel_path(&clean_rel) {
            return Err(KbManagerError::Forbidden(format!(
                "cannot delete reserved metadata file `{clean_rel}`"
            )));
        }
        require_markdown_note_rel_path(&clean_rel)?;

        let base_rev = params
            .base_revision
            .map(i64::try_from)
            .transpose()
            .map_err(|_| {
                KbManagerError::InvalidParams("baseRevision exceeds i64 range".to_owned())
            })?;
        let retention_days = record.trash_retention_days;
        let actor_owned = actor.to_owned();
        let kb_id = params.kb_id.clone();
        let kb_id_bg = kb_id.clone();
        let engine_arc = Arc::clone(&managed.engine);

        let (trash_item, note_key, prev_rev, snapshot_id) =
            tokio::task::spawn_blocking(move || {
                let mut guard = engine_arc
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let existing = guard
                    .read_note(&clean_rel)
                    .map_err(|err| map_engine_error(&kb_id_bg, None, err))?;
                let note_key = existing.note_key.clone();
                let prev_rev = existing.revision.max(0) as u64;

                let trash_item = guard
                    .delete_note(&clean_rel, base_rev, &actor_owned, retention_days)
                    .map_err(|err| map_engine_error(&kb_id_bg, Some(&mut guard), err))?;
                let snap_id = guard
                    .list_history(&note_key, 1)
                    .ok()
                    .and_then(|v| v.into_iter().next())
                    .map(|s| KbSnapshotId(s.id));

                Ok::<_, KbManagerError>((
                    trash_item_to_wire(trash_item),
                    note_key,
                    prev_rev,
                    snap_id,
                ))
            })
            .await
            .map_err(|err| {
                KbManagerError::Internal(format!("KB delete_note join error: {err}"))
            })??;

        self.suppress_delete(&kb_id, &trash_item.original_path);
        self.emit_event(HostEvent::KbNoteChanged {
            kb_id,
            note_key,
            rel_path: trash_item.original_path.clone(),
            previous_rel_path: None,
            revision: prev_rev,
            kind: KbNoteChangeKind::Deleted,
            actor: actor.to_owned(),
            batch_group_id: None,
        });

        Ok(KbNoteDeleteResult {
            deleted: true,
            trash_item,
            snapshot_id,
        })
    }

    /// `kb.note.restore` — restores a soft-deleted note from trash back into `kb_root`.
    pub async fn restore_note(
        &self,
        params: KbNoteRestoreParams,
        actor: &str,
    ) -> Result<KbNoteRestoreResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let override_rel = params
            .target_rel_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|rel| resolve_confined_path(&managed.root_path, rel).map(|(c, _)| c))
            .transpose()?;
        if let Some(ref rel) = override_rel
            && is_reserved_internal_rel_path(rel)
        {
            return Err(KbManagerError::Forbidden(format!(
                "cannot restore into reserved metadata directory `{rel}`"
            )));
        }

        let kb_id = params.kb_id.clone();
        let kb_id_bg = kb_id.clone();
        if let Some(rel) = &override_rel {
            require_markdown_note_rel_path(rel)?;
        }
        let trash_id = params.trash_id.0.clone();
        let engine_arc = Arc::clone(&managed.engine);

        let note = tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let detail = guard
                .restore_trash(&trash_id, override_rel.as_deref())
                .map_err(|err| map_engine_error(&kb_id_bg, None, err))?;
            Ok::<_, KbManagerError>(note_detail_to_wire(guard.index(), detail))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB restore_note join error: {err}")))??;

        let rel_path = note.summary.rel_path.clone();
        self.suppress_write_sha(&kb_id, &rel_path, &note.content_sha256);
        self.emit_event(HostEvent::KbNoteChanged {
            kb_id,
            note_key: note.summary.note_key.clone(),
            rel_path: rel_path.clone(),
            previous_rel_path: None,
            revision: note.summary.revision,
            kind: KbNoteChangeKind::Restored,
            actor: actor.to_owned(),
            batch_group_id: None,
        });

        Ok(KbNoteRestoreResult {
            restored: true,
            rel_path,
            note: Some(note),
        })
    }

    // -----------------------------------------------------------------------
    // Trash & History / Diff / Rollback
    // -----------------------------------------------------------------------

    pub async fn list_trash(
        &self,
        params: KbTrashListParams,
    ) -> Result<KbTrashListResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let kb_id = params.kb_id.clone();
        let engine_arc = Arc::clone(&managed.engine);

        let items = tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let raw = guard.list_trash()?;
            Ok::<_, EngineError>(raw.into_iter().map(trash_item_to_wire).collect())
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB list_trash join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        Ok(KbTrashListResult { kb_id, items })
    }

    pub async fn purge_trash(
        &self,
        params: KbTrashPurgeParams,
    ) -> Result<KbTrashPurgeResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let kb_id = params.kb_id.clone();
        let trash_id = params.trash_id.map(|t| t.0);
        let expired_only = params.purge_expired_only;
        let engine_arc = Arc::clone(&managed.engine);

        let purged = tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.purge_trash(trash_id.as_deref(), expired_only, None)
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB purge_trash join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        Ok(KbTrashPurgeResult {
            purged_count: purged as u64,
        })
    }

    pub async fn list_history(
        &self,
        params: KbHistoryListParams,
    ) -> Result<KbHistoryListResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let kb_id = params.kb_id.clone();
        let limit = params.limit.unwrap_or(50).clamp(1, MAX_KB_QUERY_LIMIT) as usize;
        if let Some(ref rel) = params.rel_path {
            let _ = normalize_kb_rel_path(rel)?;
        }
        let engine_arc = Arc::clone(&managed.engine);

        let snapshots = tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let raw = if let Some(ref bg) = params.batch_group_id {
                guard.list_batch_history(bg)?
            } else if let Some(ref key) = params.note_key {
                guard.list_history(key, limit)?
            } else if let Some(ref rel) = params.rel_path {
                guard.list_history(rel, limit)?
            } else {
                return Err(EngineError::InvalidQuery(
                    "kb.history.list requires noteKey, relPath, or batchGroupId".to_owned(),
                ));
            };
            Ok::<_, EngineError>(
                raw.into_iter()
                    .take(limit)
                    .map(snapshot_summary_to_wire)
                    .collect(),
            )
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB list_history join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        Ok(KbHistoryListResult { kb_id, snapshots })
    }

    pub async fn diff_history(
        &self,
        params: KbHistoryDiffParams,
    ) -> Result<KbHistoryDiffResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let kb_id = params.kb_id.clone();
        let snapshot_id = params.snapshot_id.0.clone();
        let against = params.against_snapshot_id.as_ref().map(|s| s.0.clone());
        let engine_arc = Arc::clone(&managed.engine);

        let (snapshot, unified_diff, snapshot_content) = tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let diff = guard.diff_snapshot(&snapshot_id, against.as_deref())?;
            let store = SnapshotStore::new(guard.data_dir());
            let (summary, content) = store.read_content(guard.index(), &snapshot_id)?;
            Ok::<_, EngineError>((
                snapshot_summary_to_wire(summary),
                diff.unified_diff,
                content,
            ))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB diff_history join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        Ok(KbHistoryDiffResult {
            snapshot,
            against_snapshot_id: params.against_snapshot_id,
            unified_diff,
            snapshot_content,
        })
    }

    pub async fn restore_history(
        &self,
        params: KbHistoryRestoreParams,
        actor: &str,
    ) -> Result<KbHistoryRestoreResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let kb_id = params.kb_id.clone();
        let batch_group_id_for_event = params.batch_group_id.clone();
        let actor_owned = actor.to_owned();
        let engine_arc = Arc::clone(&managed.engine);

        enum RestoreOutcome {
            Single(Box<KbNoteDetail>, Option<String>),
            Batch(ExtendedBatchRollback),
        }

        let outcome = tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(ref bg) = params.batch_group_id {
                let res = rollback_batch_on_engine(&mut guard, bg, &actor_owned)?;
                sync_moved_bookmarks(
                    &guard,
                    res.reversed_moves
                        .iter()
                        .map(|(from, to)| (from.as_str(), to.as_str())),
                );
                Ok::<_, EngineError>(RestoreOutcome::Batch(res))
            } else if let Some(ref snap_id) = params.snapshot_id {
                let (detail, previous) =
                    guard.restore_snapshot_with_move(&snap_id.0, &actor_owned)?;
                if let Some(from) = previous.as_deref() {
                    sync_moved_bookmarks(&guard, [(from, detail.rel_path.as_str())]);
                }
                Ok(RestoreOutcome::Single(
                    Box::new(note_detail_to_wire(guard.index(), detail)),
                    previous,
                ))
            } else {
                Err(EngineError::InvalidQuery(
                    "kb.history.restore requires snapshotId or batchGroupId".to_owned(),
                ))
            }
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB restore_history join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        match outcome {
            RestoreOutcome::Single(note, previous_rel_path) => {
                if let Some(from) = &previous_rel_path {
                    self.suppress_delete(&kb_id, from);
                }
                self.suppress_write_sha(&kb_id, &note.summary.rel_path, &note.content_sha256);
                self.emit_event(HostEvent::KbNoteChanged {
                    kb_id,
                    note_key: note.summary.note_key.clone(),
                    rel_path: note.summary.rel_path.clone(),
                    previous_rel_path,
                    revision: note.summary.revision,
                    kind: KbNoteChangeKind::Restored,
                    actor: actor.to_owned(),
                    batch_group_id: None,
                });
                Ok(KbHistoryRestoreResult {
                    restored_count: 1,
                    restored_paths: vec![note.summary.rel_path],
                    backup_batch_group_id: None,
                })
            }
            RestoreOutcome::Batch(res) => {
                for removed in &res.removed_moved_paths {
                    self.suppress_delete(&kb_id, removed);
                }
                let mut paths = Vec::with_capacity(
                    res.restored_notes.len()
                        + res.removed_created_notes.len()
                        + res.restored_schemas.len(),
                );
                for (note_key, rel_path, revision, sha) in res.restored_notes {
                    if !sha.is_empty() {
                        self.suppress_write_sha(&kb_id, &rel_path, &sha);
                    }
                    paths.push(rel_path.clone());
                    let previous_rel_path = res
                        .reversed_moves
                        .iter()
                        .find(|(_, to)| to == &rel_path)
                        .map(|(from, _)| from.clone());
                    self.emit_event(HostEvent::KbNoteChanged {
                        kb_id: kb_id.clone(),
                        note_key,
                        rel_path,
                        previous_rel_path,
                        revision,
                        kind: KbNoteChangeKind::Restored,
                        actor: actor.to_owned(),
                        batch_group_id: batch_group_id_for_event.clone(),
                    });
                }
                for (note_key, rel_path, revision) in res.removed_created_notes {
                    self.suppress_delete(&kb_id, &rel_path);
                    paths.push(rel_path.clone());
                    self.emit_event(HostEvent::KbNoteChanged {
                        kb_id: kb_id.clone(),
                        note_key,
                        rel_path,
                        previous_rel_path: None,
                        revision,
                        kind: KbNoteChangeKind::Deleted,
                        actor: actor.to_owned(),
                        batch_group_id: batch_group_id_for_event.clone(),
                    });
                }
                for schema_rec in res.restored_schemas {
                    if let Some(ref bytes) = schema_rec.restored_bytes {
                        self.suppress_write_bytes(&kb_id, &schema_rec.rel_path, bytes);
                    } else {
                        self.suppress_delete(&kb_id, &schema_rec.rel_path);
                    }
                    paths.push(schema_rec.rel_path);
                    self.emit_event(HostEvent::KbSchemaChanged {
                        kb_id: kb_id.clone(),
                        kind: schema_rec.kind,
                        slug: Some(schema_rec.slug),
                        removed: schema_rec.removed,
                    });
                }
                Ok(KbHistoryRestoreResult {
                    restored_count: paths.len() as u64,
                    restored_paths: paths,
                    backup_batch_group_id: res.backup_batch_group_id,
                })
            }
        }
    }

    // -----------------------------------------------------------------------
    // Search, Links & Knowledge Graph
    // -----------------------------------------------------------------------

    /// `kb.search` — searches one, multiple, or all registered KBs with FTS5 hybrid scoring,
    /// metadata/AST filters, and optional 1–2 hop graph proximity boost.
    pub async fn search(&self, params: KbSearchParams) -> Result<KbSearchResult, KbManagerError> {
        let mut target_ids: Vec<KbId> = Vec::new();
        if let Some(single) = params.kb_id {
            target_ids.push(single);
        }
        for id in params.kb_ids {
            if !target_ids.contains(&id) {
                target_ids.push(id);
            }
        }
        if target_ids.is_empty() {
            target_ids = self
                .inner
                .storage
                .list_knowledge_bases()
                .await?
                .into_iter()
                .map(|r| KbId(r.id))
                .collect();
        }
        self.search_in_kbs(&target_ids, &params.query).await
    }

    /// Executes structured hybrid search strictly scoped to `kb_ids`.
    pub async fn search_in_kbs(
        &self,
        kb_ids: &[KbId],
        query: &KbSearchQuery,
    ) -> Result<KbSearchResult, KbManagerError> {
        let visible;
        let kb_ids = if let Some(scope) = query.mention_scope.as_ref() {
            if scope.host_id != self.inner.host_id {
                return Err(KbManagerError::Forbidden("引用目标不属于此主机。".into()));
            }
            visible = self
                .inner
                .storage
                .list_visible_kbs_for_project(scope.project_id.clone())
                .await?
                .into_iter()
                .map(|v| KbId(v.kb.id))
                .filter(|id| kb_ids.contains(id))
                .collect::<Vec<_>>();
            visible.as_slice()
        } else {
            kb_ids
        };
        if let Some(ref fp) = query.folder_prefix
            && !fp.trim().is_empty()
        {
            let _ = normalize_kb_rel_path(fp.trim().trim_end_matches('/'))?;
        }
        let offset = parse_offset_cursor(query.cursor.as_deref())?;
        let limit = query
            .limit
            .unwrap_or(KB_DEFAULT_SEARCH_LIMIT)
            .clamp(1, MAX_KB_QUERY_LIMIT) as usize;

        // Count all matches but only hydrate summaries that can land on this
        // page. For a cross-library merge we need each library's top offset+limit.
        let local_offset = if kb_ids.len() == 1 { offset } else { 0 };
        let local_limit = if kb_ids.len() == 1 {
            limit
        } else {
            offset.saturating_add(limit)
        };
        let mut total_count = 0u64;
        let mut all_hits = Vec::new();
        let mut seen = HashSet::new();
        for kb_id in kb_ids {
            if !seen.insert(kb_id) {
                continue;
            }
            let (_, managed) = self.resolve_managed(kb_id).await?;
            let engine_arc = Arc::clone(&managed.engine);
            let kb_id_clone = kb_id.clone();
            let q = query.clone();

            let (count, kb_hits) = tokio::task::spawn_blocking(move || {
                let guard = engine_arc
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                run_single_kb_search(&guard, &kb_id_clone, &q, local_offset, local_limit)
            })
            .await
            .map_err(|err| KbManagerError::Internal(format!("KB search join error: {err}")))?
            .map_err(|err| map_engine_error(kb_id, None, err))?;

            total_count += count as u64;
            all_hits.extend(kb_hits);
        }

        if let Some(scope) = &query.mention_scope {
            let latest = self
                .inner
                .storage
                .list_visible_kbs_for_project(scope.project_id.clone())
                .await?;
            if kb_ids
                .iter()
                .any(|id| !latest.iter().any(|v| v.kb.id == id.0))
            {
                return Err(KbManagerError::Forbidden(
                    "项目挂载已变化，请重新搜索。".into(),
                ));
            }
        }
        all_hits.sort_by(|a, b| {
            a.via_graph()
                .cmp(&b.via_graph())
                .then_with(|| b.score.total_cmp(&a.score))
                .then_with(|| b.note.updated_at.cmp(&a.note.updated_at))
                .then_with(|| a.note.rel_path.cmp(&b.note.rel_path))
                .then_with(|| a.kb_id.cmp(&b.kb_id))
        });

        let paged: Vec<KbSearchHit> = all_hits
            .into_iter()
            .skip(offset - local_offset)
            .take(limit)
            .collect();
        let next_offset = offset.saturating_add(paged.len());
        let next_cursor =
            ((next_offset as u64) < total_count).then(|| format!("off:{next_offset}"));

        Ok(KbSearchResult {
            hits: paged,
            total_count,
            next_cursor,
        })
    }

    pub async fn backlinks(
        &self,
        params: KbLinksBacklinksParams,
    ) -> Result<KbLinksBacklinksResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let target = resolve_note_target(
            &managed.root_path,
            params.rel_path.as_deref(),
            params.note_key.as_deref(),
        )?;
        let kb_id = params.kb_id.clone();
        let engine_arc = Arc::clone(&managed.engine);

        let (note_key, backlinks) = tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let note_key = guard.resolve_note_key(&target)?;
            let items = guard.backlinks(&note_key)?;
            Ok::<_, EngineError>((note_key, items.into_iter().map(backlink_to_wire).collect()))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB backlinks join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        Ok(KbLinksBacklinksResult {
            kb_id,
            note_key,
            backlinks,
        })
    }

    pub async fn outlinks(
        &self,
        params: KbLinksOutlinksParams,
    ) -> Result<KbLinksOutlinksResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let target = resolve_note_target(
            &managed.root_path,
            params.rel_path.as_deref(),
            params.note_key.as_deref(),
        )?;
        let kb_id = params.kb_id.clone();
        let engine_arc = Arc::clone(&managed.engine);

        let (note_key, outlinks) = tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let note_key = guard.resolve_note_key(&target)?;
            let items = guard.outlinks(&note_key)?;
            Ok::<_, EngineError>((note_key, items.into_iter().map(outlink_to_wire).collect()))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB outlinks join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        Ok(KbLinksOutlinksResult {
            kb_id,
            note_key,
            outlinks,
        })
    }

    pub async fn local_graph(
        &self,
        params: KbGraphLocalParams,
    ) -> Result<KbGraphResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let target = resolve_note_target(
            &managed.root_path,
            params.rel_path.as_deref(),
            params.note_key.as_deref(),
        )?;
        let kb_id = params.kb_id.clone();
        let kb_id_bg = kb_id.clone();
        let depth = params.depth.unwrap_or(1).clamp(1, 4);
        let include_ghosts = params.include_ghosts.unwrap_or(true);
        let max_nodes = params.max_nodes;
        let engine_arc = Arc::clone(&managed.engine);

        tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let raw = guard.local_graph(&target, depth, include_ghosts)?;
            Ok::<_, EngineError>(graph_result_to_wire(kb_id_bg, raw, max_nodes, &[]))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB local_graph join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))
    }

    pub async fn global_graph(
        &self,
        params: KbGraphGlobalParams,
    ) -> Result<KbGraphResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        if let Some(ref fp) = params.folder_prefix
            && !fp.trim().is_empty()
        {
            let _ = normalize_kb_rel_path(fp.trim().trim_end_matches('/'))?;
        }
        let kb_id = params.kb_id.clone();
        let kb_id_bg = kb_id.clone();
        let include_ghosts = params.include_ghosts.unwrap_or(true);
        let folder_prefix = params.folder_prefix;
        let first_tag = params.tags.first().cloned();
        let extra_tags = params.tags;
        let note_types = params.note_types;
        let max_nodes = params.max_nodes;
        let engine_arc = Arc::clone(&managed.engine);

        tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut raw = guard.global_graph(
                include_ghosts,
                folder_prefix.as_deref(),
                first_tag.as_deref(),
            )?;
            if extra_tags.len() > 1 {
                raw.nodes.retain(|n| {
                    n.is_ghost
                        || extra_tags.iter().all(|req| {
                            let clean = req.trim().trim_start_matches('#');
                            n.tags.iter().any(|t| t == clean)
                        })
                });
            }
            Ok::<_, EngineError>(graph_result_to_wire(kb_id_bg, raw, max_nodes, &note_types))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB global_graph join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))
    }

    // -----------------------------------------------------------------------
    // Note Types & Declarative Data Views
    // -----------------------------------------------------------------------

    pub async fn list_types(
        &self,
        params: KbTypeListParams,
    ) -> Result<KbTypeListResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let kb_id = params.kb_id.clone();
        let engine_arc = Arc::clone(&managed.engine);

        let types = tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let raw = guard.list_types()?;
            Ok::<_, EngineError>(raw.iter().map(note_type_to_wire).collect())
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB list_types join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        Ok(KbTypeListResult { kb_id, types })
    }

    pub async fn upsert_type(
        &self,
        params: KbTypeUpsertParams,
    ) -> Result<KbTypeUpsertResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let kb_id = params.kb_id.clone();
        let schema = note_type_from_wire(&params.note_type);
        let slug = schema.slug.clone();
        let rel_path = format!(".pigcode-kb/types/{slug}.json");
        let schema_bytes = serialize_meta_json(&schema);
        self.suppress_write_bytes(&kb_id, &rel_path, &schema_bytes);

        let engine_arc = Arc::clone(&managed.engine);
        let manifest_path = managed.root_path.join(".pigcode-kb/manifest.json");
        let suppressor = self.inner.watcher.as_ref().map(KbFsWatcher::suppressor);
        let kb_id_for_block = kb_id.0.clone();
        let stored = tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !manifest_path.is_file()
                && let Some(ref supp) = suppressor
                && let Ok(lazy_manifest) = guard.manifest()
            {
                supp.record_write_bytes(
                    &kb_id_for_block,
                    ".pigcode-kb/manifest.json",
                    &serialize_meta_json(&lazy_manifest),
                );
            }
            guard.upsert_type(&schema)?;
            Ok::<_, EngineError>(note_type_to_wire(&schema))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB upsert_type join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        self.emit_event(HostEvent::KbSchemaChanged {
            kb_id: kb_id.clone(),
            kind: KbSchemaChangeKind::NoteType,
            slug: Some(slug),
            removed: false,
        });

        Ok(KbTypeUpsertResult {
            kb_id,
            note_type: stored,
        })
    }

    pub async fn delete_type(
        &self,
        params: KbTypeDeleteParams,
    ) -> Result<KbTypeDeleteResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let kb_id = params.kb_id.clone();
        let slug = params.slug.clone();
        let rel_path = format!(".pigcode-kb/types/{slug}.json");
        if managed.root_path.join(&rel_path).is_file() {
            self.suppress_delete(&kb_id, &rel_path);
        }
        let engine_arc = Arc::clone(&managed.engine);

        let deleted = tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.delete_type(&slug)
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB delete_type join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        if deleted {
            self.suppress_delete(&kb_id, &rel_path);
            self.emit_event(HostEvent::KbSchemaChanged {
                kb_id,
                kind: KbSchemaChangeKind::NoteType,
                slug: Some(params.slug.clone()),
                removed: true,
            });
        }

        Ok(KbTypeDeleteResult {
            deleted,
            slug: params.slug,
        })
    }

    pub async fn list_views(
        &self,
        params: KbViewListParams,
    ) -> Result<KbViewListResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let kb_id = params.kb_id.clone();
        let engine_arc = Arc::clone(&managed.engine);

        let views = tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let raw = guard.list_views()?;
            Ok::<_, EngineError>(raw.iter().map(data_view_to_wire).collect())
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB list_views join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        Ok(KbViewListResult { kb_id, views })
    }

    pub async fn query_view(
        &self,
        params: KbViewQueryParams,
    ) -> Result<KbViewQueryResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let kb_id = params.kb_id.clone();
        let offset = parse_offset_cursor(params.cursor.as_deref())?;
        let limit = params
            .limit
            .unwrap_or(KB_DEFAULT_VIEW_PAGE_SIZE)
            .clamp(1, MAX_KB_QUERY_LIMIT) as usize;
        let opts = ViewQueryOptions {
            offset,
            limit,
            now_override: None,
        };
        let engine_arc = Arc::clone(&managed.engine);

        tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (wire_view, raw_res) = if let Some(ref inline) = params.inline_view {
                let def = data_view_from_wire(inline);
                let res = guard.query_ad_hoc_view(&def, &opts)?;
                (Some(inline.clone()), res)
            } else if let Some(ref slug) = params.slug {
                let saved = guard
                    .list_views()?
                    .into_iter()
                    .find(|v| v.slug == *slug)
                    .ok_or_else(|| EngineError::NotFound(format!("data view '{slug}'")))?;
                let res = guard.query_ad_hoc_view(&saved, &opts)?;
                (Some(data_view_to_wire(&saved)), res)
            } else {
                return Err(EngineError::InvalidQuery(
                    "kb.view.query requires slug or inlineView".to_owned(),
                ));
            };

            let next_off = offset.saturating_add(raw_res.rows.len());
            let next_cursor = (next_off < raw_res.total_count).then(|| format!("off:{next_off}"));
            Ok::<_, EngineError>(view_query_result_to_wire(
                guard.index(),
                wire_view,
                raw_res,
                next_cursor,
            ))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB query_view join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))
    }

    pub async fn upsert_view(
        &self,
        params: KbViewUpsertParams,
    ) -> Result<KbViewUpsertResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let kb_id = params.kb_id.clone();
        let def = data_view_from_wire(&params.view);
        let slug = def.slug.clone();
        let rel_path = format!(".pigcode-kb/views/{slug}.json");
        let view_bytes = serialize_meta_json(&def);
        let expected = params.expected_view;
        let create_only = params.create_only.unwrap_or(false);
        let kb_for_error = kb_id.clone();

        let engine_arc = Arc::clone(&managed.engine);
        let manifest_path = managed.root_path.join(".pigcode-kb/manifest.json");
        let suppressor = self.inner.watcher.as_ref().map(KbFsWatcher::suppressor);
        let kb_id_for_block = kb_id.0.clone();
        let stored = tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let convert = |err| map_engine_error(&kb_for_error, None, err);
            // Check inside the same engine lock as the write. Both mobile and
            // desktop clients can have the same view open for a long time.
            if create_only || expected.is_some() {
                let current = pigcode_kb::MetaStore::read_view(guard.kb_root(), &def.slug)
                    .map_err(convert)?;
                if create_only && current.is_some() {
                    return Err(KbManagerError::Conflict {
                        message: "同名视图已存在，请换一个名称".into(),
                        detail: None,
                    });
                }
                if let Some(original) = expected
                    && current.as_ref().map(data_view_to_wire).as_ref() != Some(original.as_ref())
                {
                    return Err(KbManagerError::Conflict {
                        message: "视图已被修改或删除，请重新打开后再保存".into(),
                        detail: None,
                    });
                }
            }
            if let Some(ref supp) = suppressor {
                supp.record_write_bytes(&kb_id_for_block, &rel_path, &view_bytes);
            }
            if !manifest_path.is_file()
                && let Some(ref supp) = suppressor
                && let Ok(lazy_manifest) = guard.manifest()
            {
                supp.record_write_bytes(
                    &kb_id_for_block,
                    ".pigcode-kb/manifest.json",
                    &serialize_meta_json(&lazy_manifest),
                );
            }
            guard.upsert_view(&def).map_err(convert)?;
            Ok::<_, KbManagerError>(data_view_to_wire(&def))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB upsert_view join error: {err}")))??;

        self.emit_event(HostEvent::KbSchemaChanged {
            kb_id: kb_id.clone(),
            kind: KbSchemaChangeKind::DataView,
            slug: Some(slug),
            removed: false,
        });

        Ok(KbViewUpsertResult {
            kb_id,
            view: stored,
        })
    }

    pub async fn delete_view(
        &self,
        params: KbViewDeleteParams,
    ) -> Result<KbViewDeleteResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let kb_id = params.kb_id.clone();
        let slug = params.slug.clone();
        let rel_path = format!(".pigcode-kb/views/{slug}.json");
        if managed.root_path.join(&rel_path).is_file() {
            self.suppress_delete(&kb_id, &rel_path);
        }
        let engine_arc = Arc::clone(&managed.engine);

        let deleted = tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.delete_view(&slug)
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB delete_view join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        if deleted {
            self.suppress_delete(&kb_id, &rel_path);
            self.emit_event(HostEvent::KbSchemaChanged {
                kb_id,
                kind: KbSchemaChangeKind::DataView,
                slug: Some(params.slug.clone()),
                removed: true,
            });
        }

        Ok(KbViewDeleteResult {
            deleted,
            slug: params.slug,
        })
    }

    // -----------------------------------------------------------------------
    // Templates, Daily Notes & Host-Private Bookmarks
    // -----------------------------------------------------------------------

    pub async fn list_templates(
        &self,
        params: KbTemplateListParams,
    ) -> Result<KbTemplateListResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let kb_id = params.kb_id.clone();
        let engine_arc = Arc::clone(&managed.engine);

        let templates = tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let raw = guard.list_templates()?;
            Ok::<_, EngineError>(raw.iter().map(template_def_to_wire).collect())
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB list_templates join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        Ok(KbTemplateListResult { kb_id, templates })
    }

    pub async fn apply_template(
        &self,
        params: KbTemplateApplyParams,
        actor: &str,
    ) -> Result<KbTemplateApplyResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let (clean_rel, _) = resolve_confined_path(&managed.root_path, &params.target_rel_path)?;
        if is_reserved_internal_rel_path(&clean_rel) {
            return Err(KbManagerError::Forbidden(format!(
                "cannot create note inside reserved metadata directory `{clean_rel}`"
            )));
        }

        let kb_id = params.kb_id.clone();
        let create_note = params.create_note.unwrap_or(true);
        if create_note {
            require_markdown_note_rel_path(&clean_rel)?;
        }
        let custom_vars = params.variables.unwrap_or_default();
        let vars = TemplateVars {
            title: params
                .title
                .clone()
                .or_else(|| custom_vars.get("title").cloned()),
            project: custom_vars.get("project").cloned(),
            date: None,
            time: custom_vars.get("time").cloned(),
        };
        let slug = params.slug.clone();
        let actor_owned = actor.to_owned();
        let engine_arc = Arc::clone(&managed.engine);

        let (rendered, note_opt) = tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tpl = guard
                .read_template(&slug)?
                .ok_or_else(|| EngineError::NotFound(format!("template '{slug}'")))?;
            let mut rendered = render_template(&tpl.content, &vars);
            for (k, v) in &custom_vars {
                rendered = rendered.replace(&format!("{{{{{k}}}}}"), v);
            }
            if create_note {
                let detail = guard.create_note(CreateNoteRequest {
                    rel_path: clean_rel.clone(),
                    content: rendered.clone(),
                    note_type: None,
                    properties: None,
                    actor: actor_owned,
                })?;
                let wire = note_detail_to_wire(guard.index(), detail);
                Ok::<_, EngineError>((rendered, Some(wire)))
            } else {
                Ok((rendered, None))
            }
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB apply_template join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        if let Some(ref note) = note_opt {
            self.suppress_write_sha(&kb_id, &note.summary.rel_path, &note.content_sha256);
            self.emit_event(HostEvent::KbNoteChanged {
                kb_id,
                note_key: note.summary.note_key.clone(),
                rel_path: note.summary.rel_path.clone(),
                previous_rel_path: None,
                revision: note.summary.revision,
                kind: KbNoteChangeKind::Created,
                actor: actor.to_owned(),
                batch_group_id: None,
            });
        }

        let rel_path = note_opt
            .as_ref()
            .map_or(params.target_rel_path, |n| n.summary.rel_path.clone());

        Ok(KbTemplateApplyResult {
            rel_path,
            rendered_content: rendered,
            note: note_opt,
        })
    }

    pub async fn open_daily(
        &self,
        params: KbDailyOpenParams,
        actor: &str,
    ) -> Result<KbDailyOpenResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let parsed_date = match params
            .date
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => Some(NaiveDate::parse_from_str(raw, "%Y-%m-%d").map_err(|err| {
                KbManagerError::InvalidParams(format!(
                    "invalid daily date `{raw}` (expected YYYY-MM-DD): {err}"
                ))
            })?),
            None => None,
        };
        let create_if_missing = params.create_if_missing.unwrap_or(true);
        let kb_id = params.kb_id.clone();
        let actor_owned = actor.to_owned();
        let engine_arc = Arc::clone(&managed.engine);

        let (created, note) = tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !create_if_missing {
                let manifest = guard.manifest()?;
                let target_date = parsed_date.unwrap_or_else(|| chrono::Local::now().date_naive());
                let vars = TemplateVars {
                    title: Some(target_date.format("%Y-%m-%d").to_string()),
                    project: None,
                    date: Some(target_date),
                    time: None,
                };
                let pattern_rel = render_template(&manifest.daily_notes.filename_pattern, &vars);
                let dir = manifest.daily_notes.dir.trim().trim_matches('/');
                let rel_path = if dir.is_empty() {
                    pattern_rel
                } else {
                    format!("{dir}/{pattern_rel}")
                };
                let detail = guard.read_note(&rel_path)?;
                return Ok::<_, EngineError>((false, note_detail_to_wire(guard.index(), detail)));
            }
            let daily = guard.open_daily_note(parsed_date, None, &actor_owned)?;
            Ok((
                daily.created,
                note_detail_to_wire(guard.index(), daily.note),
            ))
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB open_daily join error: {err}")))?
        .map_err(|err| map_engine_error(&kb_id, None, err))?;

        if created {
            self.suppress_write_sha(&kb_id, &note.summary.rel_path, &note.content_sha256);
            self.emit_event(HostEvent::KbNoteChanged {
                kb_id,
                note_key: note.summary.note_key.clone(),
                rel_path: note.summary.rel_path.clone(),
                previous_rel_path: None,
                revision: note.summary.revision,
                kind: KbNoteChangeKind::Created,
                actor: actor.to_owned(),
                batch_group_id: None,
            });
        }

        Ok(KbDailyOpenResult { created, note })
    }

    pub async fn list_bookmarks(
        &self,
        params: KbBookmarksListParams,
    ) -> Result<KbBookmarksListResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let items = tokio::task::spawn_blocking(move || {
            let guard = managed
                .engine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            load_bookmarks(guard.data_dir())
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("bookmarks load join error: {err}")))??;
        Ok(KbBookmarksListResult {
            kb_id: params.kb_id,
            items,
        })
    }

    pub async fn set_bookmarks(
        &self,
        params: KbBookmarksSetParams,
    ) -> Result<KbBookmarksSetResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let incoming = params.items;
        let changed = params.changed_note;
        let saved = tokio::task::spawn_blocking(move || {
            let guard = managed
                .engine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(path) = changed {
                super::bookmarks::update_note_bookmark(guard.data_dir(), &path, &incoming)
            } else {
                save_bookmarks(guard.data_dir(), &incoming)
            }
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("bookmarks save join error: {err}")))??;
        self.emit_event(HostEvent::KbChanged {
            kb_id: params.kb_id.clone(),
            kind: KbChangeKind::Updated,
            kb: None,
            indexed_notes: None,
            total_notes: None,
        });
        Ok(KbBookmarksSetResult {
            kb_id: params.kb_id,
            items: saved,
        })
    }

    // -----------------------------------------------------------------------
    // 64 KiB Noise-Safe Chunked Assets
    // -----------------------------------------------------------------------

    pub async fn upload_asset_chunk(
        &self,
        params: KbAssetUploadChunkParams,
    ) -> Result<KbAssetUploadChunkResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let engine_arc = Arc::clone(&managed.engine);
        let assets_store = Arc::clone(&self.inner.assets);
        let kb_id = params.kb_id.clone();
        let kb_id_str = kb_id.0.clone();
        let kb_root = managed.root_path.clone();
        let kb_data_dir = managed.data_dir.clone();

        // Execute manifest read, sync upload mutex, base64 decode, SHA-256 verification, atomic
        // disk commit, and incremental asset reindexing off the Tokio worker threads.
        let result = tokio::task::spawn_blocking(
            move || -> Result<KbAssetUploadChunkResult, KbManagerError> {
                let assets_dir = {
                    let guard = engine_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard
                        .manifest()
                        .map(|m| m.assets.dir)
                        .unwrap_or_else(|_| "assets".to_owned())
                };

                let res = assets_store.upload_chunk(AssetUploadChunkInput {
                    kb_id: kb_id_str,
                    kb_root,
                    kb_data_dir,
                    assets_dir,
                    upload_id: params.upload_id,
                    file_name: params.file_name,
                    mime_type: params.mime_type,
                    total_bytes: params.total_bytes,
                    offset: params.offset,
                    data_base64: params.data_base64,
                    sha256: params.sha256,
                    is_final: params.is_final,
                })?;

                if let Some(ref asset) = res.asset {
                    let mut guard = engine_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let _reindexed = guard.reindex_file(&asset.rel_path);
                }

                Ok(res)
            },
        )
        .await
        .map_err(|err| KbManagerError::Internal(format!("asset upload join error: {err}")))??;

        if let Some(ref asset) = result.asset {
            self.suppress_write_sha(&kb_id, &asset.rel_path, &asset.sha256);
        }

        Ok(result)
    }

    pub async fn read_asset_chunk(
        &self,
        params: KbAssetReadChunkParams,
    ) -> Result<KbAssetReadChunkResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let kb_root = managed.root_path.clone();
        let rel_path = params.rel_path;
        let offset = params.offset;
        let max_bytes = params.max_bytes;
        let if_none_match = params.if_none_match_sha256;
        let assets = Arc::clone(&self.inner.assets);
        let res = tokio::task::spawn_blocking(move || {
            assets.read_cached_chunk(
                &kb_root,
                &rel_path,
                offset,
                max_bytes,
                if_none_match.as_deref(),
            )
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("asset read join error: {err}")))??;

        Ok(res)
    }

    // -----------------------------------------------------------------------
    // Deterministic Session Distill (Preview & Commit)
    // -----------------------------------------------------------------------

    pub async fn distill_preview(
        &self,
        params: KbDistillPreviewParams,
    ) -> Result<KbDistillPreviewResult, KbManagerError> {
        let (_, managed) = self.resolve_managed(&params.kb_id).await?;
        let engine_arc = Arc::clone(&managed.engine);
        let mut draft = build_distill_preview(
            &self.inner.storage,
            self.inner.host_id.clone(),
            &params,
            None,
            Default::default(),
            Vec::new(),
        )
        .await?;
        let project = if let Some(id) = &draft.source.project_id {
            self.inner
                .storage
                .get_project(id.clone())
                .await?
                .map(|p| p.name)
                .unwrap_or_default()
        } else {
            String::new()
        };
        let draft = tokio::task::spawn_blocking(move || {
            let engine = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            super::distill::apply_template(&engine, &params, project, &mut draft)?;
            Ok::<_, KbManagerError>(draft)
        })
        .await
        .map_err(|e| KbManagerError::Internal(format!("distill preview join error: {e}")))??;
        // The note returned by commit contains both raw Markdown and body.
        if draft.body.len() > pigcode_protocol::MOBILE_MAX_MESSAGE_BYTES / 4 {
            return Err(KbManagerError::PayloadTooLarge(
                "内容过长，请选择单次运行或返回原会话分段摘录。".into(),
            ));
        }
        Ok(KbDistillPreviewResult { draft })
    }

    pub async fn distill_commit(
        &self,
        params: KbDistillCommitParams,
        actor: &str,
    ) -> Result<KbDistillCommitResult, KbManagerError> {
        super::distill::validate_commit(&self.inner.storage, &self.inner.host_id, &params).await?;
        let created = self
            .create_note(
                KbNoteCreateParams {
                    receipt_id: None,
                    kb_id: params.kb_id,
                    rel_path: params.rel_path,
                    title: None,
                    note_type: params.note_type,
                    body: params.body,
                    properties: params.properties,
                    tags: params.tags,
                    aliases: Vec::new(),
                    source: Some(params.source),
                },
                actor,
            )
            .await
            .map_err(|err| match err {
                KbManagerError::Conflict { detail: None, .. } => KbManagerError::Conflict {
                    message: "此路径已有文件，请更换文件名后重试。".into(),
                    detail: None,
                },
                other => other,
            })?;
        Ok(KbDistillCommitResult { note: created.note })
    }

    // -----------------------------------------------------------------------
    // Same-Host Per-Run Visibility Scope (for Built-In MCP Tools)
    // -----------------------------------------------------------------------

    /// Computes `VisibleKBs(run) = { kb ∈ Host | kb.global_enabled = 1 } ∪ MountedKBs(project_id)`
    /// by resolving `thread_id -> project_id` in `pigcode.db`.
    ///
    /// Fails closed if `thread_id` is supplied but does not exist in storage.
    pub async fn visible_kbs_for_thread(
        &self,
        thread_id: Option<&ThreadId>,
    ) -> Result<Vec<VisibleKbEntry>, KbManagerError> {
        let project_id: Option<ProjectId> = match thread_id {
            Some(tid) => {
                let thread = self
                    .inner
                    .storage
                    .get_thread(tid.clone())
                    .await?
                    .ok_or_else(|| {
                        KbManagerError::NotFound(format!("thread not found: {}", tid.0))
                    })?;
                Some(thread.project_id)
            }
            None => None,
        };

        let visible: Vec<VisibleKbRecord> = self
            .inner
            .storage
            .list_visible_kbs_for_project(project_id)
            .await?;

        Ok(visible
            .into_iter()
            .map(|v| VisibleKbEntry {
                record: v.kb,
                effective_policy: v.effective_agent_policy.into(),
                explicitly_mounted: v.explicitly_mounted,
            })
            .collect())
    }

    /// Verifies that `kb_id` is inside `VisibleKBs(run)` for `thread_id`, returning `Forbidden`
    /// if the KB is unregistered or not visible to this run's project.
    pub async fn require_kb_visible_for_thread(
        &self,
        thread_id: Option<&ThreadId>,
        kb_id: &KbId,
    ) -> Result<VisibleKbEntry, KbManagerError> {
        let visible = self.visible_kbs_for_thread(thread_id).await?;
        visible
            .into_iter()
            .find(|entry| entry.record.id == kb_id.0)
            .ok_or_else(|| {
                KbManagerError::Forbidden(format!(
                    "knowledge base `{}` is not mounted or globally enabled for this run",
                    kb_id.0
                ))
            })
    }

    // -----------------------------------------------------------------------
    // Slice 6 Agent Write Previews & Atomic Batch Execution
    // -----------------------------------------------------------------------

    /// Previews a `kb_write_note` operation (unified Markdown diff + soft diagnostics) without
    /// mutating disk.
    pub async fn preview_agent_write_note(
        &self,
        kb_id: &KbId,
        input: KbWriteNoteInput,
    ) -> Result<KbDiffPreviewItem, KbManagerError> {
        let (_, managed) = self.resolve_managed(kb_id).await?;
        let engine_arc = Arc::clone(&managed.engine);
        let kb_id_owned = kb_id.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            preview_write_note_on_engine(&kb_id_owned, &mut guard, &input)
        })
        .await
        .map_err(|err| {
            KbManagerError::Internal(format!("KB preview_write_note join error: {err}"))
        })?
    }

    /// Executes a `kb_write_note` operation with mandatory pre-write `AgentWrite` snapshot,
    /// watcher echo suppression, and `HostEvent::KbNoteChanged` broadcast.
    pub async fn execute_agent_write_note(
        &self,
        kb_id: &KbId,
        input: KbWriteNoteInput,
        actor: &str,
    ) -> Result<SingleWriteOutcome, KbManagerError> {
        let (_, managed) = self.resolve_managed(kb_id).await?;
        let engine_arc = Arc::clone(&managed.engine);
        let kb_id_owned = kb_id.clone();
        let actor_owned = actor.to_owned();

        let outcome = tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            execute_write_note_on_engine(&kb_id_owned, &mut guard, &input, &actor_owned)
        })
        .await
        .map_err(|err| {
            KbManagerError::Internal(format!("KB execute_write_note join error: {err}"))
        })??;

        self.suppress_write_sha(kb_id, &outcome.note.rel_path, &outcome.content_sha256);
        self.emit_event(HostEvent::KbNoteChanged {
            kb_id: kb_id.clone(),
            note_key: outcome.note.note_key.clone(),
            rel_path: outcome.note.rel_path.clone(),
            previous_rel_path: None,
            revision: outcome.revision,
            kind: outcome.kind,
            actor: actor.to_owned(),
            batch_group_id: None,
        });

        Ok(outcome)
    }

    /// Pre-validates all `ops` in a `kb_propose_batch` call and computes per-op unified diffs and
    /// Schema soft diagnostics without mutating disk.
    pub async fn preview_agent_batch(
        &self,
        kb_id: &KbId,
        ops: Vec<KbBatchOp>,
    ) -> Result<Vec<KbDiffPreviewItem>, KbManagerError> {
        let (_, managed) = self.resolve_managed(kb_id).await?;
        let engine_arc = Arc::clone(&managed.engine);
        let kb_id_owned = kb_id.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            preview_batch_ops_on_engine(&kb_id_owned, &mut guard, &ops)
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB preview_batch join error: {err}")))?
    }

    /// Executes all non-excluded `ops` atomically under one shared `batch_group_id`, suppressing
    /// watcher echo and emitting `KbNoteChanged` / `KbSchemaChanged`.
    pub async fn execute_agent_batch(
        &self,
        kb_id: &KbId,
        ops: Vec<KbBatchOp>,
        excluded_indices: HashSet<usize>,
        actor: &str,
    ) -> Result<BatchExecutionOutcome, KbManagerError> {
        let (record, managed) = self.resolve_managed(kb_id).await?;
        let engine_arc = Arc::clone(&managed.engine);
        let kb_id_owned = kb_id.clone();
        let actor_owned = actor.to_owned();
        let retention_days = record.trash_retention_days;
        let batch_group_id = pigcode_kb::new_batch_group_id();

        let outcome = tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let result = execute_batch_ops_on_engine(
                &kb_id_owned,
                &mut guard,
                &batch_group_id,
                &ops,
                &excluded_indices,
                &actor_owned,
                retention_days,
            )?;
            sync_moved_bookmarks(
                &guard,
                result.side_effects.note_events.iter().filter_map(|event| {
                    Some((event.previous_rel_path.as_deref()?, event.rel_path.as_str()))
                }),
            );
            Ok::<_, KbManagerError>(result)
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB execute_batch join error: {err}")))??;

        for (rel, sha) in &outcome.side_effects.suppress_write_shas {
            self.suppress_write_sha(kb_id, rel, sha);
        }
        for (rel, bytes) in &outcome.side_effects.suppress_write_bytes {
            self.suppress_write_bytes(kb_id, rel, bytes);
        }
        for rel in &outcome.side_effects.suppress_deletes {
            self.suppress_delete(kb_id, rel);
        }
        for evt in &outcome.side_effects.note_events {
            self.emit_event(HostEvent::KbNoteChanged {
                kb_id: kb_id.clone(),
                note_key: evt.note_key.clone(),
                rel_path: evt.rel_path.clone(),
                previous_rel_path: evt.previous_rel_path.clone(),
                revision: evt.revision,
                kind: evt.kind,
                actor: actor.to_owned(),
                batch_group_id: Some(outcome.batch_group_id.clone()),
            });
        }
        for evt in &outcome.side_effects.schema_events {
            self.emit_event(HostEvent::KbSchemaChanged {
                kb_id: kb_id.clone(),
                kind: evt.kind,
                slug: evt.slug.clone(),
                removed: evt.removed,
            });
        }

        Ok(outcome)
    }

    /// Previews a `kb_rename_note` operation (impacted backlink count, affected paths, diff).
    pub async fn preview_agent_rename_note(
        &self,
        kb_id: &KbId,
        from_rel_path: String,
        to_rel_path: String,
        base_revision: Option<u64>,
        update_links: Option<bool>,
    ) -> Result<KbDiffPreviewItem, KbManagerError> {
        let (_, managed) = self.resolve_managed(kb_id).await?;
        let engine_arc = Arc::clone(&managed.engine);
        let kb_id_owned = kb_id.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            preview_rename_on_engine(
                &kb_id_owned,
                &mut guard,
                0,
                &from_rel_path,
                &to_rel_path,
                base_revision,
                update_links,
            )
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB preview_rename join error: {err}")))?
    }

    /// Previews a `kb_delete_note` operation (unified diff vs `/dev/null`, ALWAYS high-risk).
    pub async fn preview_agent_delete_note(
        &self,
        kb_id: &KbId,
        rel_path: String,
        base_revision: Option<u64>,
    ) -> Result<KbDiffPreviewItem, KbManagerError> {
        let (_, managed) = self.resolve_managed(kb_id).await?;
        let engine_arc = Arc::clone(&managed.engine);
        let kb_id_owned = kb_id.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            preview_delete_on_engine(&kb_id_owned, &mut guard, 0, &rel_path, base_revision)
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB preview_delete join error: {err}")))?
    }

    /// Previews a `kb_upsert_schema` (`NoteType` or `DataView` create/update/delete) operation
    /// with pretty JSON diff (ALWAYS high-risk).
    pub async fn preview_agent_schema_op(
        &self,
        kb_id: &KbId,
        op: KbBatchOp,
    ) -> Result<KbDiffPreviewItem, KbManagerError> {
        let (_, managed) = self.resolve_managed(kb_id).await?;
        let engine_arc = Arc::clone(&managed.engine);
        tokio::task::spawn_blocking(move || {
            let guard = engine_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            preview_schema_op_on_engine(&guard, 0, &op)
        })
        .await
        .map_err(|err| KbManagerError::Internal(format!("KB preview_schema join error: {err}")))?
    }

    // -----------------------------------------------------------------------
    // Internal FS Watcher Batch Application
    // -----------------------------------------------------------------------

    async fn handle_fs_batch(&self, batch: KbFsBatch) {
        let kb_id = KbId(batch.kb_id.clone());
        let managed = {
            let guard = self
                .inner
                .engines
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(&batch.kb_id).cloned()
        };
        let Some(managed) = managed else {
            return;
        };

        for change in batch.changes {
            match change {
                KbFsChange::Note { rel_path } => {
                    let abs = managed.root_path.join(&rel_path);
                    let exists = abs.is_file();
                    let engine_arc = Arc::clone(&managed.engine);
                    let rel_clone = rel_path.clone();

                    let res = tokio::task::spawn_blocking(move || {
                        let mut guard = engine_arc
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if exists {
                            let summary = guard.reindex_file(&rel_clone)?;
                            if let Some(sum) = summary {
                                Ok::<_, EngineError>(Some((
                                    sum.note_key,
                                    sum.rel_path,
                                    sum.revision.max(0) as u64,
                                    KbNoteChangeKind::External,
                                )))
                            } else {
                                Ok(None)
                            }
                        } else {
                            let existing = guard
                                .index()
                                .get_note_summary_by_path(&rel_clone)
                                .ok()
                                .flatten();
                            let removed = guard.remove_file_from_index(&rel_clone)?;
                            if removed {
                                let (key, rev) = existing.map_or_else(
                                    || (format!("path:{rel_clone}"), 1),
                                    |s| (s.note_key, s.revision.max(0) as u64),
                                );
                                Ok(Some((key, rel_clone, rev, KbNoteChangeKind::Deleted)))
                            } else {
                                Ok(None)
                            }
                        }
                    })
                    .await;

                    match res {
                        Ok(Ok(Some((note_key, rel_path, revision, kind)))) => {
                            self.emit_event(HostEvent::KbNoteChanged {
                                kb_id: kb_id.clone(),
                                note_key,
                                rel_path,
                                previous_rel_path: None,
                                revision,
                                kind,
                                actor: "external_fs".to_owned(),
                                batch_group_id: None,
                            });
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(err)) => {
                            debug!(
                                kb_id = %kb_id.0,
                                rel_path = %rel_path,
                                error = %err,
                                "incremental reindex on external FS event returned error"
                            );
                        }
                        Err(err) => {
                            warn!(error = %err, "external FS reindex task join failed");
                        }
                    }
                }
                KbFsChange::Schema { kind, rel_path } => {
                    let abs = managed.root_path.join(&rel_path);
                    let removed = !abs.is_file();
                    let slug = Path::new(&rel_path)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(ToOwned::to_owned);
                    let wire_kind = watched_schema_to_wire(kind);

                    if wire_kind == KbSchemaChangeKind::Manifest {
                        let engine_arc = Arc::clone(&managed.engine);
                        if let Ok(Ok(globs)) = tokio::task::spawn_blocking(move || {
                            let guard = engine_arc
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            guard.manifest().map(|m| m.ignore_globs)
                        })
                        .await
                            && let Some(ref watcher) = self.inner.watcher
                        {
                            watcher.update_ignore_globs(&kb_id.0, globs);
                        }
                    } else if wire_kind == KbSchemaChangeKind::NoteType {
                        let engine_arc = Arc::clone(&managed.engine);
                        match tokio::task::spawn_blocking(move || {
                            let mut guard = engine_arc
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            guard.reindex_all(false)
                        })
                        .await
                        {
                            Ok(Ok(_)) => {}
                            Ok(Err(err)) => {
                                debug!(
                                    kb_id = %kb_id.0,
                                    rel_path = %rel_path,
                                    error = %err,
                                    "soft diagnostic refresh on external NoteType change returned error"
                                );
                            }
                            Err(err) => {
                                warn!(
                                    error = %err,
                                    "external NoteType diagnostic refresh task join failed"
                                );
                            }
                        }
                    }

                    self.emit_event(HostEvent::KbSchemaChanged {
                        kb_id: kb_id.clone(),
                        kind: wire_kind,
                        slug: if wire_kind == KbSchemaChangeKind::Manifest {
                            None
                        } else {
                            slug
                        },
                        removed,
                    });
                }
                KbFsChange::Asset { rel_path } => {
                    let abs = managed.root_path.join(&rel_path);
                    let exists = abs.is_file();
                    let engine_arc = Arc::clone(&managed.engine);
                    let _joined = tokio::task::spawn_blocking(move || {
                        let mut guard = engine_arc
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if exists {
                            let _reindexed = guard.reindex_file(&rel_path);
                        } else {
                            let _removed = guard.remove_file_from_index(&rel_path);
                        }
                    })
                    .await;
                }
            }
        }
    }
}

async fn run_watcher_batch_consumer(
    weak_inner: Weak<ManagerInner>,
    mut batch_rx: mpsc::UnboundedReceiver<KbFsBatch>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            maybe_batch = batch_rx.recv() => {
                let Some(batch) = maybe_batch else {
                    break;
                };
                let Some(inner) = weak_inner.upgrade() else {
                    break;
                };
                KnowledgeBaseManager { inner }.handle_fs_batch(batch).await;
            }
        }
    }
}

/// Validates that a confined relative note path ends with `.md` (case-insensitively).
fn require_markdown_note_rel_path(clean_rel: &str) -> Result<(), KbManagerError> {
    if !clean_rel.to_ascii_lowercase().ends_with(".md") || clean_rel.len() <= 3 {
        return Err(KbManagerError::InvalidParams(format!(
            "note relPath `{clean_rel}` must end with `.md`"
        )));
    }
    Ok(())
}

/// Ensures Mobile JSON-RPC error messages NEVER leak host absolute filesystem paths (POSIX `/...`
/// or Windows `C:\...` / `C:/...`). Safe relative-path messages are preserved intact.
fn redact_mobile_error_message(msg: &str, fallback: &str) -> String {
    if contains_host_absolute_path(msg) {
        fallback.to_owned()
    } else {
        msg.to_owned()
    }
}

fn contains_host_absolute_path(msg: &str) -> bool {
    if msg.starts_with('/') {
        return true;
    }
    // Check common path-introducer boundaries (` /`, `:/`, `` `/ ``, `'/`, `"/`, `(/`).
    for pat in [" /", ":/", "`/", "'/", "\"/", "(/"] {
        if let Some(idx) = msg.find(pat) {
            let after = &msg[idx + pat.len()..];
            // Ignore URL schemes (`http://`, `https://`) where `/` is immediately followed by `/`.
            if !after.starts_with('/') {
                return true;
            }
        }
    }
    // Check Windows drive prefix (`C:\` or `C:/`) at token start (excluding URL schemes like `https://`).
    let bytes = msg.as_bytes();
    for i in 0..bytes.len().saturating_sub(2) {
        let at_token_start = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if at_token_start
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || (bytes[i + 2] == b'/' && bytes.get(i + 3) != Some(&b'/')))
        {
            return true;
        }
    }
    false
}

/// Serializes a `.pigcode-kb/*.json` meta file to the exact UTF-8 byte sequence written by
/// `pigcode_kb::MetaStore` (`serde_json::to_string_pretty` + trailing `'\n'`).
fn serialize_meta_json<T: serde::Serialize>(value: &T) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(value).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

fn resolve_note_target(
    kb_root: &Path,
    rel_path: Option<&str>,
    note_key: Option<&str>,
) -> Result<String, KbManagerError> {
    match (
        rel_path.map(str::trim).filter(|s| !s.is_empty()),
        note_key.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(rel), _) => {
            let (clean, _) = resolve_confined_path(kb_root, rel)?;
            Ok(clean)
        }
        (None, Some(key)) => Ok(key.to_owned()),
        (None, None) => Err(KbManagerError::InvalidParams(
            "either relPath or noteKey is required".to_owned(),
        )),
    }
}

fn parse_offset_cursor(cursor: Option<&str>) -> Result<usize, KbManagerError> {
    let Some(raw) = cursor.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(0);
    };
    let num_str = raw.strip_prefix("off:").unwrap_or(raw);
    num_str
        .parse::<usize>()
        .map_err(|_| KbManagerError::InvalidParams(format!("invalid pagination cursor `{raw}`")))
}

fn filter_tree_by_prefix(
    nodes: Vec<pigcode_protocol::kb::KbTreeNode>,
    prefix: &str,
) -> Vec<pigcode_protocol::kb::KbTreeNode> {
    let prefix_slash = format!("{prefix}/");
    let mut out = Vec::new();
    for mut node in nodes {
        if node.rel_path == prefix || node.rel_path.starts_with(&prefix_slash) {
            out.push(node);
        } else if prefix.starts_with(&format!("{}/", node.rel_path)) {
            node.children = filter_tree_by_prefix(node.children, prefix);
            if !node.children.is_empty() {
                out.push(node);
            }
        }
    }
    out
}

fn run_single_kb_search(
    engine: &KbEngine,
    kb_id: &KbId,
    query: &KbSearchQuery,
    offset: usize,
    limit: usize,
) -> Result<(usize, Vec<KbSearchHit>), EngineError> {
    if query.include_snippets == Some(false)
        && query.text.as_deref().is_none_or(|t| t.trim().is_empty())
        && query.note_types.is_empty()
        && query.tags.is_empty()
        && query.folder_prefix.is_none()
        && query.filter.is_none()
        && query.near_note_key.is_none()
    {
        let index = engine.index();
        let total = index.note_count()? as usize;
        let hits = index
            .recent_notes_page(offset, limit)?
            .into_iter()
            .map(|summary| KbSearchHit {
                kb_id: kb_id.clone(),
                note: note_summary_to_wire(index, &summary),
                score: 1.,
                snippet: None,
                matched_fields: vec![],
                matched_anchor: None,
                matched_terms: vec![],
                passage: None,
            })
            .collect();
        return Ok((total, hits));
    }

    // If a declarative `filter` AST or multi-`note_types` list is supplied, evaluate allowed note
    // keys using the authoritative Data View AST engine first so search & views share 100% identical
    // filter semantics.
    let allowed_keys: Option<HashSet<String>> =
        if query.filter.is_some() || query.note_types.len() > 1 {
            let ad_hoc = KbDataView {
                schema_version: 1,
                slug: "_search_filter".to_owned(),
                name: "Search Filter".to_owned(),
                layout: KbViewLayout::Table,
                source: KbViewSource {
                    note_types: query.note_types.clone(),
                    folder_prefix: query.folder_prefix.clone(),
                    tags: query.tags.clone(),
                },
                filter: query.filter.clone(),
                sort: Vec::new(),
                group_by: None,
                columns: Vec::new(),
            };
            let def: DataViewDef = data_view_from_wire(&ad_hoc);
            let res = engine.query_ad_hoc_view(
                &def,
                &ViewQueryOptions {
                    offset: 0,
                    limit: usize::MAX,
                    now_override: None,
                },
            )?;
            Some(res.rows.into_iter().map(|r| r.note_key).collect())
        } else {
            None
        };

    // Optional 1-2 hop graph neighborhood boost around `near_note_key`.
    let near_keys: HashSet<String> = match query
        .near_note_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(center) => engine
            .local_graph(center, 2, false)
            .map(|g| g.nodes.into_iter().map(|n| n.id).collect())
            .unwrap_or_default(),
        None => HashSet::new(),
    };

    let core_query = CoreSearchQuery {
        text: query.text.clone().unwrap_or_default(),
        note_type: if query.note_types.len() == 1 {
            query.note_types.first().cloned()
        } else {
            None
        },
        folder_prefix: query.folder_prefix.clone(),
        tags: query.tags.clone(),
        properties: Vec::new(),
        limit: usize::MAX,
        match_all: query.match_all.unwrap_or(false),
        expand_graph_hops: if query.near_note_key.is_some() { 2 } else { 1 },
    };

    let mut raw_hits = engine
        .index()
        .search_in_scope(&core_query, allowed_keys.as_ref())?;
    if !near_keys.is_empty() {
        for hit in &mut raw_hits {
            if near_keys.contains(&hit.note_key) {
                hit.score += 2.5;
            }
        }
        raw_hits.sort_by(|a, b| {
            a.matched_via_graph
                .cmp(&b.matched_via_graph)
                .then_with(|| b.score.total_cmp(&a.score))
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });
    }
    let count = raw_hits.len();
    let mut out = Vec::with_capacity(limit.min(count.saturating_sub(offset)));
    let (_, inline_tags) = pigcode_kb::index::split_search_text(&core_query.text);
    let page = &raw_hits[offset.min(count)..offset.saturating_add(limit).min(count)];
    let mut explanations = if query.include_snippets != Some(false) {
        engine.index().explain_search_page(&core_query, page)?
    } else {
        HashMap::new()
    };
    for hit in page {
        let Some(summary) = engine.index().get_note_summary_by_key(&hit.note_key)? else {
            continue;
        };
        let mut evidence = explanations.remove(&hit.note_key).unwrap_or_default();
        if hit.matched_via_graph {
            evidence.fields.push("graph".into());
        }
        if (!inline_tags.is_empty() || !query.tags.is_empty())
            && !evidence.fields.iter().any(|f| f == "tags")
        {
            evidence.fields.push("tags".into());
        }
        if query.filter.is_some() {
            evidence.fields.push("properties".into());
        }
        if near_keys.contains(&hit.note_key) {
            evidence.fields.push("near".into());
        }
        let mut snippet = (query.include_snippets != Some(false) && !hit.snippet.is_empty())
            .then(|| hit.snippet.clone());
        let matched_anchor = evidence.passage.as_ref().map(|p| p.anchor.clone());
        let passage = evidence.passage.map(|p| {
            if !p.snippet.is_empty() {
                snippet = Some(p.snippet);
            }
            pigcode_protocol::KbSearchPassage {
                block_index: p.block_index,
                block_sha256: p.block_sha256,
                section_anchor: p.section_anchor,
                headings: p.headings,
            }
        });
        out.push(KbSearchHit {
            kb_id: kb_id.clone(),
            note: note_summary_to_wire(engine.index(), &summary),
            score: hit.score,
            snippet,
            matched_fields: evidence.fields,
            matched_terms: evidence.terms,
            matched_anchor,
            passage,
        });
    }

    Ok((count, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::StorageHandle;
    use tempfile::TempDir;

    #[test]
    fn mobile_error_redaction_strips_host_paths_but_preserves_safe_messages() {
        assert_eq!(
            redact_mobile_error_message("note not found: docs/adr.md", "fallback"),
            "note not found: docs/adr.md"
        );
        assert_eq!(
            redact_mobile_error_message("see https://example.com/a/b", "fallback"),
            "see https://example.com/a/b"
        );
        assert_eq!(
            redact_mobile_error_message(
                "knowledge base root does not exist: /Users/alice/secret-vault",
                "fallback"
            ),
            "fallback"
        );
        assert_eq!(
            redact_mobile_error_message("cannot inspect `/private/var/folders/xx/kb`", "fallback"),
            "fallback"
        );
        assert_eq!(
            redact_mobile_error_message("failed opening C:\\Users\\alice\\kb", "fallback"),
            "fallback"
        );
    }

    #[tokio::test]
    async fn manager_drop_breaks_watcher_cycle_and_stops_consumer_task() {
        let dir = TempDir::new().expect("tempdir");
        let storage = StorageHandle::open(dir.path().join("pigcode.db")).expect("open storage");

        let mgr = KnowledgeBaseManager::start(
            dir.path().to_path_buf(),
            storage.clone(),
            HostId("host-drop-test".to_owned()),
        );
        // `run_watcher_batch_consumer` holds ONLY a `Weak<ManagerInner>`, so strong count MUST be 1!
        assert_eq!(Arc::strong_count(&mgr.inner), 1);

        let task_handle = mgr
            .inner
            .watcher_task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("watcher consumer task spawned");

        // Dropping the last `KnowledgeBaseManager` MUST trigger `ManagerInner::drop`, send
        // `shutdown_tx(true)`, drop `KbFsWatcher`, and cleanly finish `run_watcher_batch_consumer`.
        drop(mgr);

        tokio::time::timeout(std::time::Duration::from_secs(2), task_handle)
            .await
            .expect("watcher consumer task must terminate promptly on manager drop")
            .expect("watcher consumer task join ok");

        storage.shutdown().await.expect("shutdown storage");
    }
}
