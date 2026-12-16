//! End-to-end unit & integration tests for Stage 1 Composer Image Attachments:
//! - Pure-Rust magic-byte & dimension sniffer (PNG, JPEG SOF0/SOF1/SOF2, WebP VP8/VP8L/VP8X, GIF 87a/89a)
//! - Invalid/malformed/oversized/mismatched MIME rejection & filename/storage_name sanitization
//! - Legacy v1 SQLite DB additive `attachments` table creation, `:memory:` temp-dir cleanup,
//!   atomic 0600 file writes, staging TTL cleanup, and strict cross-thread isolation
//! - Desktop RPCs (`attachment.upload`, `attachment.read`, pure-image `thread.create` & `run.start`)
//! - Mobile role enforcement (`FORBIDDEN` on attachment RPCs & non-empty `attachmentIds`)
//! - Multimodal adapter delivery: Claude `stream-json` content blocks, ACP `promptCapabilities.image`
//!   blocks + fallback, and generic non-vision adapter `[Attached image: ...]` fallback

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use pigcode_host::agents::acp::build_acp_prompt_blocks;
use pigcode_host::agents::claude::{ClaudeAdapter, build_user_message_json};
use pigcode_host::agents::{
    AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentEvent, AgentFeatures,
    AgentLaunchConfig, AgentRegistry, AgentSlashCommand, BoxFuture, CreateSessionRequest,
    DEFAULT_IMAGE_ONLY_PROMPT, RunEventSink, RunScheduler, SchedulerConfig, SendTurnRequest,
    StartRunRequest, TurnImageAttachment, TurnOutcome,
};
use pigcode_host::config::HostConfig;
use pigcode_host::crypto::MasterKey;
use pigcode_host::git::{CheckpointEngine, GitCli};
use pigcode_host::rpc::{
    AgentInstanceConfig, DesktopRpcDeps, DesktopRpcDispatcher, MobileRpcConfig, MobileRpcDispatcher,
};
use pigcode_host::settings::SettingsStore;
use pigcode_host::storage::{
    NewProject, NewThread, StorageError, StorageHandle, inspect_image_bytes,
    sanitize_attachment_file_name, validate_storage_name,
};
use pigcode_host::transport::{
    AuthenticatedPeer, BoxFuture as TransportBoxFuture, PeerMessageSender, ReadySessionHandler,
    TransportConfig, TransportService,
};
use pigcode_protocol::domain::{
    AgentModelOption, AttachmentId, CommandId, DeviceId, DevicePlatform, DeviceRole,
    ImageAttachmentRef, MAX_MESSAGE_ATTACHMENTS, PermissionMode, RunStatus, ThreadEventPayload,
    ThreadId,
};
use pigcode_protocol::methods::{
    AttachmentReadParams, AttachmentReadResult, AttachmentUploadParams, AttachmentUploadResult,
    RunStartParams, RunStartResult, ThreadCreateParams, ThreadCreateResult, ThreadEventsParams,
    ThreadEventsResult, shared,
};
use pigcode_protocol::rpc::{ErrorCode, RpcMessage, RpcRequest};
use pigcode_protocol::{DESKTOP_MAX_IMAGE_BYTES, HostId, TransportChannel};
use rusqlite::Connection;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time::timeout;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Synthetic Valid Image Fixture Builders (pure Rust, zero external deps)
// ---------------------------------------------------------------------------

fn sample_png(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&[8, 6, 0, 0, 0]); // bit depth, color type, compression, filter, interlace
    out.extend_from_slice(&[0, 0, 0, 0]); // placeholder CRC
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(b"IEND");
    out.extend_from_slice(&[0xAE, 0x42, 0x60, 0x82]);
    out
}

fn sample_jpeg(sof_marker: u8, width: u16, height: u16) -> Vec<u8> {
    let mut out = Vec::new();
    // SOI
    out.extend_from_slice(&[0xFF, 0xD8]);
    // APP0 JFIF segment (len = 16)
    out.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
    out.extend_from_slice(b"JFIF\0\x01\x01\x00\x00\x01\x00\x01\x00\x00");
    // Fill 0xFF bytes + SOF segment (len = 11: 2 len + 1 prec + 2 h + 2 w + 1 comps + 3 comp info)
    out.extend_from_slice(&[0xFF, 0xFF, sof_marker]);
    out.extend_from_slice(&11u16.to_be_bytes());
    out.push(8); // precision
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&[1, 1, 0x11, 0]);
    // EOI
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

fn sample_gif(version: &[u8; 6], width: u16, height: u16) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(version);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&[0x00, 0x00, 0x00]); // packed, bg, aspect
    out.push(0x3B); // trailer
    out
}

fn sample_webp_vp8(width: u16, height: u16) -> Vec<u8> {
    let mut chunk = vec![0x10, 0x00, 0x00]; // keyframe (bit0 == 0)
    chunk.extend_from_slice(&[0x9D, 0x01, 0x2A]); // VP8 sync code
    chunk.extend_from_slice(&(width & 0x3FFF).to_le_bytes());
    chunk.extend_from_slice(&(height & 0x3FFF).to_le_bytes());
    wrap_riff_webp(b"VP8 ", &chunk)
}

fn sample_webp_vp8l(width: u32, height: u32) -> Vec<u8> {
    let bits: u32 = ((width - 1) & 0x3FFF) | (((height - 1) & 0x3FFF) << 14);
    let mut chunk = vec![0x2F];
    chunk.extend_from_slice(&bits.to_le_bytes());
    wrap_riff_webp(b"VP8L", &chunk)
}

fn sample_webp_vp8x(width: u32, height: u32) -> Vec<u8> {
    let w = width - 1;
    let h = height - 1;
    let chunk = vec![
        0x00,
        0x00,
        0x00,
        0x00,
        (w & 0xFF) as u8,
        ((w >> 8) & 0xFF) as u8,
        ((w >> 16) & 0xFF) as u8,
        (h & 0xFF) as u8,
        ((h >> 8) & 0xFF) as u8,
        ((h >> 16) & 0xFF) as u8,
    ];
    wrap_riff_webp(b"VP8X", &chunk)
}

fn wrap_riff_webp(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let chunk_size = payload.len() as u32;
    let padded_len = payload.len() + (payload.len() & 1);
    let riff_size = (4 + 8 + padded_len) as u32;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&chunk_size.to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() & 1 == 1 {
        out.push(0);
    }
    out
}

// ---------------------------------------------------------------------------
// Mock Recording Agent Adapter (configurable `handles_images`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RecordedTurn {
    prompt: String,
    attachments: Vec<TurnImageAttachment>,
}

struct RecordingMockAdapter {
    id: String,
    supports_images: bool,
    recorded: Arc<Mutex<Vec<RecordedTurn>>>,
}

impl RecordingMockAdapter {
    fn new(id: &str, supports_images: bool) -> (Arc<Self>, Arc<Mutex<Vec<RecordedTurn>>>) {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(Self {
            id: id.to_owned(),
            supports_images,
            recorded: Arc::clone(&recorded),
        });
        (adapter, recorded)
    }
}

impl AgentAdapter for RecordingMockAdapter {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        "Mock Vision Adapter"
    }

    fn features(&self) -> AgentFeatures {
        AgentFeatures::default()
    }

    fn handles_images(&self) -> bool {
        self.supports_images
    }

    fn detect<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
        Box::pin(async {
            Ok(AgentDetection {
                available: true,
                ..AgentDetection::default()
            })
        })
    }

    fn list_models<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn list_commands<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn create_session<'a>(
        &'a self,
        _request: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
        Box::pin(async {
            Ok(AdapterSessionHandle {
                session_id: format!("mock_sess_{}", Uuid::new_v4().simple()),
                native_session_id: Some("native-mock-1".to_owned()),
                live_only: false,
            })
        })
    }

    fn send<'a>(
        &'a self,
        request: SendTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        let recorded = Arc::clone(&self.recorded);
        Box::pin(async move {
            recorded.lock().expect("lock recorded").push(RecordedTurn {
                prompt: request.prompt.clone(),
                attachments: request.attachments.clone(),
            });
            sink.emit(AgentEvent::MessageAssistant {
                text: format!("ack:{} images", request.attachments.len()),
                parent_tool_use_id: None,
            })
            .await?;
            Ok(TurnOutcome {
                native_session_id: Some("native-mock-1".to_owned()),
                final_text: None,
                stop_reason: Some("end_turn".to_owned()),
                dispose_after_turn: false,
                usage: None,
            })
        })
    }

    fn interrupt<'a>(
        &'a self,
        _session_id: &'a str,
        _run_id: &'a pigcode_protocol::RunId,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }

    fn dispose<'a>(&'a self, _session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }
}

struct NoopReadyHandler;

impl ReadySessionHandler for NoopReadyHandler {
    fn on_connected(
        &self,
        _peer: AuthenticatedPeer,
        _sender: PeerMessageSender,
    ) -> TransportBoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn handle_request(
        &self,
        _peer: AuthenticatedPeer,
        request: RpcRequest,
        _sender: PeerMessageSender,
    ) -> TransportBoxFuture<'static, RpcMessage> {
        Box::pin(async move {
            RpcMessage::Failure(pigcode_protocol::rpc::RpcFailure::new(
                request.id,
                pigcode_protocol::rpc::RpcError::new(ErrorCode::MethodNotFound, "noop"),
            ))
        })
    }

    fn on_disconnected(&self, _peer: AuthenticatedPeer) -> TransportBoxFuture<'static, ()> {
        Box::pin(async {})
    }
}

async fn call_ok<T: DeserializeOwned>(
    dispatcher: &DesktopRpcDispatcher,
    method: &str,
    params: Option<Value>,
) -> T {
    let reply = dispatcher
        .dispatch_local(RpcRequest::new("req-att", method, params))
        .await;
    match reply {
        RpcMessage::Success(ok) => {
            serde_json::from_value(ok.result).expect("decode desktop rpc result")
        }
        RpcMessage::Failure(fail) => {
            panic!("expected RPC success for `{method}`, got failure: {fail:?}")
        }
        other => panic!("unexpected RPC reply: {other:?}"),
    }
}

async fn call_err(
    dispatcher: &DesktopRpcDispatcher,
    method: &str,
    params: Option<Value>,
) -> ErrorCode {
    let reply = dispatcher
        .dispatch_local(RpcRequest::new("req-att-err", method, params))
        .await;
    match reply {
        RpcMessage::Failure(fail) => fail.error.code,
        other => panic!("expected RPC failure for `{method}`, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 1. Pure-Rust Image Sniffer & Sanitizer Unit Tests
// ---------------------------------------------------------------------------

#[test]
fn sniffer_parses_png_jpeg_webp_gif_and_rejects_invalid_or_oversized() {
    // PNG
    let png = sample_png(1280, 720);
    let info = inspect_image_bytes(&png, Some("IMAGE/PNG")).expect("valid PNG");
    assert_eq!(info.mime_type, "image/png");
    assert_eq!(info.ext, "png");
    assert_eq!((info.width, info.height), (1280, 720));

    // JPEG SOF0 / SOF1 / SOF2
    for (marker, w, h) in [
        (0xC0u8, 640u16, 480u16),
        (0xC1, 800, 600),
        (0xC2, 1920, 1080),
    ] {
        let jpg = sample_jpeg(marker, w, h);
        let info = inspect_image_bytes(&jpg, Some("image/jpeg")).expect("valid JPEG");
        assert_eq!(info.mime_type, "image/jpeg");
        assert_eq!(info.ext, "jpg");
        assert_eq!((info.width, info.height), (u32::from(w), u32::from(h)));
    }

    // WebP VP8 / VP8L / VP8X
    let vp8 = sample_webp_vp8(320, 240);
    let info_vp8 = inspect_image_bytes(&vp8, Some("image/webp")).expect("valid WebP VP8");
    assert_eq!(info_vp8.mime_type, "image/webp");
    assert_eq!((info_vp8.width, info_vp8.height), (320, 240));

    let vp8l = sample_webp_vp8l(512, 384);
    let info_vp8l = inspect_image_bytes(&vp8l, None).expect("valid WebP VP8L");
    assert_eq!((info_vp8l.width, info_vp8l.height), (512, 384));

    let vp8x = sample_webp_vp8x(4096, 2160);
    let info_vp8x = inspect_image_bytes(&vp8x, Some("image/webp")).expect("valid WebP VP8X");
    assert_eq!((info_vp8x.width, info_vp8x.height), (4096, 2160));

    // GIF87a & GIF89a
    let gif87 = sample_gif(b"GIF87a", 120, 90);
    let info_g87 = inspect_image_bytes(&gif87, Some("image/gif")).expect("valid GIF87a");
    assert_eq!(info_g87.mime_type, "image/gif");
    assert_eq!((info_g87.width, info_g87.height), (120, 90));

    let gif89 = sample_gif(b"GIF89a", 400, 300);
    let info_g89 = inspect_image_bytes(&gif89, None).expect("valid GIF89a");
    assert_eq!((info_g89.width, info_g89.height), (400, 300));

    // Rejections: empty, unknown, truncated, zero dimensions, mismatched MIME, oversized
    assert!(matches!(
        inspect_image_bytes(&[], None),
        Err(StorageError::InvalidInput(_))
    ));
    assert!(matches!(
        inspect_image_bytes(b"not an image at all", None),
        Err(StorageError::InvalidInput(_))
    ));
    assert!(matches!(
        inspect_image_bytes(&png[..16], None),
        Err(StorageError::InvalidInput(_))
    ));
    assert!(matches!(
        inspect_image_bytes(&sample_png(0, 100), None),
        Err(StorageError::InvalidInput(_))
    ));
    assert!(matches!(
        inspect_image_bytes(&png, Some("image/jpeg")),
        Err(StorageError::InvalidInput(_))
    ));
    let mut oversized = sample_png(10, 10);
    oversized.resize(DESKTOP_MAX_IMAGE_BYTES + 1, 0);
    assert!(matches!(
        inspect_image_bytes(&oversized, None),
        Err(StorageError::PayloadTooLarge { .. })
    ));

    // Filename sanitization & storage_name traversal protection
    assert_eq!(
        sanitize_attachment_file_name(Some("../../etc/passwd.png"), "png"),
        "passwd.png"
    );
    assert_eq!(
        sanitize_attachment_file_name(Some(r"C:\Users\dev\shot.jpg"), "jpg"),
        "shot.jpg"
    );
    assert_eq!(
        sanitize_attachment_file_name(Some("my\x00shot\n\r.png"), "png"),
        "myshot.png"
    );
    assert_eq!(
        sanitize_attachment_file_name(Some(".."), "webp"),
        "image.webp"
    );
    assert_eq!(
        sanitize_attachment_file_name(Some("dir/"), "gif"),
        "image.gif"
    );
    assert_eq!(sanitize_attachment_file_name(None, "png"), "image.png");
    let long_name = format!("{}.png", "a".repeat(300));
    let sanitized_long = sanitize_attachment_file_name(Some(&long_name), "png");
    assert!(sanitized_long.len() <= 255);
    assert!(sanitized_long.ends_with(".png"));

    assert!(validate_storage_name("att_1234abcd.png").is_ok());
    assert!(validate_storage_name("../escape.png").is_err());
    assert!(validate_storage_name("dir/file.png").is_err());
    assert!(validate_storage_name(r"dir\file.png").is_err());
    assert!(validate_storage_name("..").is_err());
    assert!(validate_storage_name("").is_err());
}

// ---------------------------------------------------------------------------
// 2. Storage: Legacy v1 Auto-Create, :memory: Temp Dir Cleanup, Isolation & TTL
// ---------------------------------------------------------------------------

#[tokio::test]
async fn storage_auto_creates_attachments_on_legacy_v1_db_and_enforces_isolation_and_ttl() {
    let temp = TempDir::new().expect("tempdir");
    let legacy_db = temp.path().join("legacy_v1.db");

    // Seed a legacy v1 SQLite database containing all 11 original tables WITHOUT `attachments`
    // and with `user_version = 1`.
    {
        let conn = Connection::open(&legacy_db).expect("open raw legacy db");
        conn.execute_batch(pigcode_host::storage::SCHEMA_V1_SQL)
            .expect("seed v1 tables");
        conn.execute_batch("DROP TABLE attachments; PRAGMA user_version = 1;")
            .expect("drop attachments to simulate pre-attachment v1 db");
    }

    // Opening via StorageHandle must auto-create `attachments` while keeping `user_version == 1`.
    let storage = StorageHandle::open(&legacy_db).expect("open legacy v1 via StorageHandle");
    assert_eq!(storage.schema_version().await.expect("version"), 1);

    let proj = storage
        .create_project(NewProject {
            id: None,
            root_path: temp.path().to_string_lossy().into_owned(),
            name: "Legacy".to_owned(),
            created_at: None,
        })
        .await
        .expect("create project");
    let thread_a = storage
        .create_thread(NewThread {
            id: None,
            project_id: proj.id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "Thread A".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread A");
    let thread_b = storage
        .create_thread(NewThread {
            id: None,
            project_id: proj.id,
            parent_thread_id: None,
            worktree_id: None,
            title: "Thread B".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread B");

    // Stage an attachment and confirm atomic 0600 file + staging isolation.
    let staged = storage
        .save_staging(sample_png(64, 32), Some("shot.png".to_owned()), None, None)
        .await
        .expect("save staging");
    let resolved_staging = storage
        .get_attachment(staged.id.clone(), None)
        .await
        .expect("read staging with None");
    assert!(resolved_staging.path.is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&resolved_staging.path)
            .expect("stat attachment")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "attachment blob must have 0600 permissions");
    }

    // Staging attachment cannot be read under a thread scope before binding.
    assert!(matches!(
        storage
            .get_attachment(staged.id.clone(), Some(thread_a.id.clone()))
            .await,
        Err(StorageError::Forbidden(_))
    ));

    // Commit to thread_a -> readable ONLY under thread_a, forbidden under None or thread_b.
    let committed = storage
        .commit_for_thread(vec![staged.id.clone()], thread_a.id.clone())
        .await
        .expect("commit for thread_a");
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].thread_id, Some(thread_a.id.clone()));

    assert!(
        storage
            .get_attachment(staged.id.clone(), Some(thread_a.id.clone()))
            .await
            .is_ok()
    );
    assert!(matches!(
        storage.get_attachment(staged.id.clone(), None).await,
        Err(StorageError::Forbidden(_))
    ));
    assert!(matches!(
        storage
            .get_attachment(staged.id.clone(), Some(thread_b.id.clone()))
            .await,
        Err(StorageError::Forbidden(_))
    ));

    // Re-committing an attachment already bound to thread_a succeeds on thread_a, fails on thread_b!
    assert!(
        storage
            .commit_for_thread(vec![staged.id.clone()], thread_a.id.clone())
            .await
            .is_ok()
    );
    assert!(matches!(
        storage
            .commit_for_thread(vec![staged.id.clone()], thread_b.id.clone())
            .await,
        Err(StorageError::Forbidden(_))
    ));

    // Max attachment limit (> MAX_MESSAGE_ATTACHMENTS) rejected cleanly.
    let too_many: Vec<AttachmentId> = (0..=MAX_MESSAGE_ATTACHMENTS)
        .map(|i| AttachmentId(format!("att_{i}")))
        .collect();
    assert!(matches!(
        storage
            .commit_for_thread(too_many, thread_a.id.clone())
            .await,
        Err(StorageError::InvalidInput(_))
    ));

    // Staging TTL cleanup deletes expired staging blobs while preserving thread-bound attachments.
    let expired_stage = storage
        .save_staging(sample_gif(b"GIF89a", 10, 10), None, None, None)
        .await
        .expect("save second staging");
    let expired_path = storage
        .get_attachment(expired_stage.id.clone(), None)
        .await
        .expect("get second staging")
        .path;
    assert!(expired_path.is_file());

    // Sleep 20ms and cleanup with 1ms TTL -> removes staging attachment, keeps thread_a attachment!
    tokio::time::sleep(Duration::from_millis(20)).await;
    let cleaned = storage
        .cleanup_expired_staging(Duration::from_millis(1))
        .await
        .expect("cleanup staging");
    assert_eq!(cleaned, 1);
    assert!(!expired_path.exists());
    assert!(resolved_staging.path.is_file());
    assert!(matches!(
        storage.get_attachment(expired_stage.id, None).await,
        Err(StorageError::NotFound { .. })
    ));

    storage.shutdown().await.expect("shutdown storage");

    // `:memory:` DB creates an ephemeral attachments directory and removes it on drop!
    let mem_dir: PathBuf;
    {
        let mem = StorageHandle::open(":memory:").expect("open :memory: db");
        mem_dir = mem.attachments_dir().to_path_buf();
        let att = mem
            .save_staging(sample_png(8, 8), Some("mem.png".to_owned()), None, None)
            .await
            .expect("save staging in :memory:");
        let resolved = mem
            .get_attachment(att.id, None)
            .await
            .expect("get :memory: attachment");
        assert!(resolved.path.is_file());
        mem.shutdown().await.expect("shutdown :memory:");
    }
    assert!(
        !mem_dir.exists(),
        ":memory: ephemeral attachments dir must be removed on drop: {}",
        mem_dir.display()
    );
}

// ---------------------------------------------------------------------------
// 3. Desktop & Mobile RPCs + Pure-Image Thread/Run + Generic Non-Vision Fallback
// ---------------------------------------------------------------------------

#[tokio::test]
async fn desktop_attachment_rpcs_pure_image_runs_and_mobile_rejection() {
    let temp = TempDir::new().expect("tempdir");
    let profile_dir = temp.path().join("profile");
    let workspace_dir = temp.path().join("repo");
    fs::create_dir_all(&profile_dir).expect("mkdir profile");
    fs::create_dir_all(&workspace_dir).expect("mkdir repo");

    let mut host_config = HostConfig::resolve(Some(&profile_dir)).expect("resolve host config");
    host_config.runtime = "headless".to_owned();
    let storage = StorageHandle::open(host_config.db_path()).expect("open storage");
    let settings_store = SettingsStore::in_profile_dir(&profile_dir);
    let master_key = MasterKey::load_or_create(&profile_dir).expect("master key");
    let transport = Arc::new(
        TransportService::start(
            TransportConfig {
                default_host_name: "Attachment Test Host".to_owned(),
                runtime_name: "headless".to_owned(),
                lan: None,
                ..TransportConfig::default()
            },
            settings_store.clone(),
            master_key.clone(),
            Arc::new(NoopReadyHandler),
        )
        .await
        .expect("start transport"),
    );

    let (vision_adapter, vision_turns) = RecordingMockAdapter::new("claude", true);
    let (plain_adapter, plain_turns) = RecordingMockAdapter::new("plain-text-only", false);
    let registry = AgentRegistry::new();
    registry.register(vision_adapter);
    registry.register(plain_adapter);

    let checkpoints = CheckpointEngine::new(GitCli::new());
    let scheduler = RunScheduler::new(
        storage.clone(),
        checkpoints,
        registry,
        SchedulerConfig {
            host_id: transport.host_id(),
            enable_checkpoints_by_default: false,
            ..SchedulerConfig::default()
        },
    );

    // Configure two agent instances in settings.json so DesktopRpcDispatcher resolves both.
    let _ = settings_store
        .update(|root| {
            root.set_raw(
                "agents.instances",
                json!([
                    {
                        "instanceId": "claude",
                        "agentId": "claude",
                        "displayName": "Claude Vision",
                        "config": {}
                    },
                    {
                        "instanceId": "plain",
                        "agentId": "plain-text-only",
                        "displayName": "Plain Text Agent",
                        "config": {}
                    }
                ]),
            );
        })
        .expect("write agent instances");

    let desktop_deps = DesktopRpcDeps::from_host_components(
        &host_config,
        storage.clone(),
        scheduler.clone(),
        Arc::clone(&transport),
        settings_store,
        master_key,
        None,
    );
    let desktop = DesktopRpcDispatcher::new(desktop_deps);

    let project = storage
        .create_project(NewProject {
            id: None,
            root_path: workspace_dir.to_string_lossy().into_owned(),
            name: "AttachRepo".to_owned(),
            created_at: None,
        })
        .await
        .expect("create project");

    // 1. Upload PNG to staging via `attachment.upload` and verify `attachment.read` roundtrip.
    let png_bytes = sample_png(320, 180);
    let png_b64 = BASE64_STANDARD.encode(&png_bytes);
    let uploaded: AttachmentUploadResult = call_ok(
        &desktop,
        shared::ATTACHMENT_UPLOAD,
        Some(
            serde_json::to_value(AttachmentUploadParams {
                data_base64: png_b64.clone(),
                file_name: Some("../../architecture.png".to_owned()),
                mime_type: Some("image/png".to_owned()),
                thread_id: None,
            })
            .expect("upload params"),
        ),
    )
    .await;
    assert_eq!(uploaded.attachment.file_name, "architecture.png");
    assert_eq!(uploaded.attachment.mime_type, "image/png");
    assert_eq!(uploaded.attachment.width, Some(320));
    assert_eq!(uploaded.attachment.height, Some(180));
    assert_eq!(uploaded.attachment.size_bytes, png_bytes.len() as u64);

    let read_staging: AttachmentReadResult = call_ok(
        &desktop,
        shared::ATTACHMENT_READ,
        Some(
            serde_json::to_value(AttachmentReadParams {
                attachment_id: uploaded.attachment.id.clone(),
                thread_id: None,
            })
            .expect("read params"),
        ),
    )
    .await;
    assert_eq!(read_staging.mime_type, "image/png");
    assert_eq!(read_staging.data_base64, png_b64);

    // Reject invalid base64 & mismatched MIME & empty thread.create without attachments.
    assert_eq!(
        call_err(
            &desktop,
            shared::ATTACHMENT_UPLOAD,
            Some(json!({ "dataBase64": "!!!not-base64!!!" })),
        )
        .await,
        ErrorCode::InvalidParams
    );
    assert_eq!(
        call_err(
            &desktop,
            shared::ATTACHMENT_UPLOAD,
            Some(json!({ "dataBase64": png_b64, "mimeType": "image/jpeg" })),
        )
        .await,
        ErrorCode::InvalidParams
    );
    assert_eq!(
        call_err(
            &desktop,
            shared::THREAD_CREATE,
            Some(
                serde_json::to_value(ThreadCreateParams {
                    kb_refs: Vec::new(),
                    command_id: CommandId(Uuid::new_v4().to_string()),
                    project_id: project.id.clone(),
                    worktree_id: None,
                    instance_id: "claude".to_owned(),
                    model_id: None,
                    effort: None,
                    permission_mode: PermissionMode::FullAccess,
                    plan_mode: Some(false),
                    text: "   ".to_owned(),
                    attachment_ids: Vec::new(),
                    skill_refs: Vec::new(),
                })
                .expect("empty create params"),
            ),
        )
        .await,
        ErrorCode::InvalidParams
    );

    // 2. Pure-image `thread.create` (`text: ""`, `attachmentIds: [uploaded.id]`).
    let created: ThreadCreateResult = call_ok(
        &desktop,
        shared::THREAD_CREATE,
        Some(
            serde_json::to_value(ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                project_id: project.id.clone(),
                worktree_id: None,
                instance_id: "claude".to_owned(),
                model_id: None,
                effort: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: Some(false),
                text: String::new(),
                attachment_ids: vec![uploaded.attachment.id.clone()],
                skill_refs: Vec::new(),
            })
            .expect("pure-image create params"),
        ),
    )
    .await;
    assert_eq!(created.thread.title, "architecture.png");

    let report = timeout(
        Duration::from_secs(5),
        scheduler.wait_for_run(&created.run_id),
    )
    .await
    .expect("wait run timeout")
    .expect("run report");
    assert_eq!(report.status, RunStatus::Completed);

    // Verify `MessageUser` event carries lightweight metadata ONLY (never host filesystem paths!).
    let events: ThreadEventsResult = call_ok(
        &desktop,
        shared::THREAD_EVENTS,
        Some(
            serde_json::to_value(ThreadEventsParams {
                thread_id: created.thread.id.clone(),
                before_seq: None,
                after_seq: None,
                limit: Some(50),
            })
            .expect("events params"),
        ),
    )
    .await;
    let user_evt = events
        .events
        .iter()
        .find(|ev| matches!(ev.payload, ThreadEventPayload::MessageUser { .. }))
        .expect("MessageUser event");
    let user_evt_json = serde_json::to_string(user_evt).expect("serialize user event");
    assert!(
        !user_evt_json.contains(&profile_dir.to_string_lossy().to_string()),
        "MessageUser wire JSON must NEVER leak host filesystem paths: {user_evt_json}"
    );
    match &user_evt.payload {
        ThreadEventPayload::MessageUser {
            text, attachments, ..
        } => {
            assert!(text.is_empty());
            assert_eq!(attachments, std::slice::from_ref(&uploaded.attachment));
        }
        other => panic!("unexpected payload: {other:?}"),
    }

    // Strict thread isolation via `attachment.read` after commit!
    let read_bound: AttachmentReadResult = call_ok(
        &desktop,
        shared::ATTACHMENT_READ,
        Some(
            serde_json::to_value(AttachmentReadParams {
                attachment_id: uploaded.attachment.id.clone(),
                thread_id: Some(created.thread.id.clone()),
            })
            .expect("read bound"),
        ),
    )
    .await;
    assert_eq!(read_bound.data_base64, png_b64);
    assert_eq!(
        call_err(
            &desktop,
            shared::ATTACHMENT_READ,
            Some(
                serde_json::to_value(AttachmentReadParams {
                    attachment_id: uploaded.attachment.id.clone(),
                    thread_id: None,
                })
                .expect("read bound without thread"),
            ),
        )
        .await,
        ErrorCode::Forbidden
    );
    assert_eq!(
        call_err(
            &desktop,
            shared::ATTACHMENT_READ,
            Some(
                serde_json::to_value(AttachmentReadParams {
                    attachment_id: uploaded.attachment.id.clone(),
                    thread_id: Some(ThreadId("th_other".to_owned())),
                })
                .expect("read bound wrong thread"),
            ),
        )
        .await,
        ErrorCode::Forbidden
    );

    // Vision adapter received raw prompt + TurnImageAttachment!
    {
        let turns = vision_turns.lock().expect("lock vision turns");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].prompt, "");
        assert_eq!(turns[0].attachments.len(), 1);
        assert_eq!(turns[0].attachments[0].meta, uploaded.attachment);
        assert!(turns[0].attachments[0].path.is_file());
    }

    // 3. Pure-image `run.start` routed to a generic non-vision adapter (`handles_images() == false`):
    //    RunScheduler appends `[Attached image: <path> (<file_name>)]` so nothing is lost!
    let jpg_bytes = sample_jpeg(0xC0, 200, 100);
    let uploaded_jpg: AttachmentUploadResult = call_ok(
        &desktop,
        shared::ATTACHMENT_UPLOAD,
        Some(
            serde_json::to_value(AttachmentUploadParams {
                data_base64: BASE64_STANDARD.encode(&jpg_bytes),
                file_name: Some("error-screen.jpg".to_owned()),
                mime_type: Some("image/jpeg".to_owned()),
                thread_id: Some(created.thread.id.clone()),
            })
            .expect("upload jpg"),
        ),
    )
    .await;

    let plain_run: RunStartResult = call_ok(
        &desktop,
        shared::RUN_START,
        Some(
            serde_json::to_value(RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                thread_id: created.thread.id.clone(),
                text: String::new(),
                instance_id: Some("plain".to_owned()),
                model_id: None,
                effort: None,
                permission_mode: None,
                plan_mode: None,
                attachment_ids: vec![uploaded_jpg.attachment.id.clone()],
                skill_refs: Vec::new(),
            })
            .expect("plain run.start"),
        ),
    )
    .await;
    let plain_report = timeout(
        Duration::from_secs(5),
        scheduler.wait_for_run(&plain_run.run_id),
    )
    .await
    .expect("wait plain run")
    .expect("plain report");
    assert_eq!(plain_report.status, RunStatus::Completed);
    {
        let turns = plain_turns.lock().expect("lock plain turns");
        assert_eq!(turns.len(), 1);
        assert!(turns[0].prompt.contains(DEFAULT_IMAGE_ONLY_PROMPT));
        assert!(turns[0].prompt.contains("[Attached image: "));
        assert!(turns[0].prompt.contains("(error-screen.jpg)]"));
    }

    // 4. Mobile dispatcher now supports `attachment.upload`, `attachment.read`, and
    //    `attachmentIds` under strict per-session staging isolation:
    //    - Mobile CAN read thread-bound Desktop attachments via `attachment.read`.
    //    - Mobile MUST get `FORBIDDEN` if trying to hijack an unowned Desktop-staged attachment.
    let mobile = MobileRpcDispatcher::new(
        storage.clone(),
        scheduler.clone(),
        Arc::clone(transport.device_store()),
        MobileRpcConfig {
            instances: vec![AgentInstanceConfig::new("claude", "claude")],
            ..MobileRpcConfig::default()
        },
    );
    let mobile_peer = AuthenticatedPeer {
        connection_id: Uuid::new_v4(),
        device_id: DeviceId("11".repeat(32)),
        device_name: "Test iPhone".to_owned(),
        role: DeviceRole::Mobile,
        platform: DevicePlatform::Ios,
        channel: TransportChannel::Relay,
        protocol_version: 1,
        capabilities: Vec::new(),
    };

    // Mobile can read the thread-bound Desktop screenshot via `attachment.read`.
    let mobile_read_resp = mobile
        .dispatch(
            &mobile_peer,
            RpcRequest::new(
                "m1",
                shared::ATTACHMENT_READ,
                Some(
                    serde_json::to_value(AttachmentReadParams {
                        attachment_id: uploaded.attachment.id.clone(),
                        thread_id: Some(created.thread.id.clone()),
                    })
                    .expect("mobile read params"),
                ),
            ),
        )
        .await;
    match mobile_read_resp {
        RpcMessage::Success(ok) => {
            let parsed: AttachmentReadResult =
                serde_json::from_value(ok.result).expect("decode mobile attachment.read");
            assert_eq!(parsed.attachment.id, uploaded.attachment.id);
            assert_eq!(
                BASE64_STANDARD
                    .decode(parsed.data_base64.as_bytes())
                    .expect("decode b64"),
                png_bytes
            );
        }
        other => panic!(
            "expected mobile attachment.read to succeed on thread-bound image, got {other:?}"
        ),
    }

    // Desktop stages a brand-new attachment (`thread_id: None`) — Mobile must NOT read or hijack it.
    let desktop_staged: AttachmentUploadResult = call_ok(
        &desktop,
        shared::ATTACHMENT_UPLOAD,
        Some(
            serde_json::to_value(AttachmentUploadParams {
                data_base64: BASE64_STANDARD.encode(&png_bytes),
                file_name: Some("desktop-private.png".to_owned()),
                mime_type: Some("image/png".to_owned()),
                thread_id: None,
            })
            .expect("desktop staged params"),
        ),
    )
    .await;

    let mobile_hijack_read = mobile
        .dispatch(
            &mobile_peer,
            RpcRequest::new(
                "m1b",
                shared::ATTACHMENT_READ,
                Some(
                    serde_json::to_value(AttachmentReadParams {
                        attachment_id: desktop_staged.attachment.id.clone(),
                        thread_id: None,
                    })
                    .expect("hijack read params"),
                ),
            ),
        )
        .await;
    match mobile_hijack_read {
        RpcMessage::Failure(fail) => assert_eq!(fail.error.code, ErrorCode::Forbidden),
        other => {
            panic!("expected FORBIDDEN for mobile reading unowned staged attachment, got {other:?}")
        }
    }

    let mobile_create_resp = mobile
        .dispatch(
            &mobile_peer,
            RpcRequest::new(
                "m2",
                shared::THREAD_CREATE,
                Some(
                    serde_json::to_value(ThreadCreateParams {
                        kb_refs: Vec::new(),
                        command_id: CommandId(Uuid::new_v4().to_string()),
                        project_id: project.id,
                        worktree_id: None,
                        instance_id: "claude".to_owned(),
                        model_id: None,
                        effort: None,
                        permission_mode: PermissionMode::FullAccess,
                        plan_mode: Some(false),
                        text: "hello".to_owned(),
                        attachment_ids: vec![desktop_staged.attachment.id.clone()],
                        skill_refs: Vec::new(),
                    })
                    .expect("mobile create params"),
                ),
            ),
        )
        .await;
    match mobile_create_resp {
        RpcMessage::Failure(fail) => assert_eq!(fail.error.code, ErrorCode::Forbidden),
        other => {
            panic!(
                "expected FORBIDDEN for mobile thread.create hijacking unowned staged attachment, got {other:?}"
            )
        }
    }

    let mobile_run_resp = mobile
        .dispatch(
            &mobile_peer,
            RpcRequest::new(
                "m3",
                shared::RUN_START,
                Some(
                    serde_json::to_value(RunStartParams {
                        kb_refs: Vec::new(),
                        command_id: CommandId(Uuid::new_v4().to_string()),
                        thread_id: created.thread.id,
                        text: "hello".to_owned(),
                        instance_id: None,
                        model_id: None,
                        effort: None,
                        permission_mode: None,
                        plan_mode: None,
                        attachment_ids: vec![desktop_staged.attachment.id],
                        skill_refs: Vec::new(),
                    })
                    .expect("mobile run params"),
                ),
            ),
        )
        .await;
    match mobile_run_resp {
        RpcMessage::Failure(fail) => assert_eq!(fail.error.code, ErrorCode::Forbidden),
        other => panic!(
            "expected FORBIDDEN for mobile run.start hijacking unowned staged attachment, got {other:?}"
        ),
    }

    desktop.shutdown();
    mobile.shutdown().await;
    transport.shutdown(None).await;
    scheduler.shutdown().await;
    storage.shutdown().await.expect("shutdown storage");
}

// ---------------------------------------------------------------------------
// 4. Claude Multimodal `stream-json` & ACP Image Block + Fallback Unit Tests
// ---------------------------------------------------------------------------

#[test]
fn claude_and_acp_multimodal_payload_builders_match_wire_contracts() {
    let temp = TempDir::new().expect("tempdir");
    let png_bytes = sample_png(128, 64);
    let png_path = temp.path().join("att_demo.png");
    fs::write(&png_path, &png_bytes).expect("write png");
    let expected_b64 = BASE64_STANDARD.encode(&png_bytes);

    let att = TurnImageAttachment {
        meta: ImageAttachmentRef {
            id: AttachmentId("att_demo".to_owned()),
            mime_type: "image/png".to_owned(),
            file_name: "mockup.png".to_owned(),
            size_bytes: png_bytes.len() as u64,
            width: Some(128),
            height: Some(64),
        },
        path: png_path.clone(),
    };

    // Claude adapter reports handles_images() == true
    let claude = ClaudeAdapter::new();
    assert!(claude.handles_images());

    // Claude plain text -> exact string `"content"` (zero regression)
    let plain = build_user_message_json("hello world", &[]).expect("claude plain");
    assert_eq!(plain["type"], "user");
    assert_eq!(plain["message"]["role"], "user");
    assert_eq!(plain["message"]["content"], "hello world");

    // Claude text + image -> Anthropic content block array (image first, text second)
    let multimodal = build_user_message_json("Review this layout", std::slice::from_ref(&att))
        .expect("claude mm");
    let blocks = multimodal["message"]["content"]
        .as_array()
        .expect("content array");
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "image");
    assert_eq!(blocks[0]["source"]["type"], "base64");
    assert_eq!(blocks[0]["source"]["media_type"], "image/png");
    assert_eq!(blocks[0]["source"]["data"], expected_b64);
    assert_eq!(blocks[1]["type"], "text");
    assert_eq!(blocks[1]["text"], "Review this layout");

    // Claude pure-image (blank text) -> default concise prompt
    let image_only =
        build_user_message_json("   ", std::slice::from_ref(&att)).expect("claude img");
    let blocks_only = image_only["message"]["content"]
        .as_array()
        .expect("content array");
    assert_eq!(blocks_only.len(), 2);
    assert_eq!(blocks_only[1]["text"], DEFAULT_IMAGE_ONLY_PROMPT);

    // ACP `promptCapabilities.image == true` -> native ACP `image` block before `text` block
    let acp_img_blocks = build_acp_prompt_blocks("Inspect chart", std::slice::from_ref(&att), true)
        .expect("acp native image");
    assert_eq!(acp_img_blocks.len(), 2);
    assert_eq!(acp_img_blocks[0]["type"], "image");
    assert_eq!(acp_img_blocks[0]["mimeType"], "image/png");
    assert_eq!(acp_img_blocks[0]["data"], expected_b64);
    assert_eq!(acp_img_blocks[1]["type"], "text");
    assert_eq!(acp_img_blocks[1]["text"], "Inspect chart");

    // ACP `promptCapabilities.image == true` + empty text -> default prompt
    let acp_img_only =
        build_acp_prompt_blocks("", std::slice::from_ref(&att), true).expect("acp img only");
    assert_eq!(acp_img_only.len(), 2);
    assert_eq!(acp_img_only[0]["type"], "image");
    assert_eq!(acp_img_only[1]["text"], DEFAULT_IMAGE_ONLY_PROMPT);

    // ACP `promptCapabilities.image == false` -> fallback `[Attached image: <path> (<file_name>)]`
    let acp_fallback = build_acp_prompt_blocks("Inspect chart", std::slice::from_ref(&att), false)
        .expect("acp fallback");
    assert_eq!(acp_fallback.len(), 1);
    assert_eq!(acp_fallback[0]["type"], "text");
    let text = acp_fallback[0]["text"].as_str().expect("fallback text");
    assert!(text.contains("Inspect chart"));
    assert!(text.contains(&format!(
        "[Attached image: {} (mockup.png)]",
        png_path.display()
    )));

    // ACP empty attachments -> single plain text block
    let acp_plain = build_acp_prompt_blocks("plain text", &[], true).expect("acp plain");
    assert_eq!(
        acp_plain,
        vec![json!({ "type": "text", "text": "plain text" })]
    );
}

// ---------------------------------------------------------------------------
// 5. RunScheduler Direct Pure-Image Acceptance Check
// ---------------------------------------------------------------------------

#[tokio::test]
async fn scheduler_accepts_pure_image_run_and_projects_thread_item_without_local_paths() {
    let temp = TempDir::new().expect("tempdir");
    let db_path = temp.path().join("sched.db");
    let storage = StorageHandle::open(&db_path).expect("open db");
    let proj = storage
        .create_project(NewProject {
            id: None,
            root_path: temp.path().to_string_lossy().into_owned(),
            name: "Sched".to_owned(),
            created_at: None,
        })
        .await
        .expect("project");
    let thread = storage
        .create_thread(NewThread {
            id: None,
            project_id: proj.id,
            parent_thread_id: None,
            worktree_id: None,
            title: "T".to_owned(),
            default_agent_id: "vision".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("thread");

    let staged = storage
        .save_staging(
            sample_webp_vp8l(64, 64),
            Some("icon.webp".to_owned()),
            None,
            None,
        )
        .await
        .expect("stage webp");
    let committed = storage
        .commit_for_thread(vec![staged.id], thread.id.clone())
        .await
        .expect("commit");

    let (adapter, _recorded) = RecordingMockAdapter::new("vision", true);
    let registry = AgentRegistry::new();
    registry.register(adapter);
    let scheduler = RunScheduler::new(
        storage.clone(),
        CheckpointEngine::new(GitCli::new()),
        registry,
        SchedulerConfig {
            host_id: HostId("local".to_owned()),
            enable_checkpoints_by_default: false,
            ..SchedulerConfig::default()
        },
    );

    let mut req = StartRunRequest::new(thread.id.clone(), String::new());
    req.attachments = committed
        .into_iter()
        .map(|a| TurnImageAttachment {
            meta: a.meta,
            path: a.path,
        })
        .collect();
    let started = scheduler
        .start_run(req)
        .await
        .expect("start pure-image run");
    let report = timeout(
        Duration::from_secs(5),
        scheduler.wait_for_run(&started.run_id),
    )
    .await
    .expect("wait timeout")
    .expect("report");
    assert_eq!(report.status, RunStatus::Completed);

    let items = storage
        .list_thread_items(thread.id)
        .await
        .expect("list thread items");
    let user_item = items
        .iter()
        .find(|i| i.kind == pigcode_host::storage::ThreadItemKind::UserMessage)
        .expect("projected user item");
    assert!(user_item.text.contains("[Image: icon.webp]"));
    assert_eq!(user_item.payload["attachments"][0]["fileName"], "icon.webp");
    assert!(
        !user_item
            .payload
            .to_string()
            .contains(&temp.path().to_string_lossy().to_string())
    );

    scheduler.shutdown().await;
    storage.shutdown().await.expect("shutdown");
}

// ---------------------------------------------------------------------------
// 6. Live ACP Subprocess End-to-End Multimodal Test (image cap true vs false)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn acp_adapter_sends_image_blocks_when_supported_and_fallback_when_unsupported() {
    use pigcode_host::agents::acp::{AcpAdapter, catalog::resolve_executable};
    use pigcode_host::agents::{
        AgentInteractionHandler, ApprovalRequest, ApprovalResolution, CancelSignal,
        ExecutionPolicySnapshot, QuestionRequest, QuestionResolution,
    };
    use pigcode_protocol::RunId;
    use std::path::Path;

    struct DenyInteractions;
    impl AgentInteractionHandler for DenyInteractions {
        fn request_approval<'a>(
            &'a self,
            _request: ApprovalRequest,
        ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
            Box::pin(async { Ok(ApprovalResolution::denied("denied")) })
        }
        fn request_question<'a>(
            &'a self,
            _request: QuestionRequest,
        ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
            Box::pin(async { Ok(QuestionResolution::cancelled("cancelled")) })
        }
    }

    struct NoopSink;
    impl RunEventSink for NoopSink {
        fn emit<'a>(&'a self, _event: AgentEvent) -> BoxFuture<'a, Result<(), AgentError>> {
            Box::pin(async { Ok(()) })
        }
    }

    let Some(python) = ["python3", "python"]
        .into_iter()
        .find_map(|cand| resolve_executable(Path::new(cand), None))
    else {
        return;
    };

    let temp = TempDir::new().expect("tempdir");
    let script_path = temp.path().join("mock_acp_images.py");
    let log_vision = temp.path().join("vision_prompt.json");
    let log_text = temp.path().join("text_prompt.json");
    fs::write(
        &script_path,
        r#"import json, os, sys
supports_image = os.environ.get("MOCK_SUPPORTS_IMAGE") == "1"
log_file = os.environ["MOCK_PROMPT_LOG"]
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "promptCapabilities": {"image": supports_image}
                }
            }
        }
        print(json.dumps(resp), flush=True)
    elif method == "session/new":
        resp = {"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "acp-img-sess"}}
        print(json.dumps(resp), flush=True)
    elif method == "session/prompt":
        with open(log_file, "w", encoding="utf-8") as f:
            json.dump(msg["params"]["prompt"], f)
        resp = {"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}}
        print(json.dumps(resp), flush=True)
    elif req_id is not None:
        resp = {"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": "not found"}}
        print(json.dumps(resp), flush=True)
"#,
    )
    .expect("write mock acp script");

    let png_bytes = sample_png(48, 24);
    let png_path = temp.path().join("att_acp.png");
    fs::write(&png_path, &png_bytes).expect("write png");
    let expected_b64 = BASE64_STANDARD.encode(&png_bytes);
    let att = TurnImageAttachment {
        meta: ImageAttachmentRef {
            id: AttachmentId("att_acp".to_owned()),
            mime_type: "image/png".to_owned(),
            file_name: "acp-ui.png".to_owned(),
            size_bytes: png_bytes.len() as u64,
            width: Some(48),
            height: Some(24),
        },
        path: png_path.clone(),
    };

    let adapter = AcpAdapter::new();
    assert!(adapter.handles_images());

    // Case A: promptCapabilities.image == true -> emits native ACP image block before text block
    {
        let mut launch_cfg = AgentLaunchConfig {
            instance_id: Some("acp-vision".to_owned()),
            binary_path: Some(python.clone()),
            launch_args: vec!["-u".to_owned(), script_path.to_string_lossy().into_owned()],
            ..AgentLaunchConfig::default()
        };
        launch_cfg
            .env
            .insert("MOCK_SUPPORTS_IMAGE".to_owned(), "1".to_owned());
        launch_cfg.env.insert(
            "MOCK_PROMPT_LOG".to_owned(),
            log_vision.to_string_lossy().into_owned(),
        );

        let handle = adapter
            .create_session(CreateSessionRequest {
                host_session_id: "hs_1".to_owned(),
                thread_id: ThreadId("th_acp_1".to_owned()),
                cwd: temp.path().to_path_buf(),
                resume_native_session_id: None,
                fork_session: false,
                policy: ExecutionPolicySnapshot::default(),
                launch_config: launch_cfg,
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: String::new(),
            })
            .await
            .expect("create vision acp session");

        let (_ctrl, cancel) = CancelSignal::channel();
        let _outcome = adapter
            .send(
                SendTurnRequest {
                    session_id: handle.session_id.clone(),
                    host_session_id: "hs_1".to_owned(),
                    native_session_id: handle.native_session_id,
                    thread_id: ThreadId("th_acp_1".to_owned()),
                    run_id: RunId("run_acp_1".to_owned()),
                    cwd: temp.path().to_path_buf(),
                    prompt: "Analyze screenshot".to_owned(),
                    attachments: vec![att.clone()],
                    skill_refs: Vec::new(),
                    policy: ExecutionPolicySnapshot::default(),
                    mcp_endpoint: None,
                    compiled_mcp: Vec::new(),
                    claude_settings_json: None,
                    capabilities_fingerprint: String::new(),
                    cancel,
                    interactions: Arc::new(DenyInteractions),
                },
                Arc::new(NoopSink),
            )
            .await
            .expect("send vision acp turn");
        adapter.dispose(&handle.session_id).await.expect("dispose");

        let captured: Value =
            serde_json::from_str(&fs::read_to_string(&log_vision).expect("read vision log"))
                .expect("parse vision prompt");
        let blocks = captured.as_array().expect("prompt blocks");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "image");
        assert_eq!(blocks[0]["mimeType"], "image/png");
        assert_eq!(blocks[0]["data"], expected_b64);
        assert_eq!(blocks[1]["type"], "text");
        assert_eq!(blocks[1]["text"], "Analyze screenshot");
    }

    // Case B: promptCapabilities.image == false -> appends `[Attached image: <path> (<file_name>)]`
    {
        let mut launch_cfg = AgentLaunchConfig {
            instance_id: Some("acp-text".to_owned()),
            binary_path: Some(python),
            launch_args: vec!["-u".to_owned(), script_path.to_string_lossy().into_owned()],
            ..AgentLaunchConfig::default()
        };
        launch_cfg
            .env
            .insert("MOCK_SUPPORTS_IMAGE".to_owned(), "0".to_owned());
        launch_cfg.env.insert(
            "MOCK_PROMPT_LOG".to_owned(),
            log_text.to_string_lossy().into_owned(),
        );

        let handle = adapter
            .create_session(CreateSessionRequest {
                host_session_id: "hs_2".to_owned(),
                thread_id: ThreadId("th_acp_2".to_owned()),
                cwd: temp.path().to_path_buf(),
                resume_native_session_id: None,
                fork_session: false,
                policy: ExecutionPolicySnapshot::default(),
                launch_config: launch_cfg,
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: String::new(),
            })
            .await
            .expect("create text acp session");

        let (_ctrl, cancel) = CancelSignal::channel();
        let _outcome = adapter
            .send(
                SendTurnRequest {
                    session_id: handle.session_id.clone(),
                    host_session_id: "hs_2".to_owned(),
                    native_session_id: handle.native_session_id,
                    thread_id: ThreadId("th_acp_2".to_owned()),
                    run_id: RunId("run_acp_2".to_owned()),
                    cwd: temp.path().to_path_buf(),
                    prompt: "Fallback test".to_owned(),
                    attachments: vec![att],
                    skill_refs: Vec::new(),
                    policy: ExecutionPolicySnapshot::default(),
                    mcp_endpoint: None,
                    compiled_mcp: Vec::new(),
                    claude_settings_json: None,
                    capabilities_fingerprint: String::new(),
                    cancel,
                    interactions: Arc::new(DenyInteractions),
                },
                Arc::new(NoopSink),
            )
            .await
            .expect("send text acp turn");
        adapter.dispose(&handle.session_id).await.expect("dispose");

        let captured: Value =
            serde_json::from_str(&fs::read_to_string(&log_text).expect("read text log"))
                .expect("parse text prompt");
        let blocks = captured.as_array().expect("prompt blocks");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["type"], "text");
        let text = blocks[0]["text"].as_str().expect("fallback text");
        assert!(text.contains("Fallback test"));
        assert!(text.contains(&format!(
            "[Attached image: {} (acp-ui.png)]",
            png_path.display()
        )));
    }
}
