//! Comprehensive Slice 2B Knowledge Base end-to-end integration tests (`pigcode-host`):
//!
//! 1. Desktop full KB lifecycle (`kb.create`, zero-intrusion `kb.register`, `kb.unregister`
//!    safety guard, `kb.configure`, `kb.mountProject`/`kb.unmountProject`, `kb.reindex`,
//!    `kb.importExternal` Slice 7 boundary, physical `<profileDir>/kb/<kb-id>/` isolation,
//!    `PRAGMA user_version = 1` invariant).
//! 2. Full Desktop CRUD, wikilink rename auto-refactor, optimistic concurrency `CONFLICT` with
//!    structured `KbConflictDetail`, zstd history diff & single/batch rollback, trash/restore/purge,
//!    strong-typed `NoteType` + declarative `DataView` (saved & ad-hoc), graph/backlinks/outlinks,
//!    CJK/English search, templates/daily/bookmarks, session distill, and 64 KiB chunked assets.
//! 3. Mobile full role-security matrix (all 8 `desktop_only` methods -> `FORBIDDEN`, `kb.list` &
//!    `kb.changed` `rootPath == None` redaction, path traversal/symlink escape/`.git`/`.pigcode-kb`
//!    rejection, and full Mobile 1:1 read/edit/search/graph/views/history/trash/chunked-assets).
//! 4. Real-time `kb.noteChanged` & `kb.schemaChanged` delivery on Desktop/Mobile edits and external
//!    filesystem edits (with self-write echo suppression and `kb.unsubscribe` filtering).
//! 5. Built-in read-only MCP tools (`kb_list`, `kb_search`, `kb_read_note`, `kb_graph_neighbors`,
//!    `kb_query_view`) via real loopback HTTP `McpBridge` verifying strict per-run same-host
//!    project visibility (`global_enabled == 1` OR mounted to `thread.project_id`) and auto-approval.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper::{Method, Request, header};
use hyper_util::rt::TokioIo;
use pigcode_host::agents::adapter::{
    AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentFeatures,
    AgentLaunchConfig, AgentSlashCommand, BoxFuture, CancelSignal, CreateSessionRequest,
    RunEventSink, SendTurnRequest, TurnOutcome,
};
use pigcode_host::agents::approval::is_auto_approved_tool;
use pigcode_host::agents::mcp_bridge::{McpBridgeEndpoint, ToolCallContext};
use pigcode_host::agents::scheduler::StartRunRequest;
use pigcode_host::kb::{
    BUILTIN_TOOL_KB_DELETE_NOTE, BUILTIN_TOOL_KB_PROPOSE_BATCH, BUILTIN_TOOL_KB_RENAME_NOTE,
    BUILTIN_TOOL_KB_UPSERT_SCHEMA, BUILTIN_TOOL_KB_WRITE_NOTE, KB_ASSET_MAX_CHUNK_BYTES,
    sha256_hex,
};
use pigcode_host::storage::{
    CURRENT_SCHEMA_VERSION, NewAgentSession, NewRun, NewThread, NewThreadEvent,
};
use pigcode_host::transport::AuthenticatedPeer;
use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
use pigcode_protocol::domain::{
    AgentModelOption, ApprovalDecision, DeviceId, DevicePlatform, DeviceRole, HostEvent,
    PendingRequestKind, PendingRequestView, PermissionMode, RunId, RunStatus, ThreadEventPayload,
    ThreadId,
};
use pigcode_protocol::kb::{
    KB_SCHEMA_VERSION, KbAgentPolicy, KbAssetReadChunkParams, KbAssetReadChunkResult,
    KbAssetUploadChunkParams, KbAssetUploadChunkResult, KbBookmarkItem, KbBookmarksListParams,
    KbBookmarksListResult, KbBookmarksSetParams, KbBookmarksSetResult, KbChangedParams,
    KbConfigureParams, KbConfigureResult, KbConflictDetail, KbCreateParams, KbCreateResult,
    KbDailyOpenParams, KbDailyOpenResult, KbDataView, KbDistillCommitParams, KbDistillCommitResult,
    KbDistillPreviewParams, KbDistillPreviewResult, KbFieldDef, KbFieldKind, KbFilterExpr,
    KbFilterOp, KbGraphGlobalParams, KbGraphLocalParams, KbGraphResult, KbHistoryDiffParams,
    KbHistoryDiffResult, KbHistoryListParams, KbHistoryListResult, KbHistoryRestoreParams,
    KbHistoryRestoreResult, KbImportExternalParams, KbImportExternalResult, KbImportSourceKind,
    KbLinksBacklinksParams, KbLinksBacklinksResult, KbLinksOutlinksParams, KbLinksOutlinksResult,
    KbListParams, KbListResult, KbMountProjectParams, KbMountProjectResult, KbNoteChangeKind,
    KbNoteChangedParams, KbNoteCreateParams, KbNoteCreateResult, KbNoteDeleteParams,
    KbNoteDeleteResult, KbNoteReadParams, KbNoteReadResult, KbNoteRenameParams, KbNoteRenameResult,
    KbNoteRestoreParams, KbNoteRestoreResult, KbNoteType, KbNoteUpdateParams, KbNoteUpdateResult,
    KbRegisterParams, KbRegisterResult, KbReindexParams, KbReindexResult, KbSchemaChangeKind,
    KbSchemaChangedParams, KbSearchParams, KbSearchQuery, KbSearchResult, KbSelectOption,
    KbSnapshotReason, KbSortDirection, KbSortRule, KbSubscribeParams, KbSubscribeResult,
    KbTemplateApplyParams, KbTemplateApplyResult, KbTemplateListParams, KbTemplateListResult,
    KbTrashListParams, KbTrashListResult, KbTrashPurgeParams, KbTrashPurgeResult, KbTreeParams,
    KbTreeResult, KbTypeListParams, KbTypeListResult, KbTypeUpsertParams, KbTypeUpsertResult,
    KbUnmountProjectParams, KbUnmountProjectResult, KbUnregisterParams, KbUnregisterResult,
    KbUnsubscribeParams, KbUnsubscribeResult, KbViewLayout, KbViewListParams, KbViewListResult,
    KbViewQueryParams, KbViewQueryResult, KbViewSource, KbViewUpsertParams, KbViewUpsertResult,
};
use pigcode_protocol::methods::{
    ProjectAddParams, ProjectAddResult, RunRespondApprovalResult, desktop_only, notifications,
    shared,
};
use pigcode_protocol::pairing::TransportChannel;
use pigcode_protocol::rpc::{ErrorCode, RpcError, RpcMessage, RpcRequest};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio::time::timeout;
use uuid::Uuid;

#[path = "kb_e2e_loop/recovery.rs"]
mod recovery;
#[path = "kb_e2e_loop/setup.rs"]
mod setup;
#[path = "kb_e2e_loop/turns.rs"]
mod turns;

// ---------------------------------------------------------------------------
// Test Helpers
// ---------------------------------------------------------------------------

async fn boot_test_host(profile_dir: &Path) -> HostRuntime {
    let mut cfg = HostConfig::local_default();
    cfg.profile_dir = profile_dir.to_path_buf();
    cfg.db_path = Some(profile_dir.join("pigcode.db"));
    cfg.lan_port = None;

    let mut opts = HostStartOptions::new(cfg);
    opts.lan_config_override = Some(None);
    opts.orphan_sweep_grace = Duration::from_millis(50);
    opts.shutdown_grace = Duration::from_millis(200);
    opts.mobile_delta_throttle_window = Duration::from_millis(10);

    HostRuntime::start_with_options(opts)
        .await
        .expect("start HostRuntime for KB E2E test")
}

async fn desktop_call<P: Serialize, R: DeserializeOwned>(
    host: &HostRuntime,
    method: &str,
    params: &P,
) -> Result<R, RpcError> {
    let req = RpcRequest::new(
        format!("req_{}", Uuid::new_v4().simple()),
        method,
        Some(serde_json::to_value(params).expect("encode desktop params")),
    );
    let resp = host
        .role_dispatcher()
        .expect("role_dispatcher")
        .dispatch_local(req)
        .await;
    match resp {
        RpcMessage::Success(ok) => {
            Ok(serde_json::from_value(ok.result).expect("decode desktop RPC result"))
        }
        RpcMessage::Failure(fail) => Err(fail.error),
        RpcMessage::Request(_) | RpcMessage::Notification(_) => {
            panic!("unexpected RPC envelope from dispatch_local")
        }
    }
}

async fn mobile_call<P: Serialize, R: DeserializeOwned>(
    host: &HostRuntime,
    peer: &AuthenticatedPeer,
    method: &str,
    params: &P,
) -> Result<R, RpcError> {
    let req = RpcRequest::new(
        format!("mreq_{}", Uuid::new_v4().simple()),
        method,
        Some(serde_json::to_value(params).expect("encode mobile params")),
    );
    let resp = host
        .mobile_rpc()
        .expect("mobile_rpc")
        .dispatch(peer, req)
        .await;
    match resp {
        RpcMessage::Success(ok) => {
            Ok(serde_json::from_value(ok.result).expect("decode mobile RPC result"))
        }
        RpcMessage::Failure(fail) => Err(fail.error),
        RpcMessage::Request(_) | RpcMessage::Notification(_) => {
            panic!("unexpected RPC envelope from mobile dispatch")
        }
    }
}

fn make_mobile_peer(name: &str) -> AuthenticatedPeer {
    AuthenticatedPeer {
        connection_id: Uuid::new_v4(),
        device_id: DeviceId(format!("dev_mob_{name}")),
        device_name: format!("Test Mobile {name}"),
        role: DeviceRole::Mobile,
        platform: DevicePlatform::Ios,
        channel: TransportChannel::Lan,
        protocol_version: pigcode_protocol::PROTOCOL_VERSION,
        capabilities: Vec::new(),
    }
}

async fn mcp_post_json(endpoint: &McpBridgeEndpoint, body: &Value) -> Value {
    let (status, raw) = mcp_post(endpoint, body).await;
    assert_eq!(status, hyper::StatusCode::OK);
    serde_json::from_slice(&raw).expect("parse MCP JSON-RPC response")
}

async fn mcp_post(endpoint: &McpBridgeEndpoint, body: &Value) -> (hyper::StatusCode, Bytes) {
    let stream = TcpStream::connect(endpoint.addr)
        .await
        .expect("connect to MCP bridge");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = http1::handshake(io).await.expect("HTTP/1.1 handshake");
    tokio::spawn(async move {
        let _done = conn.await;
    });

    let host_header = format!("127.0.0.1:{}", endpoint.addr.port());
    let payload = serde_json::to_vec(body).expect("serialize MCP JSON-RPC body");
    let req = Request::builder()
        .method(Method::POST)
        .uri(&endpoint.path)
        .header(header::HOST, host_header)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(payload)))
        .expect("build MCP HTTP request");

    let resp = sender.send_request(req).await.expect("send MCP request");
    let status = resp.status();
    let raw = resp
        .into_body()
        .collect()
        .await
        .expect("read MCP body")
        .to_bytes();
    (status, raw)
}

// ---------------------------------------------------------------------------
// Test 1: Desktop Full KB Lifecycle, CRUD, Refactor, Conflict, Views, Graph,
//         History, Trash, Templates/Daily/Bookmarks, Distill & Chunked Assets
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kb_desktop_full_lifecycle_crud_refactor_conflict_views_graph_and_assets() {
    let profile_dir = TempDir::new().expect("profile dir");
    let workspace_dir = TempDir::new().expect("workspace dir");
    let mut host = boot_test_host(profile_dir.path()).await;

    // Invariant: pigcode.db stays strictly at PRAGMA user_version = 1.
    let pragmas = host
        .storage()
        .expect("storage")
        .inspect_pragmas()
        .await
        .expect("inspect pragmas");
    assert_eq!(pragmas.user_version as u32, CURRENT_SCHEMA_VERSION);
    assert_eq!(CURRENT_SCHEMA_VERSION, 1);

    // 1. Zero-intrusion registration of an existing plain Markdown directory.
    let legacy_dir = workspace_dir.path().join("legacy-docs");
    fs::create_dir_all(legacy_dir.join("guides")).expect("mkdir legacy");
    let legacy_content = "# 现有项目文档\n\n保持零侵入，绝不改写旧文件。\n";
    let legacy_file = legacy_dir.join("guides/readme.md");
    fs::write(&legacy_file, legacy_content).expect("write legacy.md");

    let reg: KbRegisterResult = desktop_call(
        &host,
        desktop_only::KB_REGISTER,
        &KbRegisterParams {
            root_path: legacy_dir.display().to_string(),
            name: Some("Legacy Docs".to_owned()),
            description: Some("Existing docs folder".to_owned()),
            global_enabled: Some(false),
            default_agent_policy: Some(KbAgentPolicy::ReadOnly),
            trash_retention_days: Some(30),
        },
    )
    .await
    .expect("register existing dir");
    assert!(
        !reg.kb.has_meta_layer,
        "zero-intrusion must not create .pigcode-kb"
    );
    assert!(reg.kb.root_path.is_some());
    assert_eq!(reg.kb.note_count, 1);
    assert!(
        !legacy_dir.join(".pigcode-kb").exists(),
        ".pigcode-kb must not exist after register/scan"
    );
    assert_eq!(
        fs::read_to_string(&legacy_file).expect("read legacy"),
        legacy_content,
        "existing markdown file must remain byte-exact untouched"
    );

    // Physical isolation: index lives under <profileDir>/kb/<kb-id>/index.sqlite.
    let isolated_index = profile_dir
        .path()
        .join("kb")
        .join(&reg.kb.id.0)
        .join("index.sqlite");
    assert!(
        isolated_index.is_file(),
        "per-KB isolated index.sqlite must exist under <profileDir>/kb/<kb-id>/"
    );

    // Unregister safety guard: deleteFiles=true with mismatched confirmName MUST fail!
    let bad_unreg = desktop_call::<_, KbUnregisterResult>(
        &host,
        desktop_only::KB_UNREGISTER,
        &KbUnregisterParams {
            kb_id: reg.kb.id.clone(),
            delete_files: true,
            confirm_name: Some("Wrong Name".to_owned()),
        },
    )
    .await
    .expect_err("deleteFiles without exact confirmName must fail");
    assert_eq!(bad_unreg.code, ErrorCode::InvalidParams);
    assert!(legacy_file.is_file());

    // Default unregister (deleteFiles=false) preserves disk files and cleans host-private dir.
    let unreg: KbUnregisterResult = desktop_call(
        &host,
        desktop_only::KB_UNREGISTER,
        &KbUnregisterParams {
            kb_id: reg.kb.id.clone(),
            delete_files: false,
            confirm_name: None,
        },
    )
    .await
    .expect("unregister legacy");
    assert!(unreg.unregistered);
    assert!(!unreg.deleted_files);
    assert!(
        legacy_file.is_file(),
        "disk files must be preserved on default unregister"
    );
    assert!(
        !profile_dir.path().join("kb").join(&reg.kb.id.0).exists(),
        "host-private KB data dir must be removed on unregister"
    );

    // 2. Create a new structured KB and mount onto a project.
    let kb_root = workspace_dir.path().join("eng-kb");
    let created: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "工程架构知识库".to_owned(),
            root_path: Some(kb_root.display().to_string()),
            description: Some("Engineering ADRs and runbooks".to_owned()),
            global_enabled: Some(false),
            default_agent_policy: Some(KbAgentPolicy::ReadOnly),
            trash_retention_days: Some(30),
        },
    )
    .await
    .expect("kb.create");
    let kb_id = created.kb.id.clone();
    assert!(created.kb.has_meta_layer);
    assert!(kb_root.join(".pigcode-kb/manifest.json").is_file());

    let proj_dir = workspace_dir.path().join("proj-main");
    fs::create_dir_all(&proj_dir).expect("mkdir proj");
    let proj: ProjectAddResult = desktop_call(
        &host,
        desktop_only::PROJECT_ADD,
        &ProjectAddParams {
            root_path: proj_dir.display().to_string(),
            name: Some("Main Repo".to_owned()),
        },
    )
    .await
    .expect("project.add");

    let mounted: KbMountProjectResult = desktop_call(
        &host,
        desktop_only::KB_MOUNT_PROJECT,
        &KbMountProjectParams {
            kb_id: kb_id.clone(),
            project_id: proj.project.id.clone(),
            agent_policy_override: Some(KbAgentPolicy::ApprovalWrite),
        },
    )
    .await
    .expect("kb.mountProject");
    assert_eq!(
        mounted.mount.agent_policy_override,
        Some(KbAgentPolicy::ApprovalWrite)
    );
    assert_eq!(mounted.kb.mounted_projects.len(), 1);

    // Configure & Reindex & Slice 7 importExternal boundary.
    let configured: KbConfigureResult = desktop_call(
        &host,
        desktop_only::KB_CONFIGURE,
        &KbConfigureParams {
            kb_id: kb_id.clone(),
            name: None,
            description: Some("Updated engineering KB".to_owned()),
            global_enabled: None,
            default_agent_policy: None,
            trash_retention_days: Some(45),
            manifest: None,
        },
    )
    .await
    .expect("kb.configure");
    assert_eq!(configured.kb.trash_retention_days, 45);

    // Verify Slice 7 `kb.importExternal` rejects overlapping source/target cleanly (full 2,200-note
    // zero-mutation + perf suite runs in `kb_slice7_import_external_2200_notes_zero_mutation_and_perf_regression`).
    let import_overlap_err = desktop_call::<_, Value>(
        &host,
        desktop_only::KB_IMPORT_EXTERNAL,
        &KbImportExternalParams {
            source_path: legacy_dir.display().to_string(),
            source_kind: KbImportSourceKind::MarkdownFolder,
            target_name: "Imported".to_owned(),
            target_root_path: Some(legacy_dir.join("nested-target").display().to_string()),
            global_enabled: None,
            default_agent_policy: None,
        },
    )
    .await
    .expect_err("overlapping targetRootPath inside sourcePath MUST be rejected");
    assert_eq!(import_overlap_err.code, ErrorCode::InvalidParams);

    // 3. Upsert NoteType (`adr`) and Declarative DataView (`adr-board`).
    let adr_type = KbNoteType {
        schema_version: KB_SCHEMA_VERSION,
        slug: "adr".to_owned(),
        name: "架构决策 (ADR)".to_owned(),
        icon: Some("scale".to_owned()),
        color: Some("amber".to_owned()),
        default_folder: Some("adr".to_owned()),
        default_template: Some("adr".to_owned()),
        fields: vec![
            KbFieldDef {
                key: "status".to_owned(),
                label: "状态".to_owned(),
                kind: KbFieldKind::Select,
                required: true,
                multiple: false,
                default_value: Some(json!("proposed")),
                options: vec![
                    KbSelectOption {
                        value: "proposed".to_owned(),
                        label: "提议中".to_owned(),
                        color: Some("zinc".to_owned()),
                    },
                    KbSelectOption {
                        value: "accepted".to_owned(),
                        label: "已采纳".to_owned(),
                        color: Some("emerald".to_owned()),
                    },
                    KbSelectOption {
                        value: "deprecated".to_owned(),
                        label: "已废弃".to_owned(),
                        color: Some("rose".to_owned()),
                    },
                ],
                target_types: Vec::new(),
                description: None,
            },
            KbFieldDef {
                key: "related".to_owned(),
                label: "关联笔记".to_owned(),
                kind: KbFieldKind::Relation,
                required: false,
                multiple: true,
                default_value: None,
                options: Vec::new(),
                target_types: vec!["adr".to_owned()],
                description: None,
            },
        ],
    };
    let type_up: KbTypeUpsertResult = desktop_call(
        &host,
        shared::KB_TYPE_UPSERT,
        &KbTypeUpsertParams {
            kb_id: kb_id.clone(),
            note_type: adr_type,
        },
    )
    .await
    .expect("kb.type.upsert");
    assert_eq!(type_up.note_type.slug, "adr");

    let type_list: KbTypeListResult = desktop_call(
        &host,
        shared::KB_TYPE_LIST,
        &KbTypeListParams {
            kb_id: kb_id.clone(),
        },
    )
    .await
    .expect("kb.type.list");
    assert_eq!(type_list.types.len(), 1);

    let adr_view = KbDataView {
        schema_version: KB_SCHEMA_VERSION,
        slug: "adr-board".to_owned(),
        name: "ADR 状态看板".to_owned(),
        layout: KbViewLayout::Board,
        source: KbViewSource {
            note_types: vec!["adr".to_owned()],
            folder_prefix: None,
            tags: Vec::new(),
        },
        filter: Some(KbFilterExpr::Condition {
            field: "status".to_owned(),
            cmp: KbFilterOp::Neq,
            value: Some(json!("deprecated")),
        }),
        sort: vec![KbSortRule {
            field: "$title".to_owned(),
            dir: KbSortDirection::Asc,
        }],
        group_by: Some("status".to_owned()),
        columns: vec![
            "$title".to_owned(),
            "status".to_owned(),
            "$backlink_count".to_owned(),
        ],
    };
    let view_up: KbViewUpsertResult = desktop_call(
        &host,
        shared::KB_VIEW_UPSERT,
        &KbViewUpsertParams {
            kb_id: kb_id.clone(),
            expected_view: None,
            create_only: Some(true),
            view: adr_view,
        },
    )
    .await
    .expect("kb.view.upsert");
    assert_eq!(view_up.view.slug, "adr-board");
    // Creation and update conditions are checked under the same library lock.
    let mut stale = view_up.view.clone();
    stale.name = "旧定义".into();
    for (expected, create_only) in [(None, Some(true)), (Some(Box::new(stale.clone())), None)] {
        let err = desktop_call::<_, KbViewUpsertResult>(
            &host,
            shared::KB_VIEW_UPSERT,
            &KbViewUpsertParams {
                kb_id: kb_id.clone(),
                view: stale.clone(),
                expected_view: expected,
                create_only,
            },
        )
        .await
        .expect_err("cannot overwrite from a stale editor");
        assert_eq!(err.code, ErrorCode::Conflict);
    }
    let current: KbViewListResult = desktop_call(
        &host,
        shared::KB_VIEW_LIST,
        &KbViewListParams {
            kb_id: kb_id.clone(),
        },
    )
    .await
    .unwrap();
    assert!(current.views.contains(&view_up.view));

    // 4. Create structured notes with wikilinks, tags, anchors, and ghost link.
    let mut adr_props = BTreeMap::new();
    adr_props.insert("status".to_owned(), json!("accepted"));
    let adr_note: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id:None,
            kb_id: kb_id.clone(),
            rel_path: "adr/0003-kb-format.md".to_owned(),
            title: Some("Pigcode 自有结构化格式".to_owned()),
            note_type: Some("adr".to_owned()),
            body: "# Pigcode 自有结构化格式\n\n## 核心决策\n\n本地目录为事实源。 ^core-fact\n\n关联未创建目标 [[future-sync-spec]]。\n".to_owned(),
            properties: Some(adr_props),
            tags: vec!["architecture/kb".to_owned()],
            aliases: vec!["KB格式".to_owned()],
            source: None,
        },
    )
    .await
    .expect("create adr note");
    assert!(
        adr_note
            .note
            .summary
            .note_id
            .as_deref()
            .is_some_and(|id| id.starts_with("nt_"))
    );
    assert_eq!(adr_note.note.summary.revision, 1);

    let mut overview_props = BTreeMap::new();
    overview_props.insert("status".to_owned(), json!("proposed"));
    overview_props.insert(
        "related".to_owned(),
        json!([adr_note.note.summary.note_id.clone().expect("note_id")]),
    );
    let overview_note: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "engineering/overview.md".to_owned(),
            title: Some("系统总览".to_owned()),
            note_type: Some("adr".to_owned()),
            body: "# 系统总览\n\n核心参考 [[0003-kb-format|ADR-0003]]。\n".to_owned(),
            properties: Some(overview_props),
            tags: vec!["architecture".to_owned()],
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("create overview note");
    assert_eq!(overview_note.note.summary.revision, 1);

    // Anchor section read (#heading and ^block-id).
    let heading_sec: KbNoteReadResult = desktop_call(
        &host,
        shared::KB_NOTE_READ,
        &KbNoteReadParams {
            kb_id: kb_id.clone(),
            rel_path: Some("adr/0003-kb-format.md".to_owned()),
            note_key: None,
            anchor: Some("#核心决策".to_owned()),
        },
    )
    .await
    .expect("read heading anchor");
    assert!(heading_sec.note.body.contains("本地目录为事实源"));

    let block_sec: KbNoteReadResult = desktop_call(
        &host,
        shared::KB_NOTE_READ,
        &KbNoteReadParams {
            kb_id: kb_id.clone(),
            rel_path: Some("adr/0003-kb-format.md".to_owned()),
            note_key: None,
            anchor: Some("^core-fact".to_owned()),
        },
    )
    .await
    .expect("read block anchor");
    assert!(block_sec.note.body.contains("^core-fact"));

    // 5. Optimistic concurrency update + CONFLICT with structured KbConflictDetail.
    let updated: KbNoteUpdateResult = desktop_call(
        &host,
        shared::KB_NOTE_UPDATE,
        &KbNoteUpdateParams {
            receipt_id:None,
            kb_id: kb_id.clone(),
            rel_path: "adr/0003-kb-format.md".to_owned(),
            base_revision: 1,
            raw_content: None,
            body: Some("# Pigcode 自有结构化格式\n\n## 核心决策\n\n本地目录为事实源（v2）。 ^core-fact\n\n关联 [[future-sync-spec]]。\n".to_owned()),
            properties: None,
            note_type: None,
            expected_sha256: None,
            snapshot_reason: Some(KbSnapshotReason::Manual),
        },
    )
    .await
    .expect("update note to rev 2");
    assert_eq!(updated.note.summary.revision, 2);
    assert!(updated.snapshot_id.is_some());

    let conflict_err = desktop_call::<_, KbNoteUpdateResult>(
        &host,
        shared::KB_NOTE_UPDATE,
        &KbNoteUpdateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "adr/0003-kb-format.md".to_owned(),
            base_revision: 1, // stale!
            raw_content: None,
            body: Some("stale overwrite".to_owned()),
            properties: None,
            note_type: None,
            expected_sha256: None,
            snapshot_reason: None,
        },
    )
    .await
    .expect_err("stale baseRevision must return CONFLICT");
    assert_eq!(conflict_err.code, ErrorCode::Conflict);
    let conflict_detail: KbConflictDetail = serde_json::from_value(
        conflict_err
            .details
            .expect("CONFLICT must attach KbConflictDetail"),
    )
    .expect("parse KbConflictDetail");
    assert_eq!(conflict_detail.expected_revision, 1);
    assert_eq!(conflict_detail.current_revision, 2);
    assert!(conflict_detail.remote_note.body.contains("v2"));

    // 6. History diff & restore, then Rename with backlink auto-refactor & atomic batch rollback.
    let hist_list: KbHistoryListResult = desktop_call(
        &host,
        shared::KB_HISTORY_LIST,
        &KbHistoryListParams {
            kb_id: kb_id.clone(),
            note_key: None,
            rel_path: Some("adr/0003-kb-format.md".to_owned()),
            batch_group_id: None,
            limit: Some(10),
        },
    )
    .await
    .expect("kb.history.list");
    assert!(!hist_list.snapshots.is_empty());

    let diff_res: KbHistoryDiffResult = desktop_call(
        &host,
        shared::KB_HISTORY_DIFF,
        &KbHistoryDiffParams {
            kb_id: kb_id.clone(),
            snapshot_id: hist_list.snapshots[0].id.clone(),
            against_snapshot_id: None,
        },
    )
    .await
    .expect("kb.history.diff");
    assert!(diff_res.unified_diff.contains("v2"));
    assert!(diff_res.snapshot_content.contains("本地目录为事实源"));

    let bm_set: KbBookmarksSetResult = desktop_call(
        &host,
        shared::KB_BOOKMARKS_SET,
        &KbBookmarksSetParams {
            changed_note: None,
            kb_id: kb_id.clone(),
            items: vec![KbBookmarkItem {
                target: "adr/0003-kb-format.md".to_owned(),
                kind: "note".to_owned(),
                title: Some("KB Format".to_owned()),
                group: Some("Core".to_owned()),
            }],
        },
    )
    .await
    .expect("kb.bookmarks.set");
    assert_eq!(bm_set.items.len(), 1);

    let renamed: KbNoteRenameResult = desktop_call(
        &host,
        shared::KB_NOTE_RENAME,
        &KbNoteRenameParams {
            kb_id: kb_id.clone(),
            from_rel_path: "adr/0003-kb-format.md".to_owned(),
            to_rel_path: "decisions/0003-structured-kb.md".to_owned(),
            base_revision: Some(2),
            update_links: Some(true),
        },
    )
    .await
    .expect("kb.note.rename");
    assert_eq!(
        renamed.note.summary.rel_path,
        "decisions/0003-structured-kb.md"
    );
    assert!(renamed.updated_backlinks >= 1);
    assert!(
        renamed
            .affected_paths
            .contains(&"engineering/overview.md".to_owned())
    );
    let batch_group_id = renamed.batch_group_id.clone().expect("batchGroupId");

    let bm_list: KbBookmarksListResult = desktop_call(
        &host,
        shared::KB_BOOKMARKS_LIST,
        &KbBookmarksListParams {
            kb_id: kb_id.clone(),
        },
    )
    .await
    .expect("kb.bookmarks.list");
    let mut moved_bookmark = bm_set.items[0].clone();
    moved_bookmark
        .target
        .clone_from(&renamed.note.summary.rel_path);
    assert_eq!(bm_list.items, vec![moved_bookmark]);

    let overview_after_rename: KbNoteReadResult = desktop_call(
        &host,
        shared::KB_NOTE_READ,
        &KbNoteReadParams {
            kb_id: kb_id.clone(),
            rel_path: Some("engineering/overview.md".to_owned()),
            note_key: None,
            anchor: None,
        },
    )
    .await
    .expect("read overview after rename");
    assert!(
        overview_after_rename
            .note
            .body
            .contains("0003-structured-kb"),
        "backlink should be refactored: {}",
        overview_after_rename.note.body
    );

    // Atomic batch rollback of the entire rename refactor!
    let rolled_back: KbHistoryRestoreResult = desktop_call(
        &host,
        shared::KB_HISTORY_RESTORE,
        &KbHistoryRestoreParams {
            kb_id: kb_id.clone(),
            snapshot_id: None,
            batch_group_id: Some(batch_group_id.clone()),
        },
    )
    .await
    .expect("batch rollback");
    assert!(rolled_back.restored_count >= 2);
    let backup = rolled_back
        .backup_batch_group_id
        .expect("pre-rollback backup");
    assert_ne!(backup, batch_group_id);
    let backup_list: KbHistoryListResult = desktop_call(
        &host,
        shared::KB_HISTORY_LIST,
        &KbHistoryListParams {
            kb_id: kb_id.clone(),
            note_key: None,
            rel_path: None,
            batch_group_id: Some(backup),
            limit: None,
        },
    )
    .await
    .expect("list backup group");
    assert!(
        backup_list
            .snapshots
            .iter()
            .any(|s| s.rel_path == "decisions/0003-structured-kb.md")
    );
    assert!(
        backup_list
            .snapshots
            .iter()
            .any(|s| s.rel_path == "engineering/overview.md")
    );
    assert!(kb_root.join("adr/0003-kb-format.md").is_file());
    assert!(!kb_root.join("decisions/0003-structured-kb.md").exists());

    let bm_list: KbBookmarksListResult = desktop_call(
        &host,
        shared::KB_BOOKMARKS_LIST,
        &KbBookmarksListParams {
            kb_id: kb_id.clone(),
        },
    )
    .await
    .expect("kb.bookmarks.list");
    assert_eq!(bm_list.items, bm_set.items);

    // 7. Links, Graph, Declarative DataView query, and Search.
    let backlinks: KbLinksBacklinksResult = desktop_call(
        &host,
        shared::KB_LINKS_BACKLINKS,
        &KbLinksBacklinksParams {
            kb_id: kb_id.clone(),
            note_key: None,
            rel_path: Some("adr/0003-kb-format.md".to_owned()),
        },
    )
    .await
    .expect("kb.links.backlinks");
    assert!(!backlinks.backlinks.is_empty());

    let outlinks: KbLinksOutlinksResult = desktop_call(
        &host,
        shared::KB_LINKS_OUTLINKS,
        &KbLinksOutlinksParams {
            kb_id: kb_id.clone(),
            note_key: None,
            rel_path: Some("adr/0003-kb-format.md".to_owned()),
        },
    )
    .await
    .expect("kb.links.outlinks");
    assert!(outlinks.outlinks.iter().any(|o| o.is_ghost));

    let local_graph: KbGraphResult = desktop_call(
        &host,
        shared::KB_GRAPH_LOCAL,
        &KbGraphLocalParams {
            kb_id: kb_id.clone(),
            note_key: None,
            rel_path: Some("adr/0003-kb-format.md".to_owned()),
            depth: Some(1),
            include_ghosts: Some(true),
            max_nodes: None,
        },
    )
    .await
    .expect("kb.graph.local");
    assert!(local_graph.nodes.len() >= 2);
    assert!(!local_graph.edges.is_empty());

    let global_graph: KbGraphResult = desktop_call(
        &host,
        shared::KB_GRAPH_GLOBAL,
        &KbGraphGlobalParams {
            kb_id: kb_id.clone(),
            include_ghosts: Some(true),
            note_types: Vec::new(),
            tags: Vec::new(),
            folder_prefix: None,
            max_nodes: None,
        },
    )
    .await
    .expect("kb.graph.global");
    assert!(global_graph.nodes.len() >= 2);

    let view_list: KbViewListResult = desktop_call(
        &host,
        shared::KB_VIEW_LIST,
        &KbViewListParams {
            kb_id: kb_id.clone(),
        },
    )
    .await
    .expect("kb.view.list");
    assert_eq!(view_list.views.len(), 1);

    let view_res: KbViewQueryResult = desktop_call(
        &host,
        shared::KB_VIEW_QUERY,
        &KbViewQueryParams {
            kb_id: kb_id.clone(),
            slug: Some("adr-board".to_owned()),
            inline_view: None,
            limit: Some(50),
            cursor: None,
        },
    )
    .await
    .expect("kb.view.query");
    assert_eq!(view_res.total_count, 2);
    assert!(!view_res.groups.is_empty());

    let search_res: KbSearchResult = desktop_call(
        &host,
        shared::KB_SEARCH,
        &KbSearchParams {
            kb_id: Some(kb_id.clone()),
            kb_ids: Vec::new(),
            query: KbSearchQuery {
                mention_scope: None,
                text: Some("事实源".to_owned()),
                note_types: vec!["adr".to_owned()],
                tags: vec!["architecture".to_owned()],
                folder_prefix: None,
                filter: None,
                near_note_key: None,
                include_snippets: None,
                match_all: None,
                limit: Some(20),
                cursor: None,
            },
        },
    )
    .await
    .expect("kb.search");
    assert!(
        search_res
            .hits
            .iter()
            .any(|h| h.note.rel_path == "adr/0003-kb-format.md")
    );

    // 8. Trash, Restore & Purge.
    let del_res: KbNoteDeleteResult = desktop_call(
        &host,
        shared::KB_NOTE_DELETE,
        &KbNoteDeleteParams {
            kb_id: kb_id.clone(),
            rel_path: "engineering/overview.md".to_owned(),
            base_revision: None,
        },
    )
    .await
    .expect("kb.note.delete");
    assert!(del_res.deleted);
    assert!(del_res.snapshot_id.is_some());

    let trash_list: KbTrashListResult = desktop_call(
        &host,
        shared::KB_TRASH_LIST,
        &KbTrashListParams {
            kb_id: kb_id.clone(),
        },
    )
    .await
    .expect("kb.trash.list");
    assert_eq!(trash_list.items.len(), 1);

    let restored: KbNoteRestoreResult = desktop_call(
        &host,
        shared::KB_NOTE_RESTORE,
        &KbNoteRestoreParams {
            kb_id: kb_id.clone(),
            trash_id: del_res.trash_item.id.clone(),
            target_rel_path: None,
        },
    )
    .await
    .expect("kb.note.restore");
    assert!(restored.restored);
    assert_eq!(restored.rel_path, "engineering/overview.md");

    // Delete & purge a disposable note.
    let _: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "inbox/disposable.md".to_owned(),
            title: None,
            note_type: None,
            body: "# Temp\n".to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("create disposable");
    let del2: KbNoteDeleteResult = desktop_call(
        &host,
        shared::KB_NOTE_DELETE,
        &KbNoteDeleteParams {
            kb_id: kb_id.clone(),
            rel_path: "inbox/disposable.md".to_owned(),
            base_revision: None,
        },
    )
    .await
    .expect("delete disposable");
    let purged: KbTrashPurgeResult = desktop_call(
        &host,
        shared::KB_TRASH_PURGE,
        &KbTrashPurgeParams {
            kb_id: kb_id.clone(),
            trash_id: Some(del2.trash_item.id),
            purge_expired_only: false,
        },
    )
    .await
    .expect("kb.trash.purge");
    assert_eq!(purged.purged_count, 1);

    // 9. Templates, Daily Notes, Bookmarks & Session Distill.
    fs::create_dir_all(kb_root.join(".pigcode-kb/templates")).expect("mkdir templates");
    fs::write(
        kb_root.join(".pigcode-kb/templates/adr.md"),
        "---\ntype: adr\ntitle: \"{{title}}\"\n---\n# {{title}}\n\nDate: {{date}} Project: {{project}}\n",
    )
    .expect("write adr template");

    let tpl_list: KbTemplateListResult = desktop_call(
        &host,
        shared::KB_TEMPLATE_LIST,
        &KbTemplateListParams {
            kb_id: kb_id.clone(),
        },
    )
    .await
    .expect("kb.template.list");
    assert_eq!(tpl_list.templates.len(), 1);
    assert_eq!(tpl_list.templates[0].slug, "adr");

    let mut vars = BTreeMap::new();
    vars.insert("project".to_owned(), "Pigcode".to_owned());
    let applied: KbTemplateApplyResult = desktop_call(
        &host,
        shared::KB_TEMPLATE_APPLY,
        &KbTemplateApplyParams {
            kb_id: kb_id.clone(),
            slug: "adr".to_owned(),
            target_rel_path: "adr/0004-mcp-tools.md".to_owned(),
            title: Some("MCP Read Tools".to_owned()),
            variables: Some(vars),
            create_note: Some(true),
        },
    )
    .await
    .expect("kb.template.apply");
    assert!(applied.rendered_content.contains("Project: Pigcode"));
    assert!(applied.note.is_some());

    let daily1: KbDailyOpenResult = desktop_call(
        &host,
        shared::KB_DAILY_OPEN,
        &KbDailyOpenParams {
            kb_id: kb_id.clone(),
            date: Some("2026-12-07".to_owned()),
            create_if_missing: Some(true),
        },
    )
    .await
    .expect("daily open 1");
    assert!(daily1.created);
    let daily2: KbDailyOpenResult = desktop_call(
        &host,
        shared::KB_DAILY_OPEN,
        &KbDailyOpenParams {
            kb_id: kb_id.clone(),
            date: Some("2026-12-07".to_owned()),
            create_if_missing: Some(true),
        },
    )
    .await
    .expect("daily open 2");
    assert!(!daily2.created);

    // Session distill preview + commit with provenance metadata.
    let thread = host
        .storage()
        .expect("storage")
        .create_thread(NewThread {
            id: None,
            project_id: proj.project.id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "Architecture Discussion".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread");
    let _ = host
        .storage()
        .expect("storage")
        .append_event(NewThreadEvent::new(
            thread.id.clone(),
            None,
            ThreadEventPayload::MessageUser {
                text: "Summarize why we isolate index.sqlite per KB.".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ))
        .await
        .expect("append user msg");
    let _ = host
        .storage()
        .expect("storage")
        .append_event(NewThreadEvent::new(
            thread.id.clone(),
            None,
            ThreadEventPayload::MessageAssistant {
                text: "Per-KB WAL SQLite avoids contention with pigcode.db.".to_owned(),
                parent_tool_use_id: None,
            },
        ))
        .await
        .expect("append assistant msg");

    let preview: KbDistillPreviewResult = desktop_call(
        &host,
        shared::KB_DISTILL_PREVIEW,
        &KbDistillPreviewParams {
            selected_seq: None,
            plain: false,
            full_text: false,
            kb_id: kb_id.clone(),
            thread_id: thread.id.clone(),
            run_id: None,
            note_type: Some("adr".to_owned()),
            template_slug: None,
            title: Some("SQLite Isolation Takeaway".to_owned()),
            instructions: None,
        },
    )
    .await
    .expect("kb.distill.preview");
    assert_eq!(preview.draft.source.thread_id, Some(thread.id.clone()));
    assert_eq!(
        preview.draft.source.project_id,
        Some(proj.project.id.clone())
    );
    assert!(preview.draft.body.contains("Per-KB WAL SQLite"));

    let committed: KbDistillCommitResult = desktop_call(
        &host,
        shared::KB_DISTILL_COMMIT,
        &KbDistillCommitParams {
            confirm_partial: false,
            kb_id: kb_id.clone(),
            rel_path: preview.draft.suggested_rel_path,
            title: preview.draft.title,
            note_type: preview.draft.note_type,
            tags: preview.draft.tags,
            properties: Some(preview.draft.properties),
            body: preview.draft.body,
            source: preview.draft.source,
        },
    )
    .await
    .expect("kb.distill.commit");
    assert_eq!(
        committed
            .note
            .source
            .as_ref()
            .and_then(|s| s.thread_id.as_ref()),
        Some(&thread.id)
    );

    // 10. 64 KiB Chunked Asset Upload (96 KiB across 3 x 32 KiB chunks) & Chunked Read + ETag skip.
    let asset_bytes: Vec<u8> = (0..(96 * 1024)).map(|i| ((i * 13) % 251) as u8).collect();
    let asset_sha = sha256_hex(&asset_bytes);
    let upload_id = format!("upl_{}", Uuid::new_v4().simple());

    let mut offset = 0usize;
    let mut uploaded_rel = String::new();
    while offset < asset_bytes.len() {
        let end = (offset + KB_ASSET_MAX_CHUNK_BYTES).min(asset_bytes.len());
        let is_final = end == asset_bytes.len();
        let up: KbAssetUploadChunkResult = desktop_call(
            &host,
            shared::KB_ASSET_UPLOAD_CHUNK,
            &KbAssetUploadChunkParams {
                kb_id: kb_id.clone(),
                upload_id: upload_id.clone(),
                file_name: "architecture-96k.png".to_owned(),
                mime_type: "image/png".to_owned(),
                total_bytes: asset_bytes.len() as u64,
                offset: offset as u64,
                data_base64: BASE64_STANDARD.encode(&asset_bytes[offset..end]),
                sha256: asset_sha.clone(),
                is_final,
            },
        )
        .await
        .expect("upload chunk");
        if is_final {
            assert!(up.completed);
            let meta = up.asset.expect("final asset metadata");
            assert_eq!(meta.sha256, asset_sha);
            assert_eq!(meta.byte_size, asset_bytes.len() as u64);
            uploaded_rel = meta.rel_path;
        } else {
            assert!(!up.completed);
        }
        offset = end;
    }

    let mut downloaded = Vec::new();
    let mut read_off = 0u64;
    loop {
        let rd: KbAssetReadChunkResult = desktop_call(
            &host,
            shared::KB_ASSET_READ_CHUNK,
            &KbAssetReadChunkParams {
                kb_id: kb_id.clone(),
                rel_path: uploaded_rel.clone(),
                offset: read_off,
                max_bytes: Some(KB_ASSET_MAX_CHUNK_BYTES as u32),
                if_none_match_sha256: None,
            },
        )
        .await
        .expect("read chunk");
        assert!(!rd.not_modified);
        downloaded.extend_from_slice(
            &BASE64_STANDARD
                .decode(&rd.data_base64)
                .expect("decode read chunk"),
        );
        if !rd.has_more {
            break;
        }
        read_off = rd.next_offset.expect("next_offset");
    }
    assert_eq!(downloaded, asset_bytes);

    let etag_hit: KbAssetReadChunkResult = desktop_call(
        &host,
        shared::KB_ASSET_READ_CHUNK,
        &KbAssetReadChunkParams {
            kb_id: kb_id.clone(),
            rel_path: uploaded_rel,
            offset: 0,
            max_bytes: None,
            if_none_match_sha256: Some(asset_sha),
        },
    )
    .await
    .expect("read chunk etag hit");
    assert!(etag_hit.not_modified);
    assert_eq!(etag_hit.chunk_bytes, 0);

    // Reindex + Unmount + Verify tree.
    let reidx: KbReindexResult = desktop_call(
        &host,
        desktop_only::KB_REINDEX,
        &KbReindexParams {
            kb_id: kb_id.clone(),
            full_rebuild: true,
        },
    )
    .await
    .expect("kb.reindex");
    assert!(reidx.indexed_notes >= 4);
    assert!(reidx.indexed_assets >= 1);

    let tree: KbTreeResult = desktop_call(
        &host,
        shared::KB_TREE,
        &KbTreeParams {
            kb_id: kb_id.clone(),
            folder_prefix: None,
            include_assets: Some(true),
        },
    )
    .await
    .expect("kb.tree");
    assert!(tree.total_notes >= 4);

    let unmounted: KbUnmountProjectResult = desktop_call(
        &host,
        desktop_only::KB_UNMOUNT_PROJECT,
        &KbUnmountProjectParams {
            kb_id: kb_id.clone(),
            project_id: proj.project.id,
        },
    )
    .await
    .expect("kb.unmountProject");
    assert!(unmounted.unmounted);
    assert!(unmounted.kb.mounted_projects.is_empty());

    host.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 2: Mobile Full Role-Security Matrix & 1:1 Feature Parity
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kb_mobile_security_matrix_redaction_traversal_and_full_shared_parity() {
    let profile_dir = TempDir::new().expect("profile dir");
    let workspace_dir = TempDir::new().expect("workspace dir");
    let mut host = boot_test_host(profile_dir.path()).await;

    let kb_root = workspace_dir.path().join("mobile-parity-kb");
    let created: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "Mobile Sync KB".to_owned(),
            root_path: Some(kb_root.display().to_string()),
            description: Some("Shared across desktop and mobile".to_owned()),
            global_enabled: Some(true),
            default_agent_policy: Some(KbAgentPolicy::ReadOnly),
            trash_retention_days: Some(30),
        },
    )
    .await
    .expect("desktop create KB");
    let kb_id = created.kb.id.clone();

    let peer = make_mobile_peer("sec");
    let _rx = host
        .mobile_rpc()
        .expect("mobile_rpc")
        .connect_channel(peer.clone(), 64)
        .await;

    // 1. ALL 8 desktop_only kb.* methods MUST return ErrorCode::Forbidden for Mobile.
    let forbidden_methods = [
        desktop_only::KB_CREATE,
        desktop_only::KB_REGISTER,
        desktop_only::KB_UNREGISTER,
        desktop_only::KB_CONFIGURE,
        desktop_only::KB_MOUNT_PROJECT,
        desktop_only::KB_UNMOUNT_PROJECT,
        desktop_only::KB_REINDEX,
        desktop_only::KB_IMPORT_EXTERNAL,
    ];
    for method in forbidden_methods {
        let err = mobile_call::<_, Value>(&host, &peer, method, &json!({}))
            .await
            .expect_err(&format!("mobile call to `{method}` MUST be FORBIDDEN"));
        assert_eq!(
            err.code,
            ErrorCode::Forbidden,
            "method `{method}` returned {:?} instead of FORBIDDEN",
            err.code
        );
    }

    // 2. Mobile kb.list MUST redact rootPath == None, while Desktop sees full rootPath.
    let desk_list: KbListResult = desktop_call(&host, shared::KB_LIST, &KbListParams::default())
        .await
        .expect("desktop kb.list");
    assert_eq!(desk_list.kbs.len(), 1);
    assert!(desk_list.kbs[0].root_path.is_some());

    let mob_list: KbListResult =
        mobile_call(&host, &peer, shared::KB_LIST, &KbListParams::default())
            .await
            .expect("mobile kb.list");
    assert_eq!(mob_list.kbs.len(), 1);
    assert_eq!(mob_list.kbs[0].id, kb_id);
    assert_eq!(
        mob_list.kbs[0].root_path, None,
        "Mobile kb.list MUST strictly redact rootPath = None"
    );

    // 3. Path traversal, symlink escape, and reserved internal directories MUST be rejected!
    fs::create_dir_all(kb_root.join(".git")).expect("mkdir .git");
    fs::write(
        kb_root.join(".git/config"),
        "[core]\n\trepositoryformatversion = 0\n",
    )
    .expect("write .git/config");
    let outside_secret = workspace_dir.path().join("outside-secret.md");
    fs::write(&outside_secret, "TOP SECRET OUTSIDE KB").expect("write secret");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_secret, kb_root.join("symlink-escape.md"))
            .expect("create escaping symlink");
    }

    let bad_paths = [
        "../outside-secret.md",
        "notes/../../outside-secret.md",
        "/etc/passwd",
        ".pigcode-kb/manifest.json",
        ".git/config",
        #[cfg(unix)]
        "symlink-escape.md",
    ];
    for bad in bad_paths {
        let read_err = mobile_call::<_, KbNoteReadResult>(
            &host,
            &peer,
            shared::KB_NOTE_READ,
            &KbNoteReadParams {
                kb_id: kb_id.clone(),
                rel_path: Some(bad.to_owned()),
                note_key: None,
                anchor: None,
            },
        )
        .await
        .expect_err(&format!("mobile kb.note.read must reject `{bad}`"));
        assert!(
            matches!(
                read_err.code,
                ErrorCode::Forbidden | ErrorCode::InvalidParams
            ),
            "bad path `{bad}` got unexpected code {:?}",
            read_err.code
        );

        let create_err = mobile_call::<_, KbNoteCreateResult>(
            &host,
            &peer,
            shared::KB_NOTE_CREATE,
            &KbNoteCreateParams {
                receipt_id: None,
                kb_id: kb_id.clone(),
                rel_path: bad.to_owned(),
                title: None,
                note_type: None,
                body: "pwned".to_owned(),
                properties: None,
                tags: Vec::new(),
                aliases: Vec::new(),
                source: None,
            },
        )
        .await
        .expect_err(&format!("mobile kb.note.create must reject `{bad}`"));
        assert!(
            matches!(
                create_err.code,
                ErrorCode::Forbidden | ErrorCode::InvalidParams
            ),
            "bad create `{bad}` got unexpected code {:?}",
            create_err.code
        );

        let asset_err = mobile_call::<_, KbAssetReadChunkResult>(
            &host,
            &peer,
            shared::KB_ASSET_READ_CHUNK,
            &KbAssetReadChunkParams {
                kb_id: kb_id.clone(),
                rel_path: bad.to_owned(),
                offset: 0,
                max_bytes: None,
                if_none_match_sha256: None,
            },
        )
        .await
        .expect_err(&format!("mobile kb.asset.readChunk must reject `{bad}`"));
        assert!(
            matches!(
                asset_err.code,
                ErrorCode::Forbidden | ErrorCode::InvalidParams
            ),
            "bad asset read `{bad}` got unexpected code {:?}",
            asset_err.code
        );
        assert!(
            !read_err.message.contains(&kb_root.display().to_string())
                && !asset_err.message.contains(&kb_root.display().to_string()),
            "Mobile error messages must never leak host filesystem paths"
        );
    }

    // Traversal attempts on trash purge, upload_id, slug, and bookmarks MUST all be rejected!
    let bad_purge = mobile_call::<_, KbTrashPurgeResult>(
        &host,
        &peer,
        shared::KB_TRASH_PURGE,
        &KbTrashPurgeParams {
            kb_id: kb_id.clone(),
            trash_id: Some(pigcode_protocol::kb::KbTrashId("../..".to_owned())),
            purge_expired_only: false,
        },
    )
    .await
    .expect_err("traversal trash_id must be rejected");
    assert!(matches!(
        bad_purge.code,
        ErrorCode::Forbidden | ErrorCode::InvalidParams
    ));

    let bad_bm = mobile_call::<_, KbBookmarksSetResult>(
        &host,
        &peer,
        shared::KB_BOOKMARKS_SET,
        &KbBookmarksSetParams {
            changed_note: None,
            kb_id: kb_id.clone(),
            items: vec![KbBookmarkItem {
                target: ".git/config".to_owned(),
                kind: "note".to_owned(),
                title: None,
                group: None,
            }],
        },
    )
    .await
    .expect_err("reserved bookmark target must be rejected");
    assert_eq!(bad_bm.code, ErrorCode::InvalidParams);

    let bad_upload = mobile_call::<_, KbAssetUploadChunkResult>(
        &host,
        &peer,
        shared::KB_ASSET_UPLOAD_CHUNK,
        &KbAssetUploadChunkParams {
            kb_id: kb_id.clone(),
            upload_id: "../escape".to_owned(),
            file_name: "ok.png".to_owned(),
            mime_type: "image/png".to_owned(),
            total_bytes: 4,
            offset: 0,
            data_base64: BASE64_STANDARD.encode(b"test"),
            sha256: sha256_hex(b"test"),
            is_final: true,
        },
    )
    .await
    .expect_err("traversal upload_id must be rejected");
    assert_eq!(bad_upload.code, ErrorCode::InvalidParams);

    // 4. Full Mobile 1:1 read/edit/search/graph/views/history/trash/chunked-assets parity.
    let mob_note: KbNoteCreateResult = mobile_call(
        &host,
        &peer,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "mobile/field-notes.md".to_owned(),
            title: Some("移动端现场记录".to_owned()),
            note_type: None,
            body: "# 移动端现场记录\n\n支持双链 [[mobile/target]] 和 #field/ops。\n".to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("mobile create note");
    assert_eq!(mob_note.note.summary.revision, 1);

    let mob_upd: KbNoteUpdateResult = mobile_call(
        &host,
        &peer,
        shared::KB_NOTE_UPDATE,
        &KbNoteUpdateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "mobile/field-notes.md".to_owned(),
            base_revision: 1,
            raw_content: None,
            body: Some(
                "# 移动端现场记录\n\n已更新内容 [[mobile/target]] #field/ops。\n".to_owned(),
            ),
            properties: None,
            note_type: None,
            expected_sha256: None,
            snapshot_reason: Some(KbSnapshotReason::Manual),
        },
    )
    .await
    .expect("mobile update note");
    assert_eq!(mob_upd.note.summary.revision, 2);

    let mob_search: KbSearchResult = mobile_call(
        &host,
        &peer,
        shared::KB_SEARCH,
        &KbSearchParams {
            kb_id: Some(kb_id.clone()),
            kb_ids: Vec::new(),
            query: KbSearchQuery {
                text: Some("现场记录".to_owned()),
                ..KbSearchQuery::default()
            },
        },
    )
    .await
    .expect("mobile search");
    assert_eq!(mob_search.hits.len(), 1);

    let mob_graph: KbGraphResult = mobile_call(
        &host,
        &peer,
        shared::KB_GRAPH_GLOBAL,
        &KbGraphGlobalParams {
            kb_id: kb_id.clone(),
            include_ghosts: Some(true),
            note_types: Vec::new(),
            tags: Vec::new(),
            folder_prefix: None,
            max_nodes: None,
        },
    )
    .await
    .expect("mobile global graph");
    assert!(mob_graph.nodes.len() >= 2);

    let mob_view: KbViewQueryResult = mobile_call(
        &host,
        &peer,
        shared::KB_VIEW_QUERY,
        &KbViewQueryParams {
            kb_id: kb_id.clone(),
            slug: None,
            inline_view: Some(KbDataView {
                schema_version: KB_SCHEMA_VERSION,
                slug: "ad-hoc".to_owned(),
                name: "Ad-hoc".to_owned(),
                layout: KbViewLayout::Table,
                source: KbViewSource::default(),
                filter: None,
                sort: Vec::new(),
                group_by: None,
                columns: vec!["$title".to_owned(), "$path".to_owned()],
            }),
            limit: Some(20),
            cursor: None,
        },
    )
    .await
    .expect("mobile ad-hoc view query");
    assert_eq!(mob_view.total_count, 1);

    let mob_hist: KbHistoryListResult = mobile_call(
        &host,
        &peer,
        shared::KB_HISTORY_LIST,
        &KbHistoryListParams {
            kb_id: kb_id.clone(),
            note_key: None,
            rel_path: Some("mobile/field-notes.md".to_owned()),
            batch_group_id: None,
            limit: Some(10),
        },
    )
    .await
    .expect("mobile history list");
    assert!(!mob_hist.snapshots.is_empty());

    // Mobile chunked asset upload + read.
    let img = vec![0x89u8, 0x50, 0x4E, 0x47, 1, 2, 3, 4];
    let img_sha = sha256_hex(&img);
    let mob_up: KbAssetUploadChunkResult = mobile_call(
        &host,
        &peer,
        shared::KB_ASSET_UPLOAD_CHUNK,
        &KbAssetUploadChunkParams {
            kb_id: kb_id.clone(),
            upload_id: "mob_upl_1".to_owned(),
            file_name: "photo.png".to_owned(),
            mime_type: "image/png".to_owned(),
            total_bytes: img.len() as u64,
            offset: 0,
            data_base64: BASE64_STANDARD.encode(&img),
            sha256: img_sha.clone(),
            is_final: true,
        },
    )
    .await
    .expect("mobile asset upload");
    assert!(mob_up.completed);
    let mob_asset = mob_up.asset.expect("asset summary");
    let mob_rd: KbAssetReadChunkResult = mobile_call(
        &host,
        &peer,
        shared::KB_ASSET_READ_CHUNK,
        &KbAssetReadChunkParams {
            kb_id: kb_id.clone(),
            rel_path: mob_asset.rel_path,
            offset: 0,
            max_bytes: None,
            if_none_match_sha256: None,
        },
    )
    .await
    .expect("mobile asset read");
    assert_eq!(
        BASE64_STANDARD.decode(&mob_rd.data_base64).expect("decode"),
        img
    );

    // Mobile delete -> trash -> restore.
    let mob_del: KbNoteDeleteResult = mobile_call(
        &host,
        &peer,
        shared::KB_NOTE_DELETE,
        &KbNoteDeleteParams {
            kb_id: kb_id.clone(),
            rel_path: "mobile/field-notes.md".to_owned(),
            base_revision: None,
        },
    )
    .await
    .expect("mobile delete");
    let mob_res: KbNoteRestoreResult = mobile_call(
        &host,
        &peer,
        shared::KB_NOTE_RESTORE,
        &KbNoteRestoreParams {
            kb_id: kb_id.clone(),
            trash_id: mob_del.trash_item.id,
            target_rel_path: None,
        },
    )
    .await
    .expect("mobile restore");
    assert!(mob_res.restored);

    host.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 3: Real-Time `kb.changed` / `kb.noteChanged` Delivery (RPC & External FS)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kb_realtime_notifications_on_rpc_edits_and_external_fs_modification() {
    let profile_dir = TempDir::new().expect("profile dir");
    let workspace_dir = TempDir::new().expect("workspace dir");
    let mut host = boot_test_host(profile_dir.path()).await;

    let mut desk_events = host.desktop_rpc().expect("desktop_rpc").subscribe_events();
    let peer = make_mobile_peer("realtime");
    let mut mob_rx = host
        .mobile_rpc()
        .expect("mobile_rpc")
        .connect_channel(peer.clone(), 128)
        .await;

    // 1. Desktop creates KB -> Mobile receives redacted `kb.changed` with rootPath == None!
    let kb_root = workspace_dir.path().join("live-kb");
    let created: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "Live Sync KB".to_owned(),
            root_path: Some(kb_root.display().to_string()),
            description: None,
            global_enabled: Some(true),
            default_agent_policy: None,
            trash_retention_days: None,
        },
    )
    .await
    .expect("create live kb");
    let kb_id = created.kb.id.clone();

    let kb_changed_notif = loop {
        let notif = timeout(Duration::from_secs(3), mob_rx.recv())
            .await
            .expect("wait mobile kb.changed")
            .expect("mobile channel open");
        if notif.method == notifications::KB_CHANGED {
            break notif;
        }
    };
    let changed_params: KbChangedParams =
        serde_json::from_value(kb_changed_notif.params).expect("parse kb.changed");
    assert_eq!(changed_params.kb_id, kb_id);
    assert_eq!(
        changed_params.kb.expect("kb summary").root_path,
        None,
        "Mobile kb.changed notification MUST redact rootPath = None"
    );

    // 2. Mobile subscribes to kb_id.
    let sub: KbSubscribeResult = mobile_call(
        &host,
        &peer,
        shared::KB_SUBSCRIBE,
        &KbSubscribeParams {
            kb_id: kb_id.clone(),
        },
    )
    .await
    .expect("mobile kb.subscribe");
    assert!(sub.subscribed);

    // Give OS FS watcher a brief moment to settle after watch registration.
    tokio::time::sleep(Duration::from_millis(80)).await;

    // 3. Desktop creates a note -> Mobile receives `kb.noteChanged` (Created) and Desktop bus sees it.
    let _: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "live.md".to_owned(),
            title: None,
            note_type: None,
            body: "# Initial Live Content\n".to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("desktop create live.md");

    let mob_created = loop {
        let notif = timeout(Duration::from_secs(3), mob_rx.recv())
            .await
            .expect("wait mobile kb.noteChanged created")
            .expect("channel open");
        if notif.method == notifications::KB_NOTE_CHANGED {
            let p: KbNoteChangedParams =
                serde_json::from_value(notif.params).expect("parse noteChanged");
            if p.rel_path == "live.md" && p.kind == KbNoteChangeKind::Created {
                break p;
            }
        }
    };
    assert_eq!(mob_created.actor, "user_desktop");
    assert_eq!(mob_created.revision, 1);

    // 4. External filesystem edit directly on disk -> BOTH Desktop & subscribed Mobile receive
    //    `kb.noteChanged` with `kind == External` and `actor == "external_fs"`!
    fs::write(
        kb_root.join("live.md"),
        "# Initial Live Content\n\nEdited externally by vim/git!\n",
    )
    .expect("external disk edit");

    let mob_ext = loop {
        let notif = timeout(Duration::from_secs(4), mob_rx.recv())
            .await
            .expect("wait mobile external kb.noteChanged")
            .expect("channel open");
        if notif.method == notifications::KB_NOTE_CHANGED {
            let p: KbNoteChangedParams =
                serde_json::from_value(notif.params).expect("parse noteChanged");
            if p.rel_path == "live.md" && p.kind == KbNoteChangeKind::External {
                break p;
            }
        }
    };
    assert_eq!(mob_ext.actor, "external_fs");
    assert!(mob_ext.revision >= 2);

    // Verify Desktop broadcast bus also received the external edit event.
    let mut desk_saw_external = false;
    while let Ok(Ok(ev)) = timeout(Duration::from_millis(500), desk_events.recv()).await {
        if let HostEvent::KbNoteChanged {
            rel_path,
            kind: KbNoteChangeKind::External,
            actor,
            ..
        } = ev
            && rel_path == "live.md"
            && actor == "external_fs"
        {
            desk_saw_external = true;
            break;
        }
    }
    assert!(
        desk_saw_external,
        "Desktop event bus must receive external FS KbNoteChanged"
    );

    // 4b. External `.pigcode-kb/types/*.json` edit on a `kb.create` KB (whose manifest ignoreGlobs
    //     contains `".pigcode-kb/**"`) MUST emit `kb.schemaChanged` to BOTH Desktop & subscribed
    //     Mobile AND refresh soft diagnostics for existing notes!
    let adr_note: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "adr-diag.md".to_owned(),
            title: Some("ADR Without Status".to_owned()),
            note_type: Some("adr".to_owned()),
            body: "# ADR Without Status\n".to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("create adr-diag.md");
    assert!(
        adr_note.note.diagnostics.is_empty(),
        "no diagnostics expected before `adr` schema exists"
    );

    // Drain the `Created` noteChanged event for `adr-diag.md` from both channels.
    loop {
        let notif = timeout(Duration::from_secs(3), mob_rx.recv())
            .await
            .expect("drain mob adr-diag created")
            .expect("channel open");
        if notif.method == notifications::KB_NOTE_CHANGED {
            let p: KbNoteChangedParams =
                serde_json::from_value(notif.params).expect("parse noteChanged");
            if p.rel_path == "adr-diag.md" && p.kind == KbNoteChangeKind::Created {
                break;
            }
        }
    }
    while let Ok(Ok(ev)) = timeout(Duration::from_millis(100), desk_events.recv()).await {
        if let HostEvent::KbNoteChanged { rel_path, .. } = ev
            && rel_path == "adr-diag.md"
        {
            break;
        }
    }

    fs::create_dir_all(kb_root.join(".pigcode-kb/types")).expect("mkdir .pigcode-kb/types");
    fs::write(
        kb_root.join(".pigcode-kb/types/adr.json"),
        concat!(
            "{\n",
            "  \"schemaVersion\": 1,\n",
            "  \"slug\": \"adr\",\n",
            "  \"name\": \"Architecture Decision\",\n",
            "  \"fields\": [\n",
            "    {\n",
            "      \"key\": \"status\",\n",
            "      \"label\": \"Status\",\n",
            "      \"kind\": \"text\",\n",
            "      \"required\": true\n",
            "    }\n",
            "  ]\n",
            "}\n"
        ),
    )
    .expect("external write .pigcode-kb/types/adr.json");

    let mob_schema = loop {
        let notif = timeout(Duration::from_secs(4), mob_rx.recv())
            .await
            .expect("wait mobile external kb.schemaChanged")
            .expect("channel open");
        if notif.method == notifications::KB_SCHEMA_CHANGED {
            let p: KbSchemaChangedParams =
                serde_json::from_value(notif.params).expect("parse schemaChanged");
            if p.kb_id == kb_id
                && p.kind == KbSchemaChangeKind::NoteType
                && p.slug.as_deref() == Some("adr")
            {
                break p;
            }
        }
    };
    assert!(!mob_schema.removed);

    let mut desk_saw_ext_schema = false;
    while let Ok(Ok(ev)) = timeout(Duration::from_millis(500), desk_events.recv()).await {
        if let HostEvent::KbSchemaChanged {
            kb_id: ev_kb,
            kind: KbSchemaChangeKind::NoteType,
            slug,
            removed: false,
        } = ev
            && ev_kb == kb_id
            && slug.as_deref() == Some("adr")
        {
            desk_saw_ext_schema = true;
            break;
        }
    }
    assert!(
        desk_saw_ext_schema,
        "Desktop event bus must receive external FS KbSchemaChanged for .pigcode-kb/types/adr.json"
    );

    let refreshed_adr: KbNoteReadResult = desktop_call(
        &host,
        shared::KB_NOTE_READ,
        &KbNoteReadParams {
            kb_id: kb_id.clone(),
            rel_path: Some("adr-diag.md".to_owned()),
            note_key: None,
            anchor: None,
        },
    )
    .await
    .expect("read adr-diag.md after external type schema edit");
    assert!(
        refreshed_adr
            .note
            .diagnostics
            .iter()
            .any(|d| d.field_key == "status"),
        "external NoteType schema edit must refresh soft diagnostics, got: {:?}",
        refreshed_adr.note.diagnostics
    );

    // 4c. RPC `kb.type.upsert` MUST emit exact ONE immediate `kb.schemaChanged` and produce NO
    //     spurious delayed watcher echo after the 150ms debounce window (exact trailing-`\n` SHA-256).
    let _: KbTypeUpsertResult = desktop_call(
        &host,
        shared::KB_TYPE_UPSERT,
        &KbTypeUpsertParams {
            kb_id: kb_id.clone(),
            note_type: KbNoteType {
                schema_version: KB_SCHEMA_VERSION,
                slug: "decision".to_owned(),
                name: "Decision".to_owned(),
                icon: None,
                color: None,
                default_folder: None,
                default_template: None,
                fields: vec![KbFieldDef {
                    key: "owner".to_owned(),
                    label: "Owner".to_owned(),
                    kind: KbFieldKind::Text,
                    required: false,
                    multiple: false,
                    default_value: None,
                    options: Vec::new(),
                    target_types: Vec::new(),
                    description: None,
                }],
            },
        },
    )
    .await
    .expect("rpc kb.type.upsert decision");

    let mob_upsert = loop {
        let notif = timeout(Duration::from_secs(3), mob_rx.recv())
            .await
            .expect("wait immediate mobile kb.schemaChanged on upsert")
            .expect("channel open");
        if notif.method == notifications::KB_SCHEMA_CHANGED {
            let p: KbSchemaChangedParams =
                serde_json::from_value(notif.params).expect("parse schemaChanged");
            if p.kb_id == kb_id
                && p.kind == KbSchemaChangeKind::NoteType
                && p.slug.as_deref() == Some("decision")
            {
                break p;
            }
        }
    };
    assert!(!mob_upsert.removed);

    let mut desk_saw_upsert = false;
    while let Ok(Ok(ev)) = timeout(Duration::from_millis(500), desk_events.recv()).await {
        if let HostEvent::KbSchemaChanged {
            kb_id: ev_kb,
            kind: KbSchemaChangeKind::NoteType,
            slug,
            removed: false,
        } = ev
            && ev_kb == kb_id
            && slug.as_deref() == Some("decision")
        {
            desk_saw_upsert = true;
            break;
        }
    }
    assert!(
        desk_saw_upsert,
        "Desktop bus must receive immediate kb.type.upsert KbSchemaChanged"
    );

    // Wait well past 150ms watcher debounce: NO delayed duplicate echo may arrive on Mobile or Desktop.
    let spurious_mob = timeout(Duration::from_millis(450), mob_rx.recv()).await;
    assert!(
        spurious_mob.is_err(),
        "RPC kb.type.upsert must NOT produce a spurious delayed watcher echo on Mobile, got: {spurious_mob:?}"
    );
    let spurious_desk = timeout(Duration::from_millis(100), desk_events.recv()).await;
    assert!(
        spurious_desk.is_err(),
        "RPC kb.type.upsert must NOT produce a spurious delayed watcher echo on Desktop, got: {spurious_desk:?}"
    );

    // 4d. Zero-intrusion registered KB (no `.pigcode-kb/manifest.json` yet): RPC `kb.type.upsert`
    //     lazily creates `.pigcode-kb/manifest.json` + type file and suppresses BOTH echoes cleanly.
    let plain_root = workspace_dir.path().join("plain-registered-kb");
    fs::create_dir_all(&plain_root).expect("mkdir plain-registered-kb");
    fs::write(plain_root.join("readme.md"), "# Plain Docs\n").expect("write readme.md");

    let reg_plain: KbRegisterResult = desktop_call(
        &host,
        desktop_only::KB_REGISTER,
        &KbRegisterParams {
            root_path: plain_root.display().to_string(),
            name: Some("Plain Registered KB".to_owned()),
            description: None,
            global_enabled: Some(false),
            default_agent_policy: None,
            trash_retention_days: None,
        },
    )
    .await
    .expect("register plain kb");
    let plain_kb_id = reg_plain.kb.id.clone();
    assert!(!plain_root.join(".pigcode-kb/manifest.json").exists());

    // Drain the `kb.changed` Registered notification on Mobile and Desktop.
    loop {
        let notif = timeout(Duration::from_secs(3), mob_rx.recv())
            .await
            .expect("drain plain kb.changed")
            .expect("channel open");
        if notif.method == notifications::KB_CHANGED {
            let p: KbChangedParams =
                serde_json::from_value(notif.params).expect("parse kb.changed");
            if p.kb_id == plain_kb_id {
                break;
            }
        }
    }
    while let Ok(Ok(ev)) = timeout(Duration::from_millis(100), desk_events.recv()).await {
        if let HostEvent::KbChanged { kb_id: ev_kb, .. } = ev
            && ev_kb == plain_kb_id
        {
            break;
        }
    }

    let sub_plain: KbSubscribeResult = mobile_call(
        &host,
        &peer,
        shared::KB_SUBSCRIBE,
        &KbSubscribeParams {
            kb_id: plain_kb_id.clone(),
        },
    )
    .await
    .expect("subscribe plain kb");
    assert!(sub_plain.subscribed);
    tokio::time::sleep(Duration::from_millis(80)).await;

    let _: KbTypeUpsertResult = desktop_call(
        &host,
        shared::KB_TYPE_UPSERT,
        &KbTypeUpsertParams {
            kb_id: plain_kb_id.clone(),
            note_type: KbNoteType {
                schema_version: KB_SCHEMA_VERSION,
                slug: "spec".to_owned(),
                name: "Spec".to_owned(),
                icon: None,
                color: None,
                default_folder: None,
                default_template: None,
                fields: Vec::new(),
            },
        },
    )
    .await
    .expect("lazy upsert spec type on plain kb");
    assert!(plain_root.join(".pigcode-kb/manifest.json").is_file());

    let plain_mob_upsert = loop {
        let notif = timeout(Duration::from_secs(3), mob_rx.recv())
            .await
            .expect("wait immediate mobile schemaChanged on plain kb")
            .expect("channel open");
        if notif.method == notifications::KB_SCHEMA_CHANGED {
            let p: KbSchemaChangedParams =
                serde_json::from_value(notif.params).expect("parse schemaChanged");
            if p.kb_id == plain_kb_id
                && p.kind == KbSchemaChangeKind::NoteType
                && p.slug.as_deref() == Some("spec")
            {
                break p;
            }
        }
    };
    assert!(!plain_mob_upsert.removed);

    let mut plain_desk_upsert = false;
    while let Ok(Ok(ev)) = timeout(Duration::from_millis(500), desk_events.recv()).await {
        if let HostEvent::KbSchemaChanged {
            kb_id: ev_kb,
            kind: KbSchemaChangeKind::NoteType,
            slug,
            removed: false,
        } = ev
            && ev_kb == plain_kb_id
            && slug.as_deref() == Some("spec")
        {
            plain_desk_upsert = true;
            break;
        }
    }
    assert!(plain_desk_upsert);

    let spurious_plain_mob = timeout(Duration::from_millis(450), mob_rx.recv()).await;
    assert!(
        spurious_plain_mob.is_err(),
        "lazy manifest + type upsert must NOT emit delayed watcher echoes on Mobile, got: {spurious_plain_mob:?}"
    );
    let spurious_plain_desk = timeout(Duration::from_millis(100), desk_events.recv()).await;
    assert!(
        spurious_plain_desk.is_err(),
        "lazy manifest + type upsert must NOT emit delayed watcher echoes on Desktop, got: {spurious_plain_desk:?}"
    );

    // 5. After `kb.unsubscribe`, Mobile stops receiving `kb.noteChanged`.
    let unsub: KbUnsubscribeResult = mobile_call(
        &host,
        &peer,
        shared::KB_UNSUBSCRIBE,
        &KbUnsubscribeParams {
            kb_id: kb_id.clone(),
        },
    )
    .await
    .expect("mobile kb.unsubscribe");
    assert!(unsub.unsubscribed);

    let _: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "after-unsub.md".to_owned(),
            title: None,
            note_type: None,
            body: "# Unsubscribed\n".to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("create after unsub");

    let unexpected = timeout(Duration::from_millis(300), mob_rx.recv()).await;
    assert!(
        unexpected.is_err(),
        "unsubscribed mobile peer must not receive kb.noteChanged, got: {unexpected:?}"
    );

    host.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 4: Built-In Read-Only MCP Tools via Real Loopback HTTP McpBridge
//         (Strict Per-Run Same-Host Project Isolation & Auto-Approval)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kb_mcp_readonly_tools_enforce_project_scope_isolation_and_auto_approval() {
    // 1. Verify BUILTIN_AUTO_APPROVE_TOOLS covers all 5 read-only KB tools and NO write tools.
    for tool in [
        "kb_list",
        "kb_search",
        "kb_read_note",
        "kb_graph_neighbors",
        "kb_query_view",
    ] {
        assert!(is_auto_approved_tool(&format!(
            "mcp__pigcode-mcp-bridge__{tool}"
        )));
        assert!(!is_auto_approved_tool(&format!("mcp__pigcode__{tool}")));
        assert!(
            is_auto_approved_tool(tool),
            "read-only tool `{tool}` must be auto-approved"
        );
    }
    for write_tool in [
        "kb_write_note",
        "kb_propose_batch",
        "kb_rename_note",
        "kb_delete_note",
        "kb_upsert_schema",
    ] {
        assert!(
            !is_auto_approved_tool(write_tool),
            "write tool `{write_tool}` must NEVER be auto-approved"
        );
    }

    let profile_dir = TempDir::new().expect("profile dir");
    let workspace_dir = TempDir::new().expect("workspace dir");
    let mut host = boot_test_host(profile_dir.path()).await;

    // 2. Create Project A + Thread A, Project B + Thread B.
    let dir_a = workspace_dir.path().join("proj-a");
    let dir_b = workspace_dir.path().join("proj-b");
    fs::create_dir_all(&dir_a).expect("mkdir proj-a");
    fs::create_dir_all(&dir_b).expect("mkdir proj-b");

    let proj_a: ProjectAddResult = desktop_call(
        &host,
        desktop_only::PROJECT_ADD,
        &ProjectAddParams {
            root_path: dir_a.display().to_string(),
            name: Some("Project Alpha".to_owned()),
        },
    )
    .await
    .expect("add proj A");
    let proj_b: ProjectAddResult = desktop_call(
        &host,
        desktop_only::PROJECT_ADD,
        &ProjectAddParams {
            root_path: dir_b.display().to_string(),
            name: Some("Project Beta".to_owned()),
        },
    )
    .await
    .expect("add proj B");

    let thread_a = host
        .storage()
        .expect("storage")
        .create_thread(NewThread {
            id: None,
            project_id: proj_a.project.id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "Alpha Run".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread A");
    let thread_b = host
        .storage()
        .expect("storage")
        .create_thread(NewThread {
            id: None,
            project_id: proj_b.project.id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "Beta Run".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread B");

    // 3. Create 3 KBs: global, alpha-only (mounted to proj A), beta-only (mounted to proj B).
    let kb_global: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "Global Handbook".to_owned(),
            root_path: Some(workspace_dir.path().join("kb-global").display().to_string()),
            description: Some("Visible to every run".to_owned()),
            global_enabled: Some(true),
            default_agent_policy: Some(KbAgentPolicy::ReadOnly),
            trash_retention_days: None,
        },
    )
    .await
    .expect("create kb_global");
    let kb_alpha: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "Alpha Private KB".to_owned(),
            root_path: Some(workspace_dir.path().join("kb-alpha").display().to_string()),
            description: Some("Mounted only to Alpha".to_owned()),
            global_enabled: Some(false),
            default_agent_policy: Some(KbAgentPolicy::ReadOnly),
            trash_retention_days: None,
        },
    )
    .await
    .expect("create kb_alpha");
    let kb_beta: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "Beta Secret KB".to_owned(),
            root_path: Some(workspace_dir.path().join("kb-beta").display().to_string()),
            description: Some("Mounted only to Beta".to_owned()),
            global_enabled: Some(false),
            default_agent_policy: Some(KbAgentPolicy::ReadOnly),
            trash_retention_days: None,
        },
    )
    .await
    .expect("create kb_beta");

    let _: KbMountProjectResult = desktop_call(
        &host,
        desktop_only::KB_MOUNT_PROJECT,
        &KbMountProjectParams {
            kb_id: kb_alpha.kb.id.clone(),
            project_id: proj_a.project.id.clone(),
            agent_policy_override: Some(KbAgentPolicy::ApprovalWrite),
        },
    )
    .await
    .expect("mount kb_alpha -> proj_a");
    let _: KbMountProjectResult = desktop_call(
        &host,
        desktop_only::KB_MOUNT_PROJECT,
        &KbMountProjectParams {
            kb_id: kb_beta.kb.id.clone(),
            project_id: proj_b.project.id.clone(),
            agent_policy_override: None,
        },
    )
    .await
    .expect("mount kb_beta -> proj_b");

    // Populate notes & a view in kb_alpha, plus notes in kb_global and kb_beta.
    let _: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_global.kb.id.clone(),
            rel_path: "style.md".to_owned(),
            title: Some("Global Style Guide".to_owned()),
            note_type: None,
            body: "# Global Style Guide\n\nShared keyword: quantum-shared.\n".to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("create global note");

    let mut props_a = BTreeMap::new();
    props_a.insert("status".to_owned(), json!("accepted"));
    let _: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id:None,
            kb_id: kb_alpha.kb.id.clone(),
            rel_path: "alpha-spec.md".to_owned(),
            title: Some("Alpha Architecture".to_owned()),
            note_type: Some("spec".to_owned()),
            body: "# Alpha Architecture\n\n## Storage\n\nUses quantum-alpha engine. ^alpha-blk\n\nSee [[alpha-runbook]].\n".to_owned(),
            properties: Some(props_a),
            tags: vec!["alpha".to_owned()],
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("create alpha spec");
    let _: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_alpha.kb.id.clone(),
            rel_path: "alpha-runbook.md".to_owned(),
            title: Some("Alpha Runbook".to_owned()),
            note_type: None,
            body: "# Alpha Runbook\n\nBack-references [[alpha-spec]].\n".to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("create alpha runbook");

    let _: KbViewUpsertResult = desktop_call(
        &host,
        shared::KB_VIEW_UPSERT,
        &KbViewUpsertParams {
            kb_id: kb_alpha.kb.id.clone(),
            expected_view: None,
            create_only: None,
            view: KbDataView {
                schema_version: KB_SCHEMA_VERSION,
                slug: "alpha-specs".to_owned(),
                name: "Alpha Specs".to_owned(),
                layout: KbViewLayout::Table,
                source: KbViewSource {
                    note_types: vec!["spec".to_owned()],
                    folder_prefix: None,
                    tags: Vec::new(),
                },
                filter: None,
                sort: Vec::new(),
                group_by: None,
                columns: vec!["$title".to_owned(), "status".to_owned()],
            },
        },
    )
    .await
    .expect("upsert alpha view");

    let _: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_beta.kb.id.clone(),
            rel_path: "beta-secret.md".to_owned(),
            title: Some("Beta Confidential".to_owned()),
            note_type: None,
            body: "# Beta Confidential\n\nShared keyword: quantum-shared and quantum-beta-only.\n"
                .to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("create beta note");

    // 4. Issue per-run session tokens on McpBridge for Thread A and Thread B.
    let bridge = host.mcp_bridge_handle().expect("mcp_bridge_handle");
    let (_ctrl_a, cancel_a) = CancelSignal::channel();
    let lease_a = bridge.issue_session_token(ToolCallContext {
        host_id: host.host_id(),
        thread_id: thread_a.id.clone(),
        run_id: RunId("run_alpha_1".to_owned()),
        bot_id: None,
        initiator_kind: "user".to_owned(),
        root_run_id: None,
        handoff_depth: 0,
        permission_mode: None,
        plan_mode: false,
        workspace_path: None,
        activity_heartbeat: None,
        cancel: cancel_a,
    });
    let (_ctrl_b, cancel_b) = CancelSignal::channel();
    let lease_b = bridge.issue_session_token(ToolCallContext {
        host_id: host.host_id(),
        thread_id: thread_b.id.clone(),
        run_id: RunId("run_beta_1".to_owned()),
        bot_id: None,
        initiator_kind: "user".to_owned(),
        root_run_id: None,
        handoff_depth: 0,
        permission_mode: None,
        plan_mode: false,
        workspace_path: None,
        activity_heartbeat: None,
        cancel: cancel_b,
    });

    // 5. Verify tools/list advertises all 5 read-only KB tools.
    let list_tools = mcp_post_json(
        lease_a.endpoint(),
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    )
    .await;
    let tool_names: Vec<String> = list_tools["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str().map(ToOwned::to_owned))
        .collect();
    for expected in [
        "thread_read",
        "kb_list",
        "kb_search",
        "kb_read_note",
        "kb_graph_neighbors",
        "kb_query_view",
    ] {
        assert!(
            tool_names.iter().any(|n| n == expected),
            "tools/list missing `{expected}`, got {tool_names:?}"
        );
    }

    // 6. Thread A: kb_list returns ONLY kb_global + kb_alpha (NEVER kb_beta!).
    let res_list_a = mcp_post_json(
        lease_a.endpoint(),
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "kb_list", "arguments": {} }
        }),
    )
    .await;
    assert_eq!(res_list_a["result"]["isError"], json!(false));
    let list_a_json: Value = serde_json::from_str(
        res_list_a["result"]["content"][0]["text"]
            .as_str()
            .expect("kb_list text"),
    )
    .expect("parse kb_list json");
    let kbs_a = list_a_json["knowledgeBases"].as_array().expect("kbs array");
    assert_eq!(kbs_a.len(), 2);
    assert!(kbs_a.iter().any(|k| k["kbId"] == json!(kb_global.kb.id.0)));
    let alpha_entry = kbs_a
        .iter()
        .find(|k| k["kbId"] == json!(kb_alpha.kb.id.0))
        .expect("kb_alpha visible to Thread A");
    assert_eq!(alpha_entry["effectiveAgentPolicy"], json!("approval_write"));
    assert!(
        !kbs_a.iter().any(|k| k["kbId"] == json!(kb_beta.kb.id.0)),
        "kb_beta MUST NOT be visible to Thread A"
    );

    // 7. Thread A: kb_search across all visible KBs finds global + alpha, NEVER leaks beta!
    let res_search_a = mcp_post_json(
        lease_a.endpoint(),
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "kb_search",
                "arguments": { "text": "quantum" }
            }
        }),
    )
    .await;
    assert_eq!(res_search_a["result"]["isError"], json!(false));
    let search_a: KbSearchResult = serde_json::from_str(
        res_search_a["result"]["content"][0]["text"]
            .as_str()
            .expect("kb_search text"),
    )
    .expect("parse KbSearchResult");
    assert!(search_a.hits.iter().any(|h| h.kb_id == kb_global.kb.id));
    assert!(search_a.hits.iter().any(|h| h.kb_id == kb_alpha.kb.id));
    assert!(
        !search_a.hits.iter().any(|h| h.kb_id == kb_beta.kb.id),
        "kb_search MUST NEVER leak unmounted kb_beta hits to Thread A"
    );

    // 8. Thread A: explicit access to unmounted kb_beta MUST be denied on ALL 4 targeted tools!
    for (tool_name, args) in [
        (
            "kb_search",
            json!({ "kbId": kb_beta.kb.id.0, "text": "quantum" }),
        ),
        (
            "kb_read_note",
            json!({ "kbId": kb_beta.kb.id.0, "relPath": "beta-secret.md" }),
        ),
        (
            "kb_graph_neighbors",
            json!({ "kbId": kb_beta.kb.id.0, "relPath": "beta-secret.md" }),
        ),
        (
            "kb_query_view",
            json!({
                "kbId": kb_beta.kb.id.0,
                "inlineView": {
                    "schemaVersion": 1,
                    "slug": "probe",
                    "name": "Probe",
                    "layout": "table",
                    "source": {}
                }
            }),
        ),
    ] {
        let denied = mcp_post_json(
            lease_a.endpoint(),
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": { "name": tool_name, "arguments": args }
            }),
        )
        .await;
        assert_eq!(
            denied["result"]["isError"],
            json!(true),
            "{tool_name} targeting unmounted kb_beta MUST fail with isError=true, got {denied}"
        );
    }

    // 9. Thread A: kb_read_note (with anchor), kb_graph_neighbors, and kb_query_view succeed on kb_alpha!
    let res_read_a = mcp_post_json(
        lease_a.endpoint(),
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "kb_read_note",
                "arguments": {
                    "kbId": kb_alpha.kb.id.0,
                    "relPath": "alpha-spec.md",
                    "anchor": "^alpha-blk"
                }
            }
        }),
    )
    .await;
    assert_eq!(res_read_a["result"]["isError"], json!(false));
    let read_a: KbNoteReadResult = serde_json::from_str(
        res_read_a["result"]["content"][0]["text"]
            .as_str()
            .expect("kb_read_note text"),
    )
    .expect("parse KbNoteReadResult");
    assert!(read_a.note.body.contains("quantum-alpha"));

    let res_graph_a = mcp_post_json(
        lease_a.endpoint(),
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "kb_graph_neighbors",
                "arguments": {
                    "kbId": kb_alpha.kb.id.0,
                    "relPath": "alpha-spec.md",
                    "depth": 2
                }
            }
        }),
    )
    .await;
    assert_eq!(res_graph_a["result"]["isError"], json!(false));
    let graph_a: Value = serde_json::from_str(
        res_graph_a["result"]["content"][0]["text"]
            .as_str()
            .expect("kb_graph_neighbors text"),
    )
    .expect("parse graph neighbors json");
    assert!(
        !graph_a["backlinks"]
            .as_array()
            .expect("backlinks")
            .is_empty()
    );
    assert!(!graph_a["outlinks"].as_array().expect("outlinks").is_empty());
    assert!(graph_a["graph"]["nodes"].as_array().expect("nodes").len() >= 2);

    let res_view_a = mcp_post_json(
        lease_a.endpoint(),
        &json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "kb_query_view",
                "arguments": {
                    "kbId": kb_alpha.kb.id.0,
                    "slug": "alpha-specs"
                }
            }
        }),
    )
    .await;
    assert_eq!(res_view_a["result"]["isError"], json!(false));
    let view_a: KbViewQueryResult = serde_json::from_str(
        res_view_a["result"]["content"][0]["text"]
            .as_str()
            .expect("kb_query_view text"),
    )
    .expect("parse KbViewQueryResult");
    assert_eq!(view_a.total_count, 1);

    // 10. Thread B sees kb_global + kb_beta and is strictly denied kb_alpha!
    let res_list_b = mcp_post_json(
        lease_b.endpoint(),
        &json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": { "name": "kb_list", "arguments": {} }
        }),
    )
    .await;
    let list_b_json: Value = serde_json::from_str(
        res_list_b["result"]["content"][0]["text"]
            .as_str()
            .expect("kb_list B text"),
    )
    .expect("parse kb_list B");
    let kbs_b = list_b_json["knowledgeBases"].as_array().expect("kbs B");
    assert_eq!(kbs_b.len(), 2);
    assert!(kbs_b.iter().any(|k| k["kbId"] == json!(kb_beta.kb.id.0)));
    assert!(!kbs_b.iter().any(|k| k["kbId"] == json!(kb_alpha.kb.id.0)));

    let deny_alpha_for_b = mcp_post_json(
        lease_b.endpoint(),
        &json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "kb_read_note",
                "arguments": { "kbId": kb_alpha.kb.id.0, "relPath": "alpha-spec.md" }
            }
        }),
    )
    .await;
    assert_eq!(deny_alpha_for_b["result"]["isError"], json!(true));

    // 11. A bare bridge request must not list even globally enabled KBs.
    let base_endpoint = bridge.endpoint();
    let (status, _) = mcp_post(
        &base_endpoint,
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": { "name": "kb_list", "arguments": {} }
        }),
    )
    .await;
    assert_eq!(status, hyper::StatusCode::UNAUTHORIZED);

    // 12. Forged non-existent thread_id fails closed!
    let (_ctrl_bad, cancel_bad) = CancelSignal::channel();
    let lease_bad = bridge.issue_session_token(ToolCallContext {
        host_id: host.host_id(),
        thread_id: ThreadId("thr_nonexistent".to_owned()),
        run_id: RunId("run_bad".to_owned()),
        bot_id: None,
        initiator_kind: "user".to_owned(),
        root_run_id: None,
        handoff_depth: 0,
        permission_mode: None,
        plan_mode: false,
        workspace_path: None,
        activity_heartbeat: None,
        cancel: cancel_bad,
    });
    let bad_list = mcp_post_json(
        lease_bad.endpoint(),
        &json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "kb_list", "arguments": {} }
        }),
    )
    .await;
    assert_eq!(bad_list["result"]["isError"], json!(true));

    drop(lease_a);
    drop(lease_b);
    drop(lease_bad);
    host.shutdown().await;
}

// ---------------------------------------------------------------------------
// Slice 6 Helpers: Real Pending Run Seeding & Approval Waiter
// ---------------------------------------------------------------------------

async fn seed_active_run_for_thread(
    host: &HostRuntime,
    thread_id: &ThreadId,
    workspace_dir: &Path,
) -> RunId {
    let storage = host.storage().expect("storage");
    let session = storage
        .create_agent_session(NewAgentSession {
            id: None,
            thread_id: thread_id.clone(),
            agent_id: "claude".to_owned(),
            instance_id: None,
            native_session_id: None,
            cwd: workspace_dir.display().to_string(),
            status: pigcode_host::storage::AgentSessionStatus::Active,
            created_at: None,
        })
        .await
        .expect("create agent session");
    let run_id = RunId(format!("run_kb_s6_{}", Uuid::new_v4().simple()));
    storage
        .create_run(NewRun {
            id: Some(run_id.clone()),
            thread_id: thread_id.clone(),
            agent_session_id: session.id,
            status: RunStatus::Running,
            started_at: None,
        })
        .await
        .expect("create active run");
    run_id
}

async fn next_pending_approval(
    events_rx: &mut tokio::sync::broadcast::Receiver<HostEvent>,
) -> PendingRequestView {
    timeout(Duration::from_secs(5), async {
        loop {
            match events_rx.recv().await {
                Ok(HostEvent::RequestPending { request })
                    if request.kind == PendingRequestKind::Approval =>
                {
                    return request;
                }
                Ok(_) => {}
                Err(err) => panic!("scheduler event bus failed while awaiting approval: {err}"),
            }
        }
    })
    .await
    .expect("timed out waiting for HostEvent::RequestPending approval")
}

async fn mcp_call_tool(
    endpoint: &McpBridgeEndpoint,
    id: u64,
    name: &str,
    arguments: Value,
) -> Value {
    mcp_post_json(
        endpoint,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }),
    )
    .await
}

fn parse_mcp_ok_json(resp: &Value) -> Value {
    assert_eq!(
        resp["result"]["isError"],
        json!(false),
        "expected MCP tool success, got: {resp}"
    );
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .expect("MCP text content");
    serde_json::from_str(text).expect("parse MCP tool JSON result")
}

// ---------------------------------------------------------------------------
// Test 6 (Slice 6): Write MCP Tools Policy Matrix, ApprovalBridge & Snapshots
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kb_slice6_write_mcp_policy_matrix_and_approval_bridge() {
    // 0. CRITICAL SAFETY INVARIANT: NONE of the 5 write tools may EVER be auto-approved!
    for write_tool in [
        BUILTIN_TOOL_KB_WRITE_NOTE,
        BUILTIN_TOOL_KB_PROPOSE_BATCH,
        BUILTIN_TOOL_KB_RENAME_NOTE,
        BUILTIN_TOOL_KB_DELETE_NOTE,
        BUILTIN_TOOL_KB_UPSERT_SCHEMA,
    ] {
        assert!(
            !is_auto_approved_tool(write_tool),
            "SAFETY VIOLATION: write tool `{write_tool}` MUST NEVER be in BUILTIN_AUTO_APPROVE_TOOLS"
        );
        assert!(
            !is_auto_approved_tool(&format!("mcp__pigcode-mcp-bridge__{write_tool}")),
            "SAFETY VIOLATION: namespaced write tool `{write_tool}` MUST NEVER auto-approve"
        );
    }

    let profile_dir = TempDir::new().expect("profile dir");
    let workspace_dir = TempDir::new().expect("workspace dir");
    let mut host = boot_test_host(profile_dir.path()).await;
    let scheduler = host.scheduler().expect("scheduler").clone();
    let mut events_rx = scheduler.subscribe_events();

    // Setup Project A & Project B.
    let dir_a = workspace_dir.path().join("proj-a");
    let dir_b = workspace_dir.path().join("proj-b");
    fs::create_dir_all(&dir_a).expect("mkdir proj-a");
    fs::create_dir_all(&dir_b).expect("mkdir proj-b");

    let proj_a: ProjectAddResult = desktop_call(
        &host,
        desktop_only::PROJECT_ADD,
        &ProjectAddParams {
            root_path: dir_a.display().to_string(),
            name: Some("Project A".to_owned()),
        },
    )
    .await
    .expect("add proj A");
    let proj_b: ProjectAddResult = desktop_call(
        &host,
        desktop_only::PROJECT_ADD,
        &ProjectAddParams {
            root_path: dir_b.display().to_string(),
            name: Some("Project B".to_owned()),
        },
    )
    .await
    .expect("add proj B");

    let thread_a = host
        .storage()
        .expect("storage")
        .create_thread(NewThread {
            id: None,
            project_id: proj_a.project.id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "Slice 6 Matrix".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread A");
    let run_a = seed_active_run_for_thread(&host, &thread_a.id, &dir_a).await;

    // Create 4 KBs:
    // - kb_ro: mounted to A with read_only
    // - kb_appr: mounted to A with approval_write (+ ADR NoteType with required `status`)
    // - kb_auto: mounted to A with auto_write
    // - kb_other: mounted ONLY to B with auto_write (must be denied to Thread A!)
    let kb_ro_root = workspace_dir.path().join("kb-ro");
    let kb_appr_root = workspace_dir.path().join("kb-appr");
    let kb_auto_root = workspace_dir.path().join("kb-auto");
    let kb_other_root = workspace_dir.path().join("kb-other");

    let kb_ro: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "ReadOnly KB".to_owned(),
            root_path: Some(kb_ro_root.display().to_string()),
            description: Some("Strict read-only".to_owned()),
            global_enabled: Some(false),
            default_agent_policy: Some(KbAgentPolicy::ReadOnly),
            trash_retention_days: None,
        },
    )
    .await
    .expect("create kb_ro");
    let kb_appr: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "Approval KB".to_owned(),
            root_path: Some(kb_appr_root.display().to_string()),
            description: Some("Approval-gated writes".to_owned()),
            global_enabled: Some(false),
            default_agent_policy: Some(KbAgentPolicy::ReadOnly),
            trash_retention_days: None,
        },
    )
    .await
    .expect("create kb_appr");
    let kb_auto: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "AutoWrite KB".to_owned(),
            root_path: Some(kb_auto_root.display().to_string()),
            description: Some("Safe auto-write".to_owned()),
            global_enabled: Some(false),
            default_agent_policy: Some(KbAgentPolicy::AutoWrite),
            trash_retention_days: None,
        },
    )
    .await
    .expect("create kb_auto");
    let kb_other: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "Project B Private KB".to_owned(),
            root_path: Some(kb_other_root.display().to_string()),
            description: Some("Unmounted for A".to_owned()),
            global_enabled: Some(false),
            default_agent_policy: Some(KbAgentPolicy::AutoWrite),
            trash_retention_days: None,
        },
    )
    .await
    .expect("create kb_other");

    // Mount KBs (testing project_override ?? default_agent_policy on kb_appr).
    for (kb_id, proj_id, policy_override) in [
        (&kb_ro.kb.id, &proj_a.project.id, None),
        (
            &kb_appr.kb.id,
            &proj_a.project.id,
            Some(KbAgentPolicy::ApprovalWrite),
        ),
        (&kb_auto.kb.id, &proj_a.project.id, None),
        (&kb_other.kb.id, &proj_b.project.id, None),
    ] {
        let _: KbMountProjectResult = desktop_call(
            &host,
            desktop_only::KB_MOUNT_PROJECT,
            &KbMountProjectParams {
                kb_id: kb_id.clone(),
                project_id: proj_id.clone(),
                agent_policy_override: policy_override,
            },
        )
        .await
        .expect("mount kb");
    }

    // Add `adr` NoteType to kb_appr so soft diagnostics are verified on Agent writes.
    let _: KbTypeUpsertResult = desktop_call(
        &host,
        shared::KB_TYPE_UPSERT,
        &KbTypeUpsertParams {
            kb_id: kb_appr.kb.id.clone(),
            note_type: KbNoteType {
                schema_version: KB_SCHEMA_VERSION,
                slug: "adr".to_owned(),
                name: "ADR".to_owned(),
                icon: None,
                color: None,
                default_folder: Some("adr".to_owned()),
                default_template: None,
                fields: vec![KbFieldDef {
                    key: "status".to_owned(),
                    label: "Status".to_owned(),
                    kind: KbFieldKind::Select,
                    required: true,
                    multiple: false,
                    default_value: Some(json!("proposed")),
                    options: vec![
                        KbSelectOption {
                            value: "proposed".to_owned(),
                            label: "Proposed".to_owned(),
                            color: None,
                        },
                        KbSelectOption {
                            value: "accepted".to_owned(),
                            label: "Accepted".to_owned(),
                            color: None,
                        },
                    ],
                    target_types: Vec::new(),
                    description: None,
                }],
            },
        },
    )
    .await
    .expect("upsert adr type");

    // Seed initial notes in kb_ro, kb_appr, kb_auto, kb_other.
    for (kb_id, rel, body) in [
        (&kb_ro.kb.id, "seed.md", "# Seed\n\nImmutable.\n"),
        (
            &kb_appr.kb.id,
            "doc.md",
            "# Doc\n\n## Overview\n\nOriginal overview.\n\n## Details\n\nOriginal details.\n",
        ),
        (
            &kb_auto.kb.id,
            "auto.md",
            "# Auto\n\nInitial auto content.\n",
        ),
        (
            &kb_auto.kb.id,
            "ref-auto.md",
            "# Ref\n\nPoints to [[auto]].\n",
        ),
        (
            &kb_other.kb.id,
            "secret.md",
            "# Secret\n\nProject B only.\n",
        ),
    ] {
        let _: KbNoteCreateResult = desktop_call(
            &host,
            shared::KB_NOTE_CREATE,
            &KbNoteCreateParams {
                receipt_id: None,
                kb_id: kb_id.clone(),
                rel_path: rel.to_owned(),
                title: None,
                note_type: None,
                body: body.to_owned(),
                properties: None,
                tags: Vec::new(),
                aliases: Vec::new(),
                source: None,
            },
        )
        .await
        .expect("seed note");
    }

    let bridge = host.mcp_bridge_handle().expect("mcp_bridge_handle");
    let (_ctrl, cancel) = CancelSignal::channel();
    let run_context = ToolCallContext {
        host_id: host.host_id(),
        thread_id: thread_a.id.clone(),
        run_id: run_a.clone(),
        bot_id: None,
        initiator_kind: "user".to_owned(),
        root_run_id: None,
        handoff_depth: 0,
        permission_mode: None,
        plan_mode: false,
        workspace_path: None,
        activity_heartbeat: None,
        cancel,
    };
    let lease_a = bridge.issue_session_token(run_context.clone());

    // 1. Verify tools/list advertises all 10 KB MCP tools.
    let list_tools = mcp_post_json(
        lease_a.endpoint(),
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    )
    .await;
    let tool_names: Vec<String> = list_tools["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str().map(ToOwned::to_owned))
        .collect();
    for expected in [
        "kb_list",
        "kb_search",
        "kb_read_note",
        "kb_graph_neighbors",
        "kb_query_view",
        "kb_write_note",
        "kb_propose_batch",
        "kb_rename_note",
        "kb_delete_note",
        "kb_upsert_schema",
    ] {
        assert!(
            tool_names.iter().any(|n| n == expected),
            "tools/list missing `{expected}`: {tool_names:?}"
        );
    }

    // 2. Base route (no session token) MUST fail closed on all 5 write tools!
    let base_ep = bridge.endpoint();
    for (tool, args) in [
        (
            "kb_write_note",
            json!({ "kbId": kb_auto.kb.id.0, "relPath": "x.md", "content": "x" }),
        ),
        (
            "kb_propose_batch",
            json!({ "kbId": kb_auto.kb.id.0, "summary": "x", "ops": [{ "op": "create_note", "relPath": "x.md", "content": "x" }] }),
        ),
        (
            "kb_rename_note",
            json!({ "kbId": kb_auto.kb.id.0, "fromRelPath": "auto.md", "toRelPath": "auto2.md" }),
        ),
        (
            "kb_delete_note",
            json!({ "kbId": kb_auto.kb.id.0, "relPath": "auto.md" }),
        ),
        (
            "kb_upsert_schema",
            json!({ "kbId": kb_auto.kb.id.0, "kind": "note_type", "action": "delete", "slug": "adr" }),
        ),
    ] {
        let (status, _) = mcp_post(
            &base_ep,
            &json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": tool, "arguments": args }
            }),
        )
        .await;
        assert_eq!(status, hyper::StatusCode::UNAUTHORIZED, "{tool}");
    }

    // Auto-write on a library never overrides a planning or cancelled turn.
    for plan_mode in [true, false] {
        let (controller, cancel) = CancelSignal::channel();
        if !plan_mode {
            controller.cancel();
        }
        let lease = bridge.issue_session_token(ToolCallContext {
            plan_mode,
            cancel,
            ..run_context.clone()
        });
        let result = mcp_call_tool(
            lease.endpoint(),
            2,
            "kb_write_note",
            json!({ "kbId": kb_auto.kb.id.0, "relPath": "plan.md", "content": "draft" }),
        )
        .await;
        assert_eq!(
            result["result"]["isError"],
            json!(true),
            "plan_mode={plan_mode}"
        );
        assert!(!kb_auto_root.join("plan.md").exists());
        assert_eq!(scheduler.approvals().pending_waiter_count(), 0);
    }

    // 3. Same-host project scope isolation: Thread A CANNOT write to Project B's `kb_other`!
    let cross_proj = mcp_call_tool(
        lease_a.endpoint(),
        3,
        "kb_write_note",
        json!({ "kbId": kb_other.kb.id.0, "relPath": "hacked.md", "content": "nope" }),
    )
    .await;
    assert_eq!(cross_proj["result"]["isError"], json!(true));
    assert!(!kb_other_root.join("hacked.md").exists());

    // 4. `read_only` policy rejects ALL 5 write tools immediately with ZERO pending approvals!
    for (tool, args) in [
        (
            "kb_write_note",
            json!({ "kbId": kb_ro.kb.id.0, "relPath": "new.md", "content": "hi" }),
        ),
        (
            "kb_propose_batch",
            json!({ "kbId": kb_ro.kb.id.0, "summary": "ro test", "ops": [{ "op": "create_note", "relPath": "new.md", "content": "hi" }] }),
        ),
        (
            "kb_rename_note",
            json!({ "kbId": kb_ro.kb.id.0, "fromRelPath": "seed.md", "toRelPath": "seed2.md" }),
        ),
        (
            "kb_delete_note",
            json!({ "kbId": kb_ro.kb.id.0, "relPath": "seed.md" }),
        ),
        (
            "kb_upsert_schema",
            json!({
                "kbId": kb_ro.kb.id.0,
                "kind": "note_type",
                "noteType": { "schemaVersion": 1, "slug": "spec", "name": "Spec", "fields": [] }
            }),
        ),
    ] {
        let resp = mcp_call_tool(lease_a.endpoint(), 4, tool, args).await;
        assert_eq!(
            resp["result"]["isError"],
            json!(true),
            "read_only KB must immediately reject `{tool}`: {resp}"
        );
    }
    assert!(!kb_ro_root.join("new.md").exists());
    assert!(kb_ro_root.join("seed.md").is_file());
    assert_eq!(scheduler.approvals().pending_waiter_count(), 0);

    // 5. `approval_write` -> Reject leaves disk untouched!
    let ep_clone = lease_a.endpoint().clone();
    let kb_appr_id = kb_appr.kb.id.0.clone();
    let write_reject_task = tokio::spawn(async move {
        mcp_call_tool(
            &ep_clone,
            5,
            "kb_write_note",
            json!({
                "kbId": kb_appr_id,
                "relPath": "adr/0001-rejected.md",
                "content": "# Rejected\n",
                "noteType": "adr",
                "summary": "Propose ADR 0001"
            }),
        )
        .await
    });

    let pending = next_pending_approval(&mut events_rx).await;
    let appr_payload = pending.approval.as_ref().expect("approval payload");
    assert_eq!(appr_payload.tool_name, "kb_write_note");
    assert!(!appr_payload.allows_session_grant);
    let input_json = appr_payload.input.as_ref().expect("structured input");
    assert_eq!(input_json["kind"], json!("kb_batch_diff"));
    assert_eq!(input_json["tool"], json!("kb_write_note"));
    assert_eq!(input_json["kbId"], json!(kb_appr.kb.id.0));
    assert_eq!(input_json["effectivePolicy"], json!("approval_write"));
    assert_eq!(input_json["highRisk"], json!(false));
    assert_eq!(input_json["items"][0]["op"], json!("create_note"));
    assert!(
        input_json["items"][0]["diff"]
            .as_str()
            .expect("diff")
            .contains("+# Rejected")
    );
    // Soft diagnostic for missing required `status` field on `adr` NoteType!
    assert!(
        !input_json["items"][0]["diagnostics"]
            .as_array()
            .expect("diagnostics")
            .is_empty(),
        "preview must report soft Schema diagnostics"
    );

    let _: RunRespondApprovalResult = desktop_call(
        &host,
        shared::RUN_RESPOND_APPROVAL,
        &json!({
            "requestId": pending.id.0,
            "decision": ApprovalDecision::Deny,
            "reason": "not ready yet"
        }),
    )
    .await
    .expect("deny approval");

    let reject_resp = write_reject_task.await.expect("join reject task");
    assert_eq!(reject_resp["result"]["isError"], json!(true));
    assert!(
        !kb_appr_root.join("adr/0001-rejected.md").exists(),
        "rejected write MUST leave disk completely untouched"
    );

    // 6. `approval_write` -> Approve section edit + properties patch applies & records AgentWrite snapshot!
    let ep_clone = lease_a.endpoint().clone();
    let kb_appr_id = kb_appr.kb.id.0.clone();
    let write_approve_task = tokio::spawn(async move {
        mcp_call_tool(
            &ep_clone,
            6,
            "kb_write_note",
            json!({
                "kbId": kb_appr_id,
                "relPath": "doc.md",
                "section": { "heading": "Overview", "content": "Updated overview via section edit.", "mode": "replace" },
                "noteType": "adr",
                "propertiesPatch": { "status": "accepted" },
                "baseRevision": 1
            }),
        )
        .await
    });

    let pending2 = next_pending_approval(&mut events_rx).await;
    assert_eq!(
        pending2.approval.as_ref().expect("payload").tool_name,
        "kb_write_note"
    );
    let _: RunRespondApprovalResult = desktop_call(
        &host,
        shared::RUN_RESPOND_APPROVAL,
        &json!({
            "requestId": pending2.id.0,
            "decision": ApprovalDecision::AllowOnce
        }),
    )
    .await
    .expect("approve write");

    let approve_json = parse_mcp_ok_json(&write_approve_task.await.expect("join approve task"));
    assert_eq!(approve_json["op"], json!("update_note"));
    assert_eq!(approve_json["revision"], json!(2));
    assert!(
        approve_json["snapshotId"]
            .as_str()
            .is_some_and(|s| s.starts_with("snap_"))
    );
    assert!(
        approve_json["diagnostics"]
            .as_array()
            .expect("diagnostics")
            .is_empty(),
        "valid status=accepted should yield 0 diagnostics"
    );
    let doc_on_disk = fs::read_to_string(kb_appr_root.join("doc.md")).expect("read doc.md");
    assert!(doc_on_disk.contains("Updated overview via section edit."));
    assert!(doc_on_disk.contains("Original details."));
    assert!(doc_on_disk.contains("status: accepted"));

    let hist_doc: KbHistoryListResult = desktop_call(
        &host,
        shared::KB_HISTORY_LIST,
        &KbHistoryListParams {
            kb_id: kb_appr.kb.id.clone(),
            note_key: None,
            rel_path: Some("doc.md".to_owned()),
            batch_group_id: None,
            limit: Some(5),
        },
    )
    .await
    .expect("history list doc.md");
    assert!(
        hist_doc
            .snapshots
            .iter()
            .any(|s| s.reason == KbSnapshotReason::AgentWrite && s.actor.starts_with("agent:")),
        "must record mandatory pre-write AgentWrite snapshot: {:?}",
        hist_doc.snapshots
    );

    // 7. `auto_write` fast-path: kb_write_note, small (<=5) safe kb_propose_batch, low-impact rename!
    let auto_write_resp = mcp_call_tool(
        lease_a.endpoint(),
        7,
        "kb_write_note",
        json!({
            "kbId": kb_auto.kb.id.0,
            "relPath": "auto.md",
            "body": "# Auto\n\nFast-path auto-written v2.\n",
            "baseRevision": 1
        }),
    )
    .await;
    let auto_write_json = parse_mcp_ok_json(&auto_write_resp);
    assert_eq!(auto_write_json["revision"], json!(2));
    assert!(auto_write_json["snapshotId"].as_str().is_some());

    // Small safe batch (3 ops <= 5, no delete, no schema) fast-paths without approval!
    let auto_batch_resp = mcp_call_tool(
        lease_a.endpoint(),
        8,
        "kb_propose_batch",
        json!({
            "kbId": kb_auto.kb.id.0,
            "summary": "Safe 3-op batch",
            "ops": [
                { "op": "create_note", "relPath": "notes/b1.md", "content": "# B1\n" },
                { "op": "create_note", "relPath": "notes/b2.md", "content": "# B2\n" },
                { "op": "patch_properties", "relPath": "auto.md", "propertiesPatch": { "owner": "agent" } }
            ]
        }),
    )
    .await;
    let auto_batch_json = parse_mcp_ok_json(&auto_batch_resp);
    assert_eq!(auto_batch_json["appliedCount"], json!(3));
    assert_eq!(auto_batch_json["excludedCount"], json!(0));
    assert!(
        auto_batch_json["batchGroupId"]
            .as_str()
            .is_some_and(|s| s.starts_with("bg_"))
    );
    assert!(kb_auto_root.join("notes/b1.md").is_file());
    assert!(kb_auto_root.join("notes/b2.md").is_file());

    // Low-impact rename (1 backlink <= 5) fast-paths under auto_write!
    let auto_rename_resp = mcp_call_tool(
        lease_a.endpoint(),
        9,
        "kb_rename_note",
        json!({
            "kbId": kb_auto.kb.id.0,
            "fromRelPath": "auto.md",
            "toRelPath": "auto-renamed.md"
        }),
    )
    .await;
    let auto_rename_json = parse_mcp_ok_json(&auto_rename_resp);
    assert_eq!(auto_rename_json["updatedBacklinks"], json!(1));
    assert!(kb_auto_root.join("auto-renamed.md").is_file());
    assert_eq!(scheduler.approvals().pending_waiter_count(), 0);

    drop(lease_a);
    host.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 7 (Slice 6): High-Risk Forced-Approval Floor under `auto_write`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kb_slice6_high_risk_forced_approval_floor_under_auto_write() {
    let profile_dir = TempDir::new().expect("profile dir");
    let workspace_dir = TempDir::new().expect("workspace dir");
    let mut host = boot_test_host(profile_dir.path()).await;
    let scheduler = host.scheduler().expect("scheduler").clone();
    let mut events_rx = scheduler.subscribe_events();

    let proj_dir = workspace_dir.path().join("proj-hr");
    fs::create_dir_all(&proj_dir).expect("mkdir proj-hr");
    let proj: ProjectAddResult = desktop_call(
        &host,
        desktop_only::PROJECT_ADD,
        &ProjectAddParams {
            root_path: proj_dir.display().to_string(),
            name: Some("HighRisk Repo".to_owned()),
        },
    )
    .await
    .expect("project.add");

    let thread = host
        .storage()
        .expect("storage")
        .create_thread(NewThread {
            id: None,
            project_id: proj.project.id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "High Risk Floor Test".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread");
    let run_id = seed_active_run_for_thread(&host, &thread.id, &proj_dir).await;

    let kb_root = workspace_dir.path().join("kb-auto-hr");
    let kb: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "AutoWrite HighRisk KB".to_owned(),
            root_path: Some(kb_root.display().to_string()),
            description: Some("AutoWrite with strict high-risk floor".to_owned()),
            global_enabled: Some(true),
            default_agent_policy: Some(KbAgentPolicy::AutoWrite),
            trash_retention_days: Some(30),
        },
    )
    .await
    .expect("create auto_write kb");

    // Seed target note + 6 referencing notes (> 5 backlinks!) + a deletable note.
    let _: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb.kb.id.clone(),
            rel_path: "hub.md".to_owned(),
            title: None,
            note_type: None,
            body: "# Hub\n\nWidely linked central note.\n".to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("create hub");
    for i in 1..=6 {
        let _: KbNoteCreateResult = desktop_call(
            &host,
            shared::KB_NOTE_CREATE,
            &KbNoteCreateParams {
                receipt_id: None,
                kb_id: kb.kb.id.clone(),
                rel_path: format!("refs/ref-{i}.md"),
                title: None,
                note_type: None,
                body: format!("# Ref {i}\n\nReferences [[hub]].\n"),
                properties: None,
                tags: Vec::new(),
                aliases: Vec::new(),
                source: None,
            },
        )
        .await
        .expect("create ref note");
    }
    let _: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb.kb.id.clone(),
            rel_path: "obsolete.md".to_owned(),
            title: None,
            note_type: None,
            body: "# Obsolete\n\nCandidate for soft-delete.\n".to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("create obsolete");

    let bridge = host.mcp_bridge_handle().expect("mcp_bridge_handle");
    let (_ctrl, cancel) = CancelSignal::channel();
    let lease = bridge.issue_session_token(ToolCallContext {
        host_id: host.host_id(),
        thread_id: thread.id.clone(),
        run_id,
        bot_id: None,
        initiator_kind: "user".to_owned(),
        root_run_id: None,
        handoff_depth: 0,
        permission_mode: None,
        plan_mode: false,
        workspace_path: None,
        activity_heartbeat: None,
        cancel,
    });

    // 1. `kb_delete_note` under `auto_write` MUST force approval & soft-delete to trash!
    let ep = lease.endpoint().clone();
    let kb_id_str = kb.kb.id.0.clone();
    let del_task = tokio::spawn(async move {
        mcp_call_tool(
            &ep,
            101,
            "kb_delete_note",
            json!({ "kbId": kb_id_str, "relPath": "obsolete.md" }),
        )
        .await
    });
    let req_del = next_pending_approval(&mut events_rx).await;
    let p_del = req_del.approval.as_ref().expect("delete payload");
    assert_eq!(p_del.tool_name, "kb_delete_note");
    assert_eq!(p_del.risk_level.as_deref(), Some("high"));
    let in_del = p_del.input.as_ref().expect("input");
    assert_eq!(in_del["highRisk"], json!(true));
    assert_eq!(in_del["effectivePolicy"], json!("auto_write"));
    assert_eq!(in_del["highRiskReasons"], json!(["delete_note"]));
    assert_eq!(in_del["items"][0]["op"], json!("delete_note"));

    let _: RunRespondApprovalResult = desktop_call(
        &host,
        shared::RUN_RESPOND_APPROVAL,
        &json!({ "requestId": req_del.id.0, "decision": ApprovalDecision::AllowOnce }),
    )
    .await
    .expect("approve delete");
    let del_json = parse_mcp_ok_json(&del_task.await.expect("join del"));
    assert_eq!(del_json["deleted"], json!(true));
    assert!(del_json["snapshotId"].as_str().is_some());
    assert!(!kb_root.join("obsolete.md").exists());

    // Confirm soft-delete (present in trash, restorable!).
    let trash: KbTrashListResult = desktop_call(
        &host,
        shared::KB_TRASH_LIST,
        &KbTrashListParams {
            kb_id: kb.kb.id.clone(),
        },
    )
    .await
    .expect("list trash");
    assert_eq!(trash.items.len(), 1);
    assert_eq!(trash.items[0].original_path, "obsolete.md");
    let _: KbNoteRestoreResult = desktop_call(
        &host,
        shared::KB_NOTE_RESTORE,
        &KbNoteRestoreParams {
            kb_id: kb.kb.id.clone(),
            trash_id: trash.items[0].id.clone(),
            target_rel_path: None,
        },
    )
    .await
    .expect("restore from trash");
    assert!(kb_root.join("obsolete.md").is_file());

    // 2. `kb_upsert_schema` under `auto_write` MUST force approval with JSON diff preview!
    let ep = lease.endpoint().clone();
    let kb_id_str = kb.kb.id.0.clone();
    let schema_task = tokio::spawn(async move {
        mcp_call_tool(
            &ep,
            102,
            "kb_upsert_schema",
            json!({
                "kbId": kb_id_str,
                "kind": "note_type",
                "noteType": {
                    "schemaVersion": 1,
                    "slug": "rfc",
                    "name": "RFC Proposal",
                    "fields": [
                        { "key": "owner", "label": "Owner", "kind": "text", "required": true }
                    ]
                }
            }),
        )
        .await
    });
    let req_schema = next_pending_approval(&mut events_rx).await;
    let p_schema = req_schema.approval.as_ref().expect("schema payload");
    assert_eq!(p_schema.tool_name, "kb_upsert_schema");
    assert_eq!(p_schema.risk_level.as_deref(), Some("high"));
    let in_schema = p_schema.input.as_ref().expect("input");
    assert_eq!(in_schema["highRisk"], json!(true));
    assert_eq!(in_schema["items"][0]["op"], json!("upsert_type"));
    assert_eq!(
        in_schema["items"][0]["relPath"],
        json!(".pigcode-kb/types/rfc.json")
    );
    assert!(
        in_schema["items"][0]["diff"]
            .as_str()
            .expect("json diff")
            .contains("\"slug\": \"rfc\"")
    );
    let _: RunRespondApprovalResult = desktop_call(
        &host,
        shared::RUN_RESPOND_APPROVAL,
        &json!({ "requestId": req_schema.id.0, "decision": ApprovalDecision::AllowOnce }),
    )
    .await
    .expect("approve schema");
    let schema_json = parse_mcp_ok_json(&schema_task.await.expect("join schema"));
    assert_eq!(schema_json["slug"], json!("rfc"));
    assert!(kb_root.join(".pigcode-kb/types/rfc.json").is_file());

    // 3. 6-op `kb_propose_batch` (> 5 ops) under `auto_write` MUST force single-card approval!
    let ep = lease.endpoint().clone();
    let kb_id_str = kb.kb.id.0.clone();
    let batch6_task = tokio::spawn(async move {
        let ops: Vec<Value> = (1..=6)
            .map(|i| {
                json!({
                    "op": "create_note",
                    "relPath": format!("bulk/note-{i}.md"),
                    "content": format!("# Bulk {i}\n")
                })
            })
            .collect();
        mcp_call_tool(
            &ep,
            103,
            "kb_propose_batch",
            json!({ "kbId": kb_id_str, "summary": "Create 6 notes", "ops": ops }),
        )
        .await
    });
    let req_b6 = next_pending_approval(&mut events_rx).await;
    let in_b6 = req_b6
        .approval
        .as_ref()
        .expect("b6")
        .input
        .as_ref()
        .expect("b6 input");
    assert_eq!(in_b6["highRisk"], json!(true));
    assert_eq!(in_b6["highRiskReasons"], json!(["batch_size_exceeds_5"]));
    assert_eq!(in_b6["items"].as_array().expect("items").len(), 6);
    // Reject -> zero of the 6 notes created!
    let _: RunRespondApprovalResult = desktop_call(
        &host,
        shared::RUN_RESPOND_APPROVAL,
        &json!({ "requestId": req_b6.id.0, "decision": ApprovalDecision::Deny }),
    )
    .await
    .expect("deny batch 6");
    let b6_resp = batch6_task.await.expect("join b6");
    assert_eq!(b6_resp["result"]["isError"], json!(true));
    assert!(!kb_root.join("bulk/note-1.md").exists());

    // 4. Small 2-op `kb_propose_batch` containing a `delete_note` MUST force approval under `auto_write`!
    let ep = lease.endpoint().clone();
    let kb_id_str = kb.kb.id.0.clone();
    let batch_del_task = tokio::spawn(async move {
        mcp_call_tool(
            &ep,
            104,
            "kb_propose_batch",
            json!({
                "kbId": kb_id_str,
                "summary": "Create replacement + delete old",
                "ops": [
                    { "op": "create_note", "relPath": "replacement.md", "content": "# New\n" },
                    { "op": "delete_note", "relPath": "obsolete.md" }
                ]
            }),
        )
        .await
    });
    let req_bdel = next_pending_approval(&mut events_rx).await;
    let in_bdel = req_bdel
        .approval
        .as_ref()
        .expect("bdel")
        .input
        .as_ref()
        .expect("bdel input");
    assert_eq!(in_bdel["highRisk"], json!(true));
    assert!(
        in_bdel["highRiskReasons"]
            .as_array()
            .expect("reasons")
            .contains(&json!("delete_note"))
    );
    let _: RunRespondApprovalResult = desktop_call(
        &host,
        shared::RUN_RESPOND_APPROVAL,
        &json!({ "requestId": req_bdel.id.0, "decision": ApprovalDecision::Deny }),
    )
    .await
    .expect("deny bdel");
    let _ = batch_del_task.await.expect("join bdel");
    assert!(kb_root.join("obsolete.md").is_file());

    // 5. `kb_rename_note` with 6 backlinks (> 5) under `auto_write` MUST force approval!
    let ep = lease.endpoint().clone();
    let kb_id_str = kb.kb.id.0.clone();
    let rename_task = tokio::spawn(async move {
        mcp_call_tool(
            &ep,
            105,
            "kb_rename_note",
            json!({
                "kbId": kb_id_str,
                "fromRelPath": "hub.md",
                "toRelPath": "core/central-hub.md"
            }),
        )
        .await
    });
    let req_ren = next_pending_approval(&mut events_rx).await;
    let p_ren = req_ren.approval.as_ref().expect("rename payload");
    assert_eq!(p_ren.tool_name, "kb_rename_note");
    assert_eq!(p_ren.risk_level.as_deref(), Some("high"));
    let in_ren = p_ren.input.as_ref().expect("rename input");
    assert_eq!(in_ren["highRisk"], json!(true));
    assert_eq!(
        in_ren["highRiskReasons"],
        json!(["rename_backlinks_exceeds_5"])
    );
    assert_eq!(in_ren["items"][0]["affectedBacklinks"], json!(6));
    assert_eq!(
        in_ren["items"][0]["affectedPaths"]
            .as_array()
            .expect("affectedPaths")
            .len(),
        6
    );
    let _: RunRespondApprovalResult = desktop_call(
        &host,
        shared::RUN_RESPOND_APPROVAL,
        &json!({ "requestId": req_ren.id.0, "decision": ApprovalDecision::AllowOnce }),
    )
    .await
    .expect("approve rename");
    let ren_json = parse_mcp_ok_json(&rename_task.await.expect("join rename"));
    assert_eq!(ren_json["updatedBacklinks"], json!(6));
    assert!(kb_root.join("core/central-hub.md").is_file());
    assert!(!kb_root.join("hub.md").exists());
    let ref1 = fs::read_to_string(kb_root.join("refs/ref-1.md")).expect("read ref-1");
    assert!(ref1.contains("central-hub"));

    drop(lease);
    host.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 8 (Slice 6): Batch Partial Exclusion (`excludedIndices`) + Atomic Rollback
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kb_slice6_batch_partial_exclusion_and_atomic_one_click_rollback() {
    let profile_dir = TempDir::new().expect("profile dir");
    let workspace_dir = TempDir::new().expect("workspace dir");
    let mut host = boot_test_host(profile_dir.path()).await;
    let scheduler = host.scheduler().expect("scheduler").clone();
    let mut events_rx = scheduler.subscribe_events();

    let proj_dir = workspace_dir.path().join("proj-batch");
    fs::create_dir_all(&proj_dir).expect("mkdir proj-batch");
    let proj: ProjectAddResult = desktop_call(
        &host,
        desktop_only::PROJECT_ADD,
        &ProjectAddParams {
            root_path: proj_dir.display().to_string(),
            name: Some("Batch Repo".to_owned()),
        },
    )
    .await
    .expect("project.add");

    let thread = host
        .storage()
        .expect("storage")
        .create_thread(NewThread {
            id: None,
            project_id: proj.project.id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "Partial Exclusion Test".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread");
    let run_id = seed_active_run_for_thread(&host, &thread.id, &proj_dir).await;

    let kb_root = workspace_dir.path().join("kb-batch");
    let kb: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "Batch Rollback KB".to_owned(),
            root_path: Some(kb_root.display().to_string()),
            description: Some("Testing partial exclusion & atomic batch rollback".to_owned()),
            global_enabled: Some(true),
            default_agent_policy: Some(KbAgentPolicy::ApprovalWrite),
            trash_retention_days: Some(30),
        },
    )
    .await
    .expect("create kb");

    let keep_untouched_before = "# Keep Me\n\nMust stay byte-identical when excluded.\n";
    let patch_before = "# Patch Target\n\nOriginal body.\n";
    for (rel, body) in [
        ("keep-me.md", keep_untouched_before),
        ("patch-me.md", patch_before),
    ] {
        let _: KbNoteCreateResult = desktop_call(
            &host,
            shared::KB_NOTE_CREATE,
            &KbNoteCreateParams {
                receipt_id: None,
                kb_id: kb.kb.id.clone(),
                rel_path: rel.to_owned(),
                title: None,
                note_type: None,
                body: body.to_owned(),
                properties: None,
                tags: Vec::new(),
                aliases: Vec::new(),
                source: None,
            },
        )
        .await
        .expect("seed batch note");
    }

    let bridge = host.mcp_bridge_handle().expect("mcp_bridge_handle");
    let (_ctrl, cancel) = CancelSignal::channel();
    let lease = bridge.issue_session_token(ToolCallContext {
        host_id: host.host_id(),
        thread_id: thread.id.clone(),
        run_id,
        bot_id: None,
        initiator_kind: "user".to_owned(),
        root_run_id: None,
        handoff_depth: 0,
        permission_mode: None,
        plan_mode: false,
        workspace_path: None,
        activity_heartbeat: None,
        cancel,
    });

    // Propose 4-op batch: [0: create_note, 1: update_note (WILL EXCLUDE!), 2: patch_properties, 3: upsert_type].
    let ep = lease.endpoint().clone();
    let kb_id_str = kb.kb.id.0.clone();
    let batch_task = tokio::spawn(async move {
        mcp_call_tool(
            &ep,
            201,
            "kb_propose_batch",
            json!({
                "kbId": kb_id_str,
                "summary": "4-op batch with partial exclusion",
                "ops": [
                    { "op": "create_note", "relPath": "created-in-batch.md", "content": "# Created\n\nNew content.\n" },
                    { "op": "update_note", "relPath": "keep-me.md", "content": "# Overwritten\n" },
                    { "op": "patch_properties", "relPath": "patch-me.md", "propertiesPatch": { "stage": "reviewed" } },
                    {
                        "op": "upsert_type",
                        "noteType": {
                            "schemaVersion": 1,
                            "slug": "runbook",
                            "name": "Runbook",
                            "fields": []
                        }
                    }
                ]
            }),
        )
        .await
    });

    let pending = next_pending_approval(&mut events_rx).await;
    let payload_in = pending
        .approval
        .as_ref()
        .expect("payload")
        .input
        .as_ref()
        .expect("input");
    assert_eq!(payload_in["allowPartialExclusion"], json!(true));
    assert_eq!(payload_in["items"].as_array().expect("items").len(), 4);

    // Approve via Desktop RPC passing `updatedInput: { excludedIndices: [1] }`!
    let _: RunRespondApprovalResult = desktop_call(
        &host,
        shared::RUN_RESPOND_APPROVAL,
        &json!({
            "requestId": pending.id.0,
            "decision": ApprovalDecision::AllowOnce,
            "updatedInput": {
                "excludedIndices": [1]
            }
        }),
    )
    .await
    .expect("approve with excludedIndices=[1]");

    let batch_json = parse_mcp_ok_json(&batch_task.await.expect("join batch"));
    assert_eq!(batch_json["appliedCount"], json!(3));
    assert_eq!(batch_json["excludedCount"], json!(1));
    assert_eq!(batch_json["results"][0]["status"], json!("applied"));
    assert_eq!(batch_json["results"][1]["status"], json!("excluded"));
    assert_eq!(batch_json["results"][2]["status"], json!("applied"));
    assert_eq!(batch_json["results"][3]["status"], json!("applied"));
    let batch_group_id = batch_json["batchGroupId"]
        .as_str()
        .expect("batchGroupId")
        .to_owned();

    // Verify excluded item [1] was NEVER modified on disk, while [0], [2], [3] WERE applied!
    assert_eq!(
        fs::read_to_string(kb_root.join("keep-me.md")).expect("read keep-me"),
        keep_untouched_before
    );
    assert!(kb_root.join("created-in-batch.md").is_file());
    assert!(
        fs::read_to_string(kb_root.join("patch-me.md"))
            .expect("read patch-me")
            .contains("stage: reviewed")
    );
    assert!(kb_root.join(".pigcode-kb/types/runbook.json").is_file());

    // 1-click atomic rollback of the ENTIRE batch via `kb.history.restore(batchGroupId)`!
    let rolled: KbHistoryRestoreResult = desktop_call(
        &host,
        shared::KB_HISTORY_RESTORE,
        &KbHistoryRestoreParams {
            kb_id: kb.kb.id.clone(),
            snapshot_id: None,
            batch_group_id: Some(batch_group_id),
        },
    )
    .await
    .expect("atomic rollback of batchGroupId");
    assert!(rolled.restored_count >= 3);

    // Every applied op [0], [2], [3] is cleanly undone!
    assert!(
        !kb_root.join("created-in-batch.md").exists(),
        "batch rollback must delete newly created note"
    );
    assert_eq!(
        fs::read_to_string(kb_root.join("patch-me.md")).expect("read restored patch-me"),
        patch_before,
        "batch rollback must restore exact pre-batch note content"
    );
    assert!(
        !kb_root.join(".pigcode-kb/types/runbook.json").exists(),
        "batch rollback must remove newly created NoteType schema"
    );
    assert_eq!(
        fs::read_to_string(kb_root.join("keep-me.md")).expect("read keep-me"),
        keep_untouched_before
    );

    // Also verify Mobile RPC JSON `reason` fallback (`{"excludedIndices":[0]}`) for typed clients!
    let mobile_peer = make_mobile_peer("batch-s6");
    let ep = lease.endpoint().clone();
    let kb_id_str = kb.kb.id.0.clone();
    let mobile_batch_task = tokio::spawn(async move {
        mcp_call_tool(
            &ep,
            202,
            "kb_propose_batch",
            json!({
                "kbId": kb_id_str,
                "summary": "Mobile typed reason fallback batch",
                "ops": [
                    { "op": "create_note", "relPath": "skip-mobile.md", "content": "# Skip\n" },
                    { "op": "create_note", "relPath": "keep-mobile.md", "content": "# Keep\n" }
                ]
            }),
        )
        .await
    });
    let pending_m = next_pending_approval(&mut events_rx).await;
    let _: RunRespondApprovalResult = mobile_call(
        &host,
        &mobile_peer,
        shared::RUN_RESPOND_APPROVAL,
        &json!({
            "requestId": pending_m.id.0,
            "decision": ApprovalDecision::AllowOnce,
            "reason": "{\"excludedIndices\":[0]}"
        }),
    )
    .await
    .expect("mobile approve with JSON reason excludedIndices");
    let mobile_json = parse_mcp_ok_json(&mobile_batch_task.await.expect("join mobile batch"));
    assert_eq!(mobile_json["appliedCount"], json!(1));
    assert_eq!(mobile_json["excludedCount"], json!(1));
    assert!(!kb_root.join("skip-mobile.md").exists());
    assert!(kb_root.join("keep-mobile.md").is_file());

    drop(lease);
    host.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 9 (Slice 6): Concise Run System-Prompt KB Manifest Injection & Isolation
// ---------------------------------------------------------------------------

struct CapturingPromptAdapter {
    captured_prompts: Arc<Mutex<Vec<String>>>,
    captured_mcp_urls: Arc<Mutex<Vec<Option<String>>>>,
    control: Option<Arc<turns::CaptureControl>>,
}

impl AgentAdapter for CapturingPromptAdapter {
    fn id(&self) -> &str {
        "kb-capture-mock"
    }

    fn display_name(&self) -> &str {
        "KB Capture Mock"
    }

    fn features(&self) -> AgentFeatures {
        AgentFeatures {
            mcp_http: true,
            ..AgentFeatures::default()
        }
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
        request: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
        Box::pin(async move {
            Ok(AdapterSessionHandle {
                session_id: format!("sess_{}", request.host_session_id),
                native_session_id: Some(format!("native_{}", request.host_session_id)),
                live_only: true,
            })
        })
    }

    fn send<'a>(
        &'a self,
        request: SendTurnRequest,
        _sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        let prompts = Arc::clone(&self.captured_prompts);
        let urls = Arc::clone(&self.captured_mcp_urls);
        let control = self.control.clone();
        Box::pin(async move {
            prompts
                .lock()
                .expect("lock prompts")
                .push(request.prompt.clone());
            if let Some(control) = control {
                control
                    .on_send(request.mcp_endpoint.as_ref().unwrap().clone())
                    .await;
            }
            urls.lock()
                .expect("lock urls")
                .push(request.mcp_endpoint.map(|e| e.url));
            Ok(TurnOutcome {
                native_session_id: request.native_session_id,
                final_text: Some("captured".to_owned()),
                stop_reason: Some("end_turn".to_owned()),
                dispose_after_turn: false,
                usage: None,
            })
        })
    }

    fn steer_turn<'a>(
        &'a self,
        request: pigcode_host::agents::adapter::SteerTurnRequest,
    ) -> BoxFuture<'a, Result<bool, AgentError>> {
        Box::pin(async move {
            self.captured_prompts.lock().unwrap().push(request.prompt);
            Ok(self
                .control
                .as_ref()
                .is_some_and(|c| !c.reject_steer.load(std::sync::atomic::Ordering::Acquire)))
        })
    }

    fn interrupt<'a>(
        &'a self,
        _session_id: &'a str,
        _run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }

    fn dispose<'a>(&'a self, _session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn kb_slice6_concise_run_manifest_injection_zero_body_leak_and_scope_isolation() {
    let profile_dir = TempDir::new().expect("profile dir");
    let workspace_dir = TempDir::new().expect("workspace dir");

    let captured_prompts = Arc::new(Mutex::new(Vec::new()));
    let captured_mcp_urls = Arc::new(Mutex::new(Vec::new()));
    let mock_adapter = Arc::new(CapturingPromptAdapter {
        captured_prompts: Arc::clone(&captured_prompts),
        control: None,
        captured_mcp_urls: Arc::clone(&captured_mcp_urls),
    });

    let mut cfg = HostConfig::local_default();
    cfg.profile_dir = profile_dir.path().to_path_buf();
    cfg.db_path = Some(profile_dir.path().join("pigcode.db"));
    cfg.lan_port = None;
    let mut opts = HostStartOptions::new(cfg);
    opts.lan_config_override = Some(None);
    opts.orphan_sweep_grace = Duration::from_millis(50);
    opts.shutdown_grace = Duration::from_millis(200);
    opts.extra_adapters.push(mock_adapter);

    let mut host = HostRuntime::start_with_options(opts)
        .await
        .expect("start host with capturing adapter");

    let dir_a = workspace_dir.path().join("proj-manifest-a");
    let dir_b = workspace_dir.path().join("proj-manifest-b");
    fs::create_dir_all(&dir_a).expect("mkdir a");
    fs::create_dir_all(&dir_b).expect("mkdir b");

    let proj_a: ProjectAddResult = desktop_call(
        &host,
        desktop_only::PROJECT_ADD,
        &ProjectAddParams {
            root_path: dir_a.display().to_string(),
            name: Some("Alpha".to_owned()),
        },
    )
    .await
    .expect("add proj A");
    let proj_b: ProjectAddResult = desktop_call(
        &host,
        desktop_only::PROJECT_ADD,
        &ProjectAddParams {
            root_path: dir_b.display().to_string(),
            name: Some("Beta".to_owned()),
        },
    )
    .await
    .expect("add proj B");

    let thread_a = host
        .storage()
        .expect("storage")
        .create_thread(NewThread {
            id: None,
            project_id: proj_a.project.id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "Alpha Manifest Run".to_owned(),
            default_agent_id: "kb-capture-mock".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("thread A");
    let thread_b = host
        .storage()
        .expect("storage")
        .create_thread(NewThread {
            id: None,
            project_id: proj_b.project.id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "Beta Empty Manifest Run".to_owned(),
            default_agent_id: "kb-capture-mock".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("thread B");

    let kb_alpha_root = workspace_dir.path().join("kb-manifest-alpha");
    let kb_beta_root = workspace_dir.path().join("kb-manifest-beta");
    let kb_alpha: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "Alpha Architecture KB".to_owned(),
            root_path: Some(kb_alpha_root.display().to_string()),
            description: Some("Design specs for Alpha".to_owned()),
            global_enabled: Some(false),
            default_agent_policy: Some(KbAgentPolicy::ReadOnly),
            trash_retention_days: None,
        },
    )
    .await
    .expect("create kb_alpha");
    let kb_beta: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "Beta Secret KB".to_owned(),
            root_path: Some(kb_beta_root.display().to_string()),
            description: Some("Private to Beta".to_owned()),
            global_enabled: Some(false),
            default_agent_policy: Some(KbAgentPolicy::AutoWrite),
            trash_retention_days: None,
        },
    )
    .await
    .expect("create kb_beta");

    // Mount kb_alpha ONLY onto Project A (with approval_write override). Leave Project B with ZERO visible KBs!
    let _: KbMountProjectResult = desktop_call(
        &host,
        desktop_only::KB_MOUNT_PROJECT,
        &KbMountProjectParams {
            kb_id: kb_alpha.kb.id.clone(),
            project_id: proj_a.project.id.clone(),
            agent_policy_override: Some(KbAgentPolicy::ApprovalWrite),
        },
    )
    .await
    .expect("mount kb_alpha -> A");

    let _: KbTypeUpsertResult = desktop_call(
        &host,
        shared::KB_TYPE_UPSERT,
        &KbTypeUpsertParams {
            kb_id: kb_alpha.kb.id.clone(),
            note_type: KbNoteType {
                schema_version: KB_SCHEMA_VERSION,
                slug: "adr".to_owned(),
                name: "ADR".to_owned(),
                icon: None,
                color: None,
                default_folder: None,
                default_template: None,
                fields: Vec::new(),
            },
        },
    )
    .await
    .expect("upsert adr type");

    let _: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_alpha.kb.id.clone(),
            rel_path: "adr/alpha-spec.md".to_owned(),
            title: Some("Alpha Spec".to_owned()),
            note_type: Some("adr".to_owned()),
            body: "# Alpha Spec\n\nALPHA_SECRET_BODY_NEVER_INJECT_INTO_PROMPT\n".to_owned(),
            properties: None,
            tags: vec!["architecture".to_owned()],
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("create alpha note");

    let _: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_beta.kb.id.clone(),
            rel_path: "beta.md".to_owned(),
            title: None,
            note_type: None,
            body: "# Beta\n\nBETA_CONFIDENTIAL_BODY_NEVER_LEAK\n".to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("create beta note");

    let scheduler = host.scheduler().expect("scheduler").clone();

    // 1. Run on Thread A: MUST inject concise manifest + resolved @mentions, ZERO note bodies, ZERO kb_beta!
    let mut req_a = StartRunRequest::new(
        thread_a.id.clone(),
        "Summarize @note:adr/alpha-spec.md in @folder:adr/ with @tag:#architecture and @type:adr",
    );
    req_a.enable_checkpoints = Some(false);
    let started_a = scheduler.start_run(req_a).await.expect("start run A");
    let report_a = scheduler
        .wait_for_run(&started_a.run_id)
        .await
        .expect("wait run A");
    assert_eq!(report_a.status, RunStatus::Completed);

    // 2. Run on Thread B (0 visible KBs because neither KB is global or mounted to B!):
    //    MUST NOT inject `<knowledge_bases>` at all!
    let raw_prompt_b = "Plain prompt with zero visible KBs.";
    let mut req_b = StartRunRequest::new(thread_b.id.clone(), raw_prompt_b);
    req_b.enable_checkpoints = Some(false);
    let started_b = scheduler.start_run(req_b).await.expect("start run B");
    let report_b = scheduler
        .wait_for_run(&started_b.run_id)
        .await
        .expect("wait run B");
    assert_eq!(report_b.status, RunStatus::Completed);

    let prompts = captured_prompts.lock().expect("lock prompts").clone();
    let urls = captured_mcp_urls.lock().expect("lock urls").clone();
    assert_eq!(prompts.len(), 2);

    let prompt_a = &prompts[0];
    assert!(prompt_a.starts_with("<knowledge_bases>\n"));
    assert!(prompt_a.contains(&kb_alpha.kb.id.0));
    assert!(prompt_a.contains("Alpha Architecture KB"));
    assert!(prompt_a.contains("effectivePolicy=\"approval_write\""));
    assert!(prompt_a.contains("noteTypes=\"adr\""));
    assert!(prompt_a.contains("<kb_mentions>"));
    assert!(prompt_a.contains("relPath=\"adr/alpha-spec.md\""));
    assert!(
        !prompt_a.contains("ALPHA_SECRET_BODY_NEVER_INJECT_INTO_PROMPT"),
        "manifest MUST NEVER inject note bodies!"
    );
    assert!(
        !prompt_a.contains(&kb_beta.kb.id.0) && !prompt_a.contains("Beta Secret KB"),
        "manifest MUST strictly enforce same-host scope isolation!"
    );
    assert!(
        !prompt_a.contains(&kb_alpha_root.display().to_string()),
        "manifest MUST NOT leak host filesystem absolute rootPath!"
    );

    // Verify per-run session-scoped MCP endpoint was bound automatically!
    let url_a = urls[0].as_deref().expect("run A mcp_endpoint");
    assert!(
        url_a.contains("/s/"),
        "RunScheduler must pass session-scoped /mcp/<uuid>/s/<token> endpoint, got {url_a}"
    );

    // Thread B had zero visible KBs -> prompt MUST remain completely untouched!
    assert_eq!(prompts[1], raw_prompt_b);
    assert!(!prompts[1].contains("<knowledge_bases>"));

    host.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 10 (Slice 7): One-Way External Import (2,200 Notes + 100 Assets),
// Bit-Exact Source Zero-Mutation Proof, Safety Guards & Performance Gates
// ---------------------------------------------------------------------------

fn snapshot_dir_sha256_tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, cur: &Path, out: &mut BTreeMap<String, String>) {
        let mut entries: Vec<_> = fs::read_dir(cur)
            .expect("read_dir")
            .map(|e| e.expect("dir entry"))
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            let meta = fs::symlink_metadata(&p).expect("symlink_metadata");
            let rel = p
                .strip_prefix(root)
                .expect("strip_prefix")
                .to_string_lossy()
                .replace('\\', "/");
            if meta.file_type().is_symlink() {
                let target = fs::read_link(&p)
                    .expect("read_link")
                    .to_string_lossy()
                    .into_owned();
                out.insert(rel, format!("symlink:{target}"));
            } else if meta.is_dir() {
                out.insert(rel, "dir".to_owned());
                walk(root, &p, out);
            } else if meta.is_file() {
                let bytes = fs::read(&p).expect("read file bytes");
                out.insert(rel, sha256_hex(&bytes));
            }
        }
    }

    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[tokio::test]
async fn kb_slice7_import_external_2200_notes_zero_mutation_and_perf_regression() {
    let profile_dir = TempDir::new().expect("profile dir");
    let workspace_dir = TempDir::new().expect("workspace dir");
    let mut host = boot_test_host(profile_dir.path()).await;

    // 1. Construct a realistic external Obsidian Vault:
    //    - 2,200 `.md` notes across nested directories (CJK + English, frontmatter + plain,
    //      nested tags, relative `.md` links, `[[wikilinks]]`, ghost links, Obsidian sized embeds)
    //    - 100 binary assets under `attachments/`
    //    - `.obsidian/app.json`, `.trash/`, `.canvas`, `.base`, `.DS_Store`, and a symlink escape!
    let src_vault = workspace_dir.path().join("external-obsidian-vault");
    let outside_secret = workspace_dir.path().join("outside-secret-never-import.md");
    fs::write(
        &outside_secret,
        "# Top Secret Outside Vault\nDO NOT IMPORT\n",
    )
    .expect("write outside secret");

    fs::create_dir_all(src_vault.join(".obsidian")).expect("mkdir .obsidian");
    fs::create_dir_all(src_vault.join(".trash")).expect("mkdir .trash");
    fs::create_dir_all(src_vault.join("attachments")).expect("mkdir attachments");
    fs::create_dir_all(src_vault.join("adr")).expect("mkdir adr");
    fs::create_dir_all(src_vault.join("projects/alpha")).expect("mkdir projects/alpha");
    fs::create_dir_all(src_vault.join("projects/beta")).expect("mkdir projects/beta");
    fs::create_dir_all(src_vault.join("notes/cjk")).expect("mkdir notes/cjk");
    fs::create_dir_all(src_vault.join("specs/sub")).expect("mkdir specs/sub");

    fs::write(
        src_vault.join(".obsidian/app.json"),
        r#"{"attachmentFolderPath": "attachments"}"#,
    )
    .expect("write app.json");
    fs::write(src_vault.join(".trash/discarded.md"), "# Discarded\n").expect("write trash");
    fs::write(
        src_vault.join("architecture.canvas"),
        r#"{"nodes":[],"edges":[]}"#,
    )
    .expect("write canvas");
    fs::write(src_vault.join("tracker.base"), "filters: []\n").expect("write base");
    fs::write(src_vault.join(".DS_Store"), b"mac-junk").expect("write .DS_Store");

    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_secret, src_vault.join("escape-link.md"))
        .expect("create escape symlink");

    // Create 100 binary assets (including one filename with spaces to exercise percent-decoding).
    for i in 1..=100u32 {
        let file_name = if i == 2 {
            "pic 002.png".to_owned()
        } else {
            format!("asset-{i:03}.png")
        };
        let mut payload = b"\x89PNG\r\n\x1a\n".to_vec();
        payload.extend_from_slice(format!("PIGCODE-ASSET-PAYLOAD-{i:03}").as_bytes());
        fs::write(src_vault.join("attachments").join(file_name), payload).expect("write asset");
    }

    // Create 2,200 realistic Markdown notes.
    let plain_verbatim_content =
        "# Plain Verbatim Note\n\nThis plain note has zero frontmatter and only [[ADR-0001]].\n";

    for idx in 1..=2200u32 {
        if idx == 1 {
            let content = concat!(
                "---\n",
                "type: adr\n",
                "status: accepted\n",
                "priority: 1\n",
                "tags:\n",
                "  - engineering/kb\n",
                "  - architecture/core\n",
                "---\n",
                "## 核心设计\n",
                "这是 Pigcode 知识库的量子检索索引架构基础文档。\n",
                "相关规范见 [[Spec 0005]] 与 [[Ghost Future RFC]]。\n",
            );
            fs::write(src_vault.join("adr/ADR-0001.md"), content).expect("write ADR-0001");
        } else if idx == 2 {
            fs::write(
                src_vault.join("notes/cjk/PlainVerbatim.md"),
                plain_verbatim_content,
            )
            .expect("write plain verbatim");
        } else if idx == 5 {
            let content = concat!(
                "---\n",
                "type: adr\n",
                "status: accepted\n",
                "priority: 2\n",
                "tags:\n",
                "  - engineering/kb\n",
                "---\n",
                "## 核心设计\n",
                "HyperGraphBenchmarkToken 性能基准规格。\n",
                "参考 [架构总览](../../adr/ADR-0001.md#核心设计)。\n",
                "嵌入图：![[asset-001.png|400x200]]\n",
                "编码资源：![架构示意图](../../attachments/pic%20002.png)\n",
                "```markdown\n",
                "[CodeBlockLink](../../adr/ADR-0001.md)\n",
                "```\n",
            );
            fs::write(src_vault.join("specs/sub/Spec 0005.md"), content).expect("write Spec 0005");
        } else if idx <= 400 {
            let status = if idx % 3 == 0 {
                "accepted"
            } else if idx % 3 == 1 {
                "proposed"
            } else {
                "draft"
            };
            let priority = (idx % 5) + 1;
            let extra_link = if idx % 10 == 0 {
                "参见 [主架构](./ADR-0001.md) 和 ![[asset-003.png|320]]。\n"
            } else {
                "参见 [[ADR-0001]]。\n"
            };
            let content = format!(
                "---\ntype: adr\nstatus: {status}\npriority: {priority}\ntags:\n  - engineering/adr\n---\n\
                 第 {idx} 号架构决策记录，讨论端侧索引与双链同步策略。#研发/决策\n{extra_link}"
            );
            fs::write(src_vault.join(format!("adr/ADR-{idx:04}.md")), content)
                .expect("write adr note");
        } else {
            let (folder, rel_to_adr1) = match idx % 4 {
                0 => ("projects/alpha", "../../adr/ADR-0001.md"),
                1 => ("projects/beta", "../../adr/ADR-0001.md"),
                2 => ("notes/cjk", "../../adr/ADR-0001.md"),
                _ => ("specs/sub", "../../adr/ADR-0001.md"),
            };
            let prev = idx - 1;
            let body = if idx % 25 == 0 {
                format!(
                    "笔记 {idx}：梳理模块依赖与同步延迟。\n\
                     相对链接：[回到ADR]({rel_to_adr1}) 与 [[Note-{prev:04}]]。\n\
                     #知识库/导入测试\n"
                )
            } else if idx % 100 == 0 {
                format!("笔记 {idx}：包含幽灵链接 [[Unwritten Topic {idx}]] 与 [[ADR-0001]]。\n")
            } else {
                format!(
                    "笔记 {idx}：记录日常研发思考、缓存失效和增量索引边界条件。\n\
                     关联 [[ADR-0001]]。\n"
                )
            };
            fs::write(src_vault.join(format!("{folder}/Note-{idx:04}.md")), body)
                .expect("write regular note");
        }
    }

    // 2. Snapshot EVERY path + SHA-256 hash of the source vault BEFORE import.
    let source_snapshot_before = snapshot_dir_sha256_tree(&src_vault);

    // 3. Execute one-way import via Desktop RPC `kb.importExternal` and measure full duration.
    let target_kb_dir = workspace_dir.path().join("imported-pigcode-kb");
    let import_started = std::time::Instant::now();
    let imported: KbImportExternalResult = desktop_call(
        &host,
        desktop_only::KB_IMPORT_EXTERNAL,
        &KbImportExternalParams {
            source_path: src_vault.display().to_string(),
            source_kind: KbImportSourceKind::ObsidianVault,
            target_name: "Large Obsidian Vault".to_owned(),
            target_root_path: Some(target_kb_dir.display().to_string()),
            global_enabled: Some(true),
            default_agent_policy: None,
        },
    )
    .await
    .expect("kb.importExternal 2200 notes");
    let import_elapsed = import_started.elapsed();

    // 4. Assert 100% bit-exact zero mutation of source directory!
    let source_snapshot_after = snapshot_dir_sha256_tree(&src_vault);
    assert_eq!(
        source_snapshot_before, source_snapshot_after,
        "source vault directory MUST remain 100% bit-exact untouched after import"
    );

    // 5. Verify import report counts, warnings, zero-intrusion, and link normalization.
    let report = &imported.report;
    assert_eq!(report.notes_imported, 2200);
    assert_eq!(report.assets_imported, 100);
    assert!(
        report.links_rewritten > 100,
        "expected >100 rewritten links/embeds, got {}",
        report.links_rewritten
    );
    assert_eq!(report.kb.note_count, 2200);
    assert_eq!(report.kb.default_agent_policy, KbAgentPolicy::ReadOnly);
    assert!(report.kb.global_enabled);

    let warnings_text = report.warnings.join("\n");
    assert!(warnings_text.contains(".obsidian/"), "{warnings_text}");
    assert!(warnings_text.contains(".trash/"), "{warnings_text}");
    assert!(warnings_text.contains(".canvas"), "{warnings_text}");
    assert!(warnings_text.contains(".base"), "{warnings_text}");
    #[cfg(unix)]
    assert!(warnings_text.contains("符号链接"), "{warnings_text}");

    // Symlink escape target MUST NOT exist in target KB.
    assert!(!target_kb_dir.join("escape-link.md").exists());
    assert!(!target_kb_dir.join(".obsidian").exists());
    assert!(!target_kb_dir.join("architecture.canvas").exists());

    // Plain untouched note MUST be copied verbatim without YAML frontmatter/title injection.
    let copied_plain = fs::read_to_string(target_kb_dir.join("notes/cjk/PlainVerbatim.md"))
        .expect("read copied plain note");
    assert_eq!(copied_plain, plain_verbatim_content);

    // Spec 0005 relative link, sized embed, and encoded asset MUST be normalized while code fence stays untouched.
    let copied_spec =
        fs::read_to_string(target_kb_dir.join("specs/sub/Spec 0005.md")).expect("read copied spec");
    assert!(
        copied_spec.contains("[[ADR-0001#核心设计|架构总览]]"),
        "{copied_spec}"
    );
    assert!(
        copied_spec.contains("![[attachments/asset-001.png]]"),
        "{copied_spec}"
    );
    assert!(
        copied_spec.contains("![[attachments/pic 002.png|架构示意图]]"),
        "{copied_spec}"
    );
    assert!(
        copied_spec.contains("[CodeBlockLink](../../adr/ADR-0001.md)"),
        "fenced code block MUST NOT be rewritten: {copied_spec}"
    );

    let kb_id = report.kb.id.clone();

    // 6. Performance Regression Gate A: Single-note incremental update + reindex (< 50 ms).
    let read_spec: KbNoteReadResult = desktop_call(
        &host,
        shared::KB_NOTE_READ,
        &KbNoteReadParams {
            kb_id: kb_id.clone(),
            rel_path: Some("specs/sub/Spec 0005.md".to_owned()),
            note_key: None,
            anchor: None,
        },
    )
    .await
    .expect("read Spec 0005");
    let updated_body = format!(
        "{}\n增量更新回归校验段落：HyperGraphBenchmarkToken IncrementalOk。\n",
        read_spec.note.body
    );

    let inc_started = std::time::Instant::now();
    let updated: KbNoteUpdateResult = desktop_call(
        &host,
        shared::KB_NOTE_UPDATE,
        &KbNoteUpdateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "specs/sub/Spec 0005.md".to_owned(),
            base_revision: read_spec.note.summary.revision,
            raw_content: None,
            body: Some(updated_body),
            properties: None,
            note_type: None,
            expected_sha256: None,
            snapshot_reason: Some(KbSnapshotReason::Periodic),
        },
    )
    .await
    .expect("incremental update Spec 0005");
    let inc_elapsed = inc_started.elapsed();
    assert_eq!(
        updated.note.summary.revision,
        read_spec.note.summary.revision + 1
    );

    // The per-page cap must not hide the tail of a large knowledge base.
    let mut cursor = None;
    let mut seen = std::collections::HashSet::new();
    for expected in [500, 500, 500, 500, 200] {
        let page: KbSearchResult = desktop_call(
            &host,
            shared::KB_SEARCH,
            &KbSearchParams {
                kb_id: Some(kb_id.clone()),
                kb_ids: vec![],
                query: KbSearchQuery {
                    limit: Some(500),
                    cursor,
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap();
        assert_eq!(page.total_count, 2200);
        assert_eq!(page.hits.len(), expected);
        for hit in &page.hits {
            assert!(
                seen.insert(hit.note.rel_path.clone()),
                "repeated note: {}",
                hit.note.rel_path
            );
        }
        cursor = page.next_cursor;
    }
    assert!(cursor.is_none());
    assert_eq!(seen.len(), 2200);

    // 7. Performance Regression Gate B: 2,200-note FTS5 search (< 50 ms).
    let search_cjk_started = std::time::Instant::now();
    let search_cjk: KbSearchResult = desktop_call(
        &host,
        shared::KB_SEARCH,
        &KbSearchParams {
            kb_id: Some(kb_id.clone()),
            kb_ids: Vec::new(),
            query: KbSearchQuery {
                mention_scope: None,
                text: Some("量子检索索引架构".to_owned()),
                note_types: Vec::new(),
                tags: Vec::new(),
                folder_prefix: None,
                filter: None,
                near_note_key: None,
                include_snippets: None,
                match_all: None,
                limit: Some(20),
                cursor: None,
            },
        },
    )
    .await
    .expect("CJK FTS5 search on 2200 notes");
    let search_cjk_elapsed = search_cjk_started.elapsed();
    assert!(
        search_cjk
            .hits
            .iter()
            .any(|h| h.note.rel_path == "adr/ADR-0001.md"),
        "expected ADR-0001 hit in CJK search"
    );

    let search_en_started = std::time::Instant::now();
    let search_en: KbSearchResult = desktop_call(
        &host,
        shared::KB_SEARCH,
        &KbSearchParams {
            kb_id: Some(kb_id.clone()),
            kb_ids: Vec::new(),
            query: KbSearchQuery {
                mention_scope: None,
                text: Some("HyperGraphBenchmarkToken".to_owned()),
                note_types: Vec::new(),
                tags: Vec::new(),
                folder_prefix: None,
                filter: None,
                near_note_key: None,
                include_snippets: None,
                match_all: None,
                limit: Some(20),
                cursor: None,
            },
        },
    )
    .await
    .expect("English FTS5 search on 2200 notes");
    let search_en_elapsed = search_en_started.elapsed();
    assert!(
        search_en
            .hits
            .iter()
            .any(|h| h.note.rel_path == "specs/sub/Spec 0005.md"),
        "expected Spec 0005 hit in English search"
    );

    // 8. Performance Regression Gate C: 2,200-note Data View filter + sort (< 50 ms).
    let adhoc_view = KbDataView {
        schema_version: KB_SCHEMA_VERSION,
        slug: "perf-adr-accepted".to_owned(),
        name: "Accepted ADRs".to_owned(),
        layout: KbViewLayout::Table,
        source: KbViewSource {
            note_types: vec!["adr".to_owned()],
            folder_prefix: None,
            tags: Vec::new(),
        },
        filter: Some(KbFilterExpr::Condition {
            field: "status".to_owned(),
            cmp: KbFilterOp::Eq,
            value: Some(json!("accepted")),
        }),
        sort: vec![
            KbSortRule {
                field: "priority".to_owned(),
                dir: KbSortDirection::Asc,
            },
            KbSortRule {
                field: "$title".to_owned(),
                dir: KbSortDirection::Asc,
            },
        ],
        group_by: None,
        columns: vec![
            "$title".to_owned(),
            "status".to_owned(),
            "priority".to_owned(),
            "$backlink_count".to_owned(),
        ],
    };

    let view_started = std::time::Instant::now();
    let view_res: KbViewQueryResult = desktop_call(
        &host,
        shared::KB_VIEW_QUERY,
        &KbViewQueryParams {
            kb_id: kb_id.clone(),
            slug: None,
            inline_view: Some(adhoc_view),
            limit: Some(50),
            cursor: None,
        },
    )
    .await
    .expect("Data View filter+sort on 2200 notes");
    let view_elapsed = view_started.elapsed();
    assert!(view_res.total_count > 100);
    assert_eq!(view_res.rows.len(), 50);
    assert_eq!(view_res.rows[0].note.rel_path, "adr/ADR-0001.md");

    // 9. Performance Regression Gate D: Global Graph build on 2,200 notes.
    let graph_started = std::time::Instant::now();
    let graph_res: KbGraphResult = desktop_call(
        &host,
        shared::KB_GRAPH_GLOBAL,
        &KbGraphGlobalParams {
            kb_id: kb_id.clone(),
            include_ghosts: Some(true),
            note_types: Vec::new(),
            tags: Vec::new(),
            folder_prefix: None,
            max_nodes: Some(5000),
        },
    )
    .await
    .expect("global graph on 2200 notes");
    let graph_elapsed = graph_started.elapsed();
    assert!(graph_res.nodes.len() >= 2200);
    assert!(graph_res.edges.len() >= 2000);

    eprintln!(
        "[Slice7 2200-Note Perf] full_import+index={:.2}ms | incremental_update={:.2}ms | fts5_cjk={:.2}ms | fts5_en={:.2}ms | dataview_filter_sort={:.2}ms | global_graph={:.2}ms (nodes={}, edges={})",
        import_elapsed.as_secs_f64() * 1000.0,
        inc_elapsed.as_secs_f64() * 1000.0,
        search_cjk_elapsed.as_secs_f64() * 1000.0,
        search_en_elapsed.as_secs_f64() * 1000.0,
        view_elapsed.as_secs_f64() * 1000.0,
        graph_elapsed.as_secs_f64() * 1000.0,
        graph_res.nodes.len(),
        graph_res.edges.len(),
    );

    assert!(
        inc_elapsed < Duration::from_millis(50),
        "single-note incremental update+reindex exceeded 50ms gate: {:?}",
        inc_elapsed
    );
    assert!(
        search_cjk_elapsed < Duration::from_millis(50),
        "2200-note CJK FTS5 search exceeded 50ms gate: {:?}",
        search_cjk_elapsed
    );
    assert!(
        search_en_elapsed < Duration::from_millis(50),
        "2200-note English FTS5 search exceeded 50ms gate: {:?}",
        search_en_elapsed
    );
    assert!(
        view_elapsed < Duration::from_millis(50),
        "2200-note Data View filter+sort exceeded 50ms gate: {:?}",
        view_elapsed
    );

    // 10. Safety checks: non-empty target rejection, managed default path, non-UTF-8 graceful skip,
    //     Mobile FORBIDDEN, and PRAGMA user_version == 1 invariant.
    let occupied_err = desktop_call::<_, Value>(
        &host,
        desktop_only::KB_IMPORT_EXTERNAL,
        &KbImportExternalParams {
            source_path: src_vault.display().to_string(),
            source_kind: KbImportSourceKind::ObsidianVault,
            target_name: "Overwrite Attempt".to_owned(),
            target_root_path: Some(target_kb_dir.display().to_string()),
            global_enabled: None,
            default_agent_policy: None,
        },
    )
    .await
    .expect_err("non-empty/registered target dir MUST be rejected");
    assert_eq!(occupied_err.code, ErrorCode::Conflict);

    // MarkdownFolder import using default managed directory (`target_root_path: None`) + non-UTF-8 file.
    let plain_src = workspace_dir.path().join("plain-md-folder");
    fs::create_dir_all(&plain_src).expect("mkdir plain_src");
    fs::write(plain_src.join("Welcome.md"), "# Welcome\nHello.\n").expect("write Welcome");
    fs::write(plain_src.join("corrupt.md"), [0xFF, 0xFE, 0x80]).expect("write corrupt utf8");
    let plain_snap_before = snapshot_dir_sha256_tree(&plain_src);

    let plain_import: KbImportExternalResult = desktop_call(
        &host,
        desktop_only::KB_IMPORT_EXTERNAL,
        &KbImportExternalParams {
            source_path: plain_src.display().to_string(),
            source_kind: KbImportSourceKind::MarkdownFolder,
            target_name: "Managed Folder Import".to_owned(),
            target_root_path: None,
            global_enabled: Some(false),
            default_agent_policy: Some(KbAgentPolicy::ApprovalWrite),
        },
    )
    .await
    .expect("default managed target import");
    assert_eq!(plain_snap_before, snapshot_dir_sha256_tree(&plain_src));
    assert_eq!(plain_import.report.notes_imported, 1);
    assert!(
        plain_import
            .report
            .warnings
            .iter()
            .any(|w| w.contains("非 UTF-8"))
    );
    assert_eq!(
        plain_import.report.kb.default_agent_policy,
        KbAgentPolicy::ApprovalWrite
    );
    let managed_root = plain_import
        .report
        .kb
        .root_path
        .as_deref()
        .expect("desktop root_path");
    assert!(
        managed_root.contains("knowledge-bases/managed-folder-import"),
        "expected managed target under <profileDir>/knowledge-bases/<slug>, got {managed_root}"
    );

    // Verify Mobile calling `kb.importExternal` is still strictly FORBIDDEN.
    let peer = make_mobile_peer("slice7-import");
    let _rx = host
        .mobile_rpc()
        .expect("mobile_rpc")
        .connect_channel(peer.clone(), 16)
        .await;
    let mob_err = mobile_call::<_, Value>(
        &host,
        &peer,
        desktop_only::KB_IMPORT_EXTERNAL,
        &KbImportExternalParams {
            source_path: plain_src.display().to_string(),
            source_kind: KbImportSourceKind::MarkdownFolder,
            target_name: "Mobile Attempt".to_owned(),
            target_root_path: None,
            global_enabled: None,
            default_agent_policy: None,
        },
    )
    .await
    .expect_err("Mobile MUST NOT invoke kb.importExternal");
    assert_eq!(mob_err.code, ErrorCode::Forbidden);

    // Verify pigcode.db schema version invariant remains 1.
    let db_conn =
        rusqlite::Connection::open(profile_dir.path().join("pigcode.db")).expect("open pigcode.db");
    let user_ver: i64 = db_conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("query user_version");
    assert_eq!(user_ver, i64::from(CURRENT_SCHEMA_VERSION));
    assert_eq!(CURRENT_SCHEMA_VERSION, 1);

    host.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 11 (Pre-Merge Audit P0/P1): Internal Symlink `.git`/`.pigcode-kb`
// Defense, Mobile Missing-Dir `rootPath` Redaction, `.md` Enforcement,
// `rename_note(updateLinks: false)`, and Zero-Redundant Title Spec §3.2
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kb_premerge_p0_security_symlink_isolation_and_mobile_path_redaction() {
    let profile_dir = TempDir::new().expect("profile dir");
    let workspace_dir = TempDir::new().expect("workspace dir");
    let mut host = boot_test_host(profile_dir.path()).await;

    let secret_dir_marker = "secret-host-kb-dir-98765";
    let kb_root = workspace_dir.path().join(secret_dir_marker);
    let created: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "Audit Security KB".to_owned(),
            root_path: Some(kb_root.display().to_string()),
            description: None,
            global_enabled: Some(true),
            default_agent_policy: Some(KbAgentPolicy::ReadOnly),
            trash_retention_days: None,
        },
    )
    .await
    .expect("kb.create");
    let kb_id = created.kb.id.clone();

    // Seed `.git` inside KB plus internal symlinks pointing to `.git` and `.pigcode-kb`.
    fs::create_dir_all(kb_root.join(".git/hooks")).expect("mkdir .git/hooks");
    fs::write(
        kb_root.join(".git/config"),
        "[core]\n\trepositoryformatversion = 0\n",
    )
    .expect("write .git/config");
    fs::write(kb_root.join(".env"), "API_KEY=super-secret-env\n").expect("write .env");

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(kb_root.join(".git"), kb_root.join("git-link")).expect("symlink .git");
        symlink(kb_root.join(".pigcode-kb"), kb_root.join("meta-link"))
            .expect("symlink .pigcode-kb");
        symlink(kb_root.join(".git/config"), kb_root.join("git-cfg.md"))
            .expect("symlink .git/config");
        symlink(
            kb_root.join(".pigcode-kb/manifest.json"),
            kb_root.join("meta-man.md"),
        )
        .expect("symlink manifest.json");

        // P0 #1: Reading/writing notes via internal symlinks to `.git` or `.pigcode-kb` MUST fail with Forbidden!
        for bad_read in [
            "git-cfg.md",
            "meta-man.md",
            "git-link/hooks/evil.md",
            "meta-link/evil.md",
        ] {
            let err = desktop_call::<_, KbNoteReadResult>(
                &host,
                shared::KB_NOTE_READ,
                &KbNoteReadParams {
                    kb_id: kb_id.clone(),
                    rel_path: Some(bad_read.to_owned()),
                    note_key: None,
                    anchor: None,
                },
            )
            .await
            .expect_err(&format!("symlink read `{bad_read}` MUST be rejected"));
            assert_eq!(
                err.code,
                ErrorCode::Forbidden,
                "unexpected error for {bad_read}: {err:?}"
            );
        }

        for bad_create in ["git-link/injected.md", "meta-link/injected.md"] {
            let err = desktop_call::<_, KbNoteCreateResult>(
                &host,
                shared::KB_NOTE_CREATE,
                &KbNoteCreateParams {
                    receipt_id: None,
                    kb_id: kb_id.clone(),
                    rel_path: bad_create.to_owned(),
                    title: None,
                    note_type: None,
                    body: "pwned".to_owned(),
                    properties: None,
                    tags: Vec::new(),
                    aliases: Vec::new(),
                    source: None,
                },
            )
            .await
            .expect_err(&format!("symlink create `{bad_create}` MUST be rejected"));
            assert_eq!(err.code, ErrorCode::Forbidden);
        }

        // P0 #1: Asset upload via internal symlinks to `.git` or `.pigcode-kb` MUST fail with Forbidden!
        let payload = b"#!/bin/sh\necho pwned\n";
        let payload_b64 = BASE64_STANDARD.encode(payload);
        let payload_sha = sha256_hex(payload);
        for (uid, bad_asset) in [
            ("up-git", "git-link/hooks/post-checkout"),
            ("up-meta", "meta-link/types/evil.json"),
        ] {
            let err = desktop_call::<_, KbAssetUploadChunkResult>(
                &host,
                shared::KB_ASSET_UPLOAD_CHUNK,
                &KbAssetUploadChunkParams {
                    kb_id: kb_id.clone(),
                    upload_id: uid.to_owned(),
                    file_name: bad_asset.to_owned(),
                    mime_type: "text/plain".to_owned(),
                    total_bytes: payload.len() as u64,
                    offset: 0,
                    data_base64: payload_b64.clone(),
                    sha256: payload_sha.clone(),
                    is_final: true,
                },
            )
            .await
            .expect_err(&format!(
                "symlink asset upload `{bad_asset}` MUST be rejected"
            ));
            assert_eq!(err.code, ErrorCode::Forbidden);
        }
        assert!(!kb_root.join(".git/hooks/post-checkout").exists());
        assert!(!kb_root.join(".pigcode-kb/types/evil.json").exists());
    }

    // P1 #6: ALL `kb.note.{read,create,update,rename,delete}` MUST enforce `.md` extension!
    let read_env_err = desktop_call::<_, KbNoteReadResult>(
        &host,
        shared::KB_NOTE_READ,
        &KbNoteReadParams {
            kb_id: kb_id.clone(),
            rel_path: Some(".env".to_owned()),
            note_key: None,
            anchor: None,
        },
    )
    .await
    .expect_err("reading .env via kb.note.read MUST fail");
    assert_eq!(read_env_err.code, ErrorCode::InvalidParams);

    let read_env_key_err = desktop_call::<_, KbNoteReadResult>(
        &host,
        shared::KB_NOTE_READ,
        &KbNoteReadParams {
            kb_id: kb_id.clone(),
            rel_path: None,
            note_key: Some("path:.env".to_owned()),
            anchor: None,
        },
    )
    .await
    .expect_err("reading path:.env via noteKey MUST fail");
    assert_eq!(read_env_key_err.code, ErrorCode::InvalidParams);

    let create_non_md_err = desktop_call::<_, KbNoteCreateResult>(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "secrets.txt".to_owned(),
            title: None,
            note_type: None,
            body: "nope".to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect_err("creating non-.md note MUST fail");
    assert_eq!(create_non_md_err.code, ErrorCode::InvalidParams);

    let update_non_md_err = desktop_call::<_, KbNoteUpdateResult>(
        &host,
        shared::KB_NOTE_UPDATE,
        &KbNoteUpdateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: ".env".to_owned(),
            base_revision: 1,
            raw_content: None,
            body: Some("hijack".to_owned()),
            properties: None,
            note_type: None,
            expected_sha256: None,
            snapshot_reason: None,
        },
    )
    .await
    .expect_err("updating .env via kb.note.update MUST fail");
    assert_eq!(update_non_md_err.code, ErrorCode::InvalidParams);

    let delete_non_md_err = desktop_call::<_, KbNoteDeleteResult>(
        &host,
        shared::KB_NOTE_DELETE,
        &KbNoteDeleteParams {
            kb_id: kb_id.clone(),
            rel_path: ".env".to_owned(),
            base_revision: None,
        },
    )
    .await
    .expect_err("deleting .env via kb.note.delete MUST fail");
    assert_eq!(delete_non_md_err.code, ErrorCode::InvalidParams);

    // P1 #9 (Spec §3.2): `kb.note.create` with `title: Some(...)` MUST NOT inject YAML `title:`,
    // and `kb.daily.open` without template MUST NOT inject duplicate `# YYYY-MM-DD`.
    let clean_note: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "notes/origin.md".to_owned(),
            title: Some("Redundant Title Must Not Inject".to_owned()),
            note_type: None,
            body: "Body without duplicate title.\n".to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("create origin.md");
    assert_eq!(clean_note.note.summary.title, "origin");
    let raw_origin = fs::read_to_string(kb_root.join("notes/origin.md")).expect("read origin");
    assert!(
        !raw_origin.contains("title:"),
        "Spec §3.2: MUST NOT inject redundant YAML title: {raw_origin}"
    );
    assert_eq!(raw_origin, "Body without duplicate title.\n");

    let daily: KbDailyOpenResult = desktop_call(
        &host,
        shared::KB_DAILY_OPEN,
        &KbDailyOpenParams {
            kb_id: kb_id.clone(),
            date: Some("2026-12-08".to_owned()),
            create_if_missing: Some(true),
        },
    )
    .await
    .expect("kb.daily.open without template");
    assert!(daily.created);
    assert_eq!(daily.note.summary.title, "2026-12-08");
    assert!(!daily.note.raw_content.contains("# 2026-12-08"));

    // P1 #6: `kb.note.rename` rejects non-.md AND respects `updateLinks: Some(false)`!
    let _: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "notes/ref.md".to_owned(),
            title: None,
            note_type: None,
            body: "Linked to [[origin]].\n".to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("create ref.md");

    let rename_bad_ext = desktop_call::<_, KbNoteRenameResult>(
        &host,
        shared::KB_NOTE_RENAME,
        &KbNoteRenameParams {
            kb_id: kb_id.clone(),
            from_rel_path: "notes/origin.md".to_owned(),
            to_rel_path: "notes/origin.txt".to_owned(),
            base_revision: None,
            update_links: Some(true),
        },
    )
    .await
    .expect_err("rename to non-.md MUST fail");
    assert_eq!(rename_bad_ext.code, ErrorCode::InvalidParams);

    let renamed_no_links: KbNoteRenameResult = desktop_call(
        &host,
        shared::KB_NOTE_RENAME,
        &KbNoteRenameParams {
            kb_id: kb_id.clone(),
            from_rel_path: "notes/origin.md".to_owned(),
            to_rel_path: "notes/moved-no-refactor.md".to_owned(),
            base_revision: None,
            update_links: Some(false),
        },
    )
    .await
    .expect("rename with updateLinks: false");
    assert_eq!(renamed_no_links.updated_backlinks, 0);
    assert!(renamed_no_links.affected_paths.is_empty());
    assert_eq!(
        fs::read_to_string(kb_root.join("notes/ref.md")).expect("read ref.md"),
        "Linked to [[origin]].\n",
        "updateLinks: false MUST leave referencing note untouched"
    );

    // P1 #9 (Spec §3.2): `kb.distill.preview` + `kb.distill.commit` do NOT inject duplicate `# <title>` or YAML `title:`.
    let proj_dir = workspace_dir.path().join("proj-distill-spec");
    fs::create_dir_all(&proj_dir).expect("mkdir proj-distill-spec");
    let proj: ProjectAddResult = desktop_call(
        &host,
        desktop_only::PROJECT_ADD,
        &ProjectAddParams {
            root_path: proj_dir.display().to_string(),
            name: Some("Distill Spec Repo".to_owned()),
        },
    )
    .await
    .expect("project.add");
    let thread = host
        .storage()
        .expect("storage")
        .create_thread(NewThread {
            id: None,
            project_id: proj.project.id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "Distill Title Spec Check".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread");
    let _ = host
        .storage()
        .expect("storage")
        .append_event(NewThreadEvent::new(
            thread.id.clone(),
            None,
            ThreadEventPayload::MessageUser {
                text: "Summarize architecture findings".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ))
        .await
        .expect("append user msg");

    let distill_prev: KbDistillPreviewResult = desktop_call(
        &host,
        shared::KB_DISTILL_PREVIEW,
        &KbDistillPreviewParams {
            selected_seq: None,
            plain: false,
            full_text: false,
            kb_id: kb_id.clone(),
            thread_id: thread.id.clone(),
            run_id: None,
            note_type: None,
            template_slug: None,
            title: Some("Architecture Summary".to_owned()),
            instructions: None,
        },
    )
    .await
    .expect("kb.distill.preview");
    assert!(
        !distill_prev
            .draft
            .body
            .starts_with("# Architecture Summary"),
        "distill preview MUST NOT inject duplicate # H1: {}",
        distill_prev.draft.body
    );

    let distill_committed: KbDistillCommitResult = desktop_call(
        &host,
        shared::KB_DISTILL_COMMIT,
        &KbDistillCommitParams {
            confirm_partial: false,
            kb_id: kb_id.clone(),
            rel_path: distill_prev.draft.suggested_rel_path.clone(),
            title: distill_prev.draft.title.clone(),
            note_type: distill_prev.draft.note_type.clone(),
            body: distill_prev.draft.body.clone(),
            properties: Some(distill_prev.draft.properties.clone()),
            tags: distill_prev.draft.tags.clone(),
            source: distill_prev.draft.source.clone(),
        },
    )
    .await
    .expect("kb.distill.commit");
    assert!(
        !distill_committed.note.raw_content.contains("\ntitle:"),
        "distill commit MUST NOT inject redundant YAML title: {}",
        distill_committed.note.raw_content
    );

    // P0 #2: Removing/renaming the KB root directory MUST NOT leak `rootPath` to Mobile!
    let peer = make_mobile_peer("p0-redact");
    let _rx = host
        .mobile_rpc()
        .expect("mobile_rpc")
        .connect_channel(peer.clone(), 16)
        .await;

    let renamed_away = workspace_dir.path().join("renamed-away-kb");
    fs::rename(&kb_root, &renamed_away).expect("rename KB directory away");

    let tree_err = mobile_call::<_, KbTreeResult>(
        &host,
        &peer,
        shared::KB_TREE,
        &KbTreeParams {
            kb_id: kb_id.clone(),
            folder_prefix: None,
            include_assets: Some(true),
        },
    )
    .await
    .expect_err("Mobile kb.tree on missing KB dir MUST fail");
    assert!(
        !tree_err.message.contains(secret_dir_marker)
            && !tree_err.message.contains(&kb_root.display().to_string()),
        "Mobile kb.tree leaked host rootPath: {}",
        tree_err.message
    );

    let read_err = mobile_call::<_, KbNoteReadResult>(
        &host,
        &peer,
        shared::KB_NOTE_READ,
        &KbNoteReadParams {
            kb_id: kb_id.clone(),
            rel_path: Some("notes/ref.md".to_owned()),
            note_key: None,
            anchor: None,
        },
    )
    .await
    .expect_err("Mobile kb.note.read on missing KB dir MUST fail");
    assert!(
        !read_err.message.contains(secret_dir_marker)
            && !read_err.message.contains(&kb_root.display().to_string()),
        "Mobile kb.note.read leaked host rootPath: {}",
        read_err.message
    );

    // Reboot a fresh host against the same profile_dir (uncached engine cold-open path!) and re-verify!
    host.shutdown().await;
    let mut host2 = boot_test_host(profile_dir.path()).await;
    let peer2 = make_mobile_peer("p0-redact-cold");
    let _rx2 = host2
        .mobile_rpc()
        .expect("mobile_rpc")
        .connect_channel(peer2.clone(), 16)
        .await;

    let cold_tree_err = mobile_call::<_, KbTreeResult>(
        &host2,
        &peer2,
        shared::KB_TREE,
        &KbTreeParams {
            kb_id: kb_id.clone(),
            folder_prefix: None,
            include_assets: Some(true),
        },
    )
    .await
    .expect_err("cold Mobile kb.tree on missing KB dir MUST fail");
    assert!(
        !cold_tree_err.message.contains(secret_dir_marker)
            && !cold_tree_err
                .message
                .contains(&kb_root.display().to_string()),
        "cold Mobile kb.tree leaked host rootPath: {}",
        cold_tree_err.message
    );

    host2.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 12 (Pre-Merge Audit P1 #4 & #5): Standalone `kb_upsert_schema` Pre-Write
// Snapshot + Rollback AND Approval-to-Commit TOCTOU Defense across MCP Write Tools
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kb_premerge_p1_mcp_schema_snapshot_rollback_and_approval_toctou() {
    let profile_dir = TempDir::new().expect("profile dir");
    let workspace_dir = TempDir::new().expect("workspace dir");
    let mut host = boot_test_host(profile_dir.path()).await;
    let scheduler = host.scheduler().expect("scheduler").clone();
    let mut events_rx = scheduler.subscribe_events();

    let proj_dir = workspace_dir.path().join("proj-toctou");
    fs::create_dir_all(&proj_dir).expect("mkdir proj-toctou");
    let proj: ProjectAddResult = desktop_call(
        &host,
        desktop_only::PROJECT_ADD,
        &ProjectAddParams {
            root_path: proj_dir.display().to_string(),
            name: Some("TOCTOU Repo".to_owned()),
        },
    )
    .await
    .expect("project.add");

    let thread = host
        .storage()
        .expect("storage")
        .create_thread(NewThread {
            id: None,
            project_id: proj.project.id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "TOCTOU & Schema Snapshot Thread".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread");

    let run_id = seed_active_run_for_thread(&host, &thread.id, &proj_dir).await;

    let kb_root = workspace_dir.path().join("kb-toctou");
    let kb_created: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "TOCTOU KB".to_owned(),
            root_path: Some(kb_root.display().to_string()),
            description: None,
            global_enabled: Some(false),
            default_agent_policy: Some(KbAgentPolicy::ApprovalWrite),
            trash_retention_days: None,
        },
    )
    .await
    .expect("kb.create");
    let kb_id = kb_created.kb.id.clone();

    let _: KbMountProjectResult = desktop_call(
        &host,
        desktop_only::KB_MOUNT_PROJECT,
        &KbMountProjectParams {
            kb_id: kb_id.clone(),
            project_id: proj.project.id.clone(),
            agent_policy_override: Some(KbAgentPolicy::ApprovalWrite),
        },
    )
    .await
    .expect("kb.mountProject");

    let _: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "doc.md".to_owned(),
            title: None,
            note_type: None,
            body: "Version 1 content.\n".to_owned(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        },
    )
    .await
    .expect("seed doc.md");

    let bridge = host.mcp_bridge_handle().expect("mcp_bridge_handle");
    let (_ctrl, cancel) = CancelSignal::channel();
    let lease = bridge.issue_session_token(ToolCallContext {
        host_id: host.host_id(),
        thread_id: thread.id.clone(),
        run_id,
        bot_id: None,
        initiator_kind: "user".to_owned(),
        root_run_id: None,
        handoff_depth: 0,
        permission_mode: None,
        plan_mode: false,
        workspace_path: None,
        activity_heartbeat: None,
        cancel,
    });

    // -----------------------------------------------------------------------
    // 1. P1 #4: Standalone `kb_upsert_schema` records pre-write snapshot +
    //    `batchGroupId` and rolls back cleanly via `kb.history.restore`!
    // -----------------------------------------------------------------------
    let ep = lease.endpoint().clone();
    let kb_id_str = kb_id.0.clone();
    let upsert_v1_task = tokio::spawn(async move {
        mcp_call_tool(
            &ep,
            101,
            "kb_upsert_schema",
            json!({
                "kbId": kb_id_str,
                "kind": "note_type",
                "action": "upsert",
                "noteType": {
                    "schemaVersion": 1,
                    "slug": "sprint",
                    "name": "Sprint v1",
                    "fields": []
                }
            }),
        )
        .await
    });
    let pending_schema1 = next_pending_approval(&mut events_rx).await;
    let _: RunRespondApprovalResult = desktop_call(
        &host,
        shared::RUN_RESPOND_APPROVAL,
        &json!({
            "requestId": pending_schema1.id.0,
            "decision": ApprovalDecision::AllowOnce
        }),
    )
    .await
    .expect("approve schema v1");

    let v1_json = parse_mcp_ok_json(&upsert_v1_task.await.expect("join schema v1"));
    let bg_create = v1_json["batchGroupId"]
        .as_str()
        .expect("kb_upsert_schema MUST return batchGroupId")
        .to_owned();
    assert!(
        v1_json["snapshotId"]
            .as_str()
            .is_some_and(|s| s.starts_with("snap_")),
        "kb_upsert_schema MUST return snapshotId: {v1_json}"
    );
    assert!(kb_root.join(".pigcode-kb/types/sprint.json").is_file());

    // Now update `sprint` to v2 via standalone `kb_upsert_schema` and roll back to v1!
    let ep = lease.endpoint().clone();
    let kb_id_str = kb_id.0.clone();
    let upsert_v2_task = tokio::spawn(async move {
        mcp_call_tool(
            &ep,
            102,
            "kb_upsert_schema",
            json!({
                "kbId": kb_id_str,
                "kind": "note_type",
                "action": "upsert",
                "noteType": {
                    "schemaVersion": 1,
                    "slug": "sprint",
                    "name": "Sprint v2",
                    "fields": []
                }
            }),
        )
        .await
    });
    let pending_schema2 = next_pending_approval(&mut events_rx).await;
    let _: RunRespondApprovalResult = desktop_call(
        &host,
        shared::RUN_RESPOND_APPROVAL,
        &json!({
            "requestId": pending_schema2.id.0,
            "decision": ApprovalDecision::AllowOnce
        }),
    )
    .await
    .expect("approve schema v2");

    let v2_json = parse_mcp_ok_json(&upsert_v2_task.await.expect("join schema v2"));
    let bg_update = v2_json["batchGroupId"]
        .as_str()
        .expect("v2 batchGroupId")
        .to_owned();
    assert!(
        fs::read_to_string(kb_root.join(".pigcode-kb/types/sprint.json"))
            .expect("read sprint v2")
            .contains("Sprint v2")
    );

    // 1-click rollback of v2 -> restores v1!
    let _: KbHistoryRestoreResult = desktop_call(
        &host,
        shared::KB_HISTORY_RESTORE,
        &KbHistoryRestoreParams {
            kb_id: kb_id.clone(),
            snapshot_id: None,
            batch_group_id: Some(bg_update),
        },
    )
    .await
    .expect("rollback schema v2 -> v1");
    assert!(
        fs::read_to_string(kb_root.join(".pigcode-kb/types/sprint.json"))
            .expect("read restored sprint v1")
            .contains("Sprint v1")
    );

    // 1-click rollback of v1 create -> removes `.pigcode-kb/types/sprint.json`!
    let _: KbHistoryRestoreResult = desktop_call(
        &host,
        shared::KB_HISTORY_RESTORE,
        &KbHistoryRestoreParams {
            kb_id: kb_id.clone(),
            snapshot_id: None,
            batch_group_id: Some(bg_create),
        },
    )
    .await
    .expect("rollback schema v1 create");
    assert!(!kb_root.join(".pigcode-kb/types/sprint.json").exists());

    // -----------------------------------------------------------------------
    // 2. P1 #5A: TOCTOU — Concurrent note edit while approval is pending
    //    (caller omitted `baseRevision`!) MUST fail with conflict, NOT silently overwrite!
    // -----------------------------------------------------------------------
    let ep = lease.endpoint().clone();
    let kb_id_str = kb_id.0.clone();
    let toctou_edit_task = tokio::spawn(async move {
        mcp_call_tool(
            &ep,
            103,
            "kb_write_note",
            json!({
                "kbId": kb_id_str,
                "relPath": "doc.md",
                "body": "Agent stale overwrite.\n"
            }),
        )
        .await
    });
    let pending_edit = next_pending_approval(&mut events_rx).await;

    // Human edits `doc.md` to rev 2 while approval card is waiting!
    let _: KbNoteUpdateResult = desktop_call(
        &host,
        shared::KB_NOTE_UPDATE,
        &KbNoteUpdateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "doc.md".to_owned(),
            base_revision: 1,
            raw_content: None,
            body: Some("Human concurrent rev 2 content.\n".to_owned()),
            properties: None,
            note_type: None,
            expected_sha256: None,
            snapshot_reason: Some(KbSnapshotReason::Manual),
        },
    )
    .await
    .expect("concurrent human update to rev 2");

    // Now user approves the stale approval card -> MUST fail with conflict!
    let _: RunRespondApprovalResult = desktop_call(
        &host,
        shared::RUN_RESPOND_APPROVAL,
        &json!({
            "requestId": pending_edit.id.0,
            "decision": ApprovalDecision::AllowOnce
        }),
    )
    .await
    .expect("approve stale write");

    let stale_write_resp = toctou_edit_task.await.expect("join stale write");
    assert_eq!(
        stale_write_resp["result"]["isError"],
        json!(true),
        "concurrently edited note MUST reject stale approval: {stale_write_resp}"
    );
    assert_eq!(
        fs::read_to_string(kb_root.join("doc.md")).expect("read doc.md"),
        "Human concurrent rev 2 content.\n",
        "human rev 2 MUST NOT be silently overwritten"
    );

    // -----------------------------------------------------------------------
    // 3. P1 #5B: TOCTOU — Policy switched to `read_only` while approval pending
    //    MUST reject on commit with ZERO disk write!
    // -----------------------------------------------------------------------
    let ep = lease.endpoint().clone();
    let kb_id_str = kb_id.0.clone();
    let toctou_ro_task = tokio::spawn(async move {
        mcp_call_tool(
            &ep,
            104,
            "kb_write_note",
            json!({
                "kbId": kb_id_str,
                "relPath": "blocked-after-ro.md",
                "body": "Should never be written.\n"
            }),
        )
        .await
    });
    let pending_ro = next_pending_approval(&mut events_rx).await;

    // Switch project mount policy override to `ReadOnly` while approval is pending!
    let _: KbMountProjectResult = desktop_call(
        &host,
        desktop_only::KB_MOUNT_PROJECT,
        &KbMountProjectParams {
            kb_id: kb_id.clone(),
            project_id: proj.project.id.clone(),
            agent_policy_override: Some(KbAgentPolicy::ReadOnly),
        },
    )
    .await
    .expect("switch mount policy to read_only");

    let _: RunRespondApprovalResult = desktop_call(
        &host,
        shared::RUN_RESPOND_APPROVAL,
        &json!({
            "requestId": pending_ro.id.0,
            "decision": ApprovalDecision::AllowOnce
        }),
    )
    .await
    .expect("approve after read_only switch");

    let ro_resp = toctou_ro_task.await.expect("join ro task");
    assert_eq!(
        ro_resp["result"]["isError"],
        json!(true),
        "policy switched to read_only during approval MUST fail closed: {ro_resp}"
    );
    assert!(!kb_root.join("blocked-after-ro.md").exists());

    // Restore writable policy and test `kb_propose_batch` & `kb_delete_note` TOCTOU too!
    let _: KbMountProjectResult = desktop_call(
        &host,
        desktop_only::KB_MOUNT_PROJECT,
        &KbMountProjectParams {
            kb_id: kb_id.clone(),
            project_id: proj.project.id.clone(),
            agent_policy_override: Some(KbAgentPolicy::ApprovalWrite),
        },
    )
    .await
    .expect("restore approval_write");

    let ep = lease.endpoint().clone();
    let kb_id_str = kb_id.0.clone();
    let toctou_del_task = tokio::spawn(async move {
        mcp_call_tool(
            &ep,
            105,
            "kb_delete_note",
            json!({
                "kbId": kb_id_str,
                "relPath": "doc.md"
            }),
        )
        .await
    });
    let pending_del = next_pending_approval(&mut events_rx).await;

    // Concurrent edit to rev 3 while delete approval is pending!
    let _: KbNoteUpdateResult = desktop_call(
        &host,
        shared::KB_NOTE_UPDATE,
        &KbNoteUpdateParams {
            receipt_id: None,
            kb_id: kb_id.clone(),
            rel_path: "doc.md".to_owned(),
            base_revision: 2,
            raw_content: None,
            body: Some("Human rev 3 must survive stale delete.\n".to_owned()),
            properties: None,
            note_type: None,
            expected_sha256: None,
            snapshot_reason: Some(KbSnapshotReason::Manual),
        },
    )
    .await
    .expect("concurrent human update to rev 3");

    let _: RunRespondApprovalResult = desktop_call(
        &host,
        shared::RUN_RESPOND_APPROVAL,
        &json!({
            "requestId": pending_del.id.0,
            "decision": ApprovalDecision::AllowOnce
        }),
    )
    .await
    .expect("approve stale delete");

    let stale_del_resp = toctou_del_task.await.expect("join stale delete");
    assert_eq!(stale_del_resp["result"]["isError"], json!(true));
    assert!(
        kb_root.join("doc.md").is_file(),
        "stale delete approval MUST NOT delete concurrently modified note"
    );

    drop(lease);
    host.shutdown().await;
}

/// The watcher cannot observe writes made while the host is down. The first
/// client must see the current directory without manually rebuilding the index.
#[tokio::test]
async fn kb_restart_reconciles_external_files_before_first_tree_and_search() {
    let profile = TempDir::new().unwrap();
    let vault = TempDir::new().unwrap();
    let root = vault.path();
    fs::write(root.join("旧文.md"), "应当消失").unwrap();
    fs::write(root.join("修改.md"), "旧内容").unwrap();
    let mut host = boot_test_host(profile.path()).await;
    let registered: KbRegisterResult = desktop_call(
        &host,
        desktop_only::KB_REGISTER,
        &KbRegisterParams {
            root_path: root.display().to_string(),
            name: Some("重启测试".into()),
            description: None,
            global_enabled: Some(false),
            default_agent_policy: None,
            trash_retention_days: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(registered.kb.note_count, 2);
    let kb_id = registered.kb.id;
    host.shutdown().await;
    drop(host);

    fs::remove_file(root.join("旧文.md")).unwrap();
    fs::create_dir(root.join("新目录")).unwrap();
    fs::write(root.join("新目录/加入.md"), "本周记录\n\n[[修改]]").unwrap();
    fs::write(root.join("修改.md"), "本周记录，应用关闭期间在外部修改。").unwrap();
    fs::write(root.join("新目录/日报.md"), "日报正文").unwrap();

    let mut host = boot_test_host(profile.path()).await;
    let tree = KbTreeParams {
        kb_id: kb_id.clone(),
        folder_prefix: None,
        include_assets: Some(true),
    };
    let search = KbSearchParams {
        kb_id: Some(kb_id),
        kb_ids: vec![],
        query: KbSearchQuery {
            text: Some("本周记录".into()),
            ..Default::default()
        },
    };
    let (t, q) = tokio::join!(
        desktop_call::<_, KbTreeResult>(&host, shared::KB_TREE, &tree),
        desktop_call::<_, KbSearchResult>(&host, shared::KB_SEARCH, &search)
    );
    let t = t.unwrap();
    let q = q.unwrap();
    assert_eq!(t.total_notes, 3);
    assert!(!t.root.iter().any(|n| n.rel_path == "旧文.md"));
    for path in ["新目录/加入.md", "修改.md"] {
        assert!(q.hits.iter().any(|h| h.note.rel_path == path), "{path}");
    }
    assert_eq!(
        fs::read_to_string(root.join("修改.md")).unwrap(),
        "本周记录，应用关闭期间在外部修改。"
    );
    assert!(!root.join(".pigcode-kb").exists());
    host.shutdown().await;
}

#[tokio::test]
async fn kb_stale_clients_merge_independent_bookmarks_and_tasks_are_revision_guarded() {
    use pigcode_protocol::kb::{
        KbTaskItem, KbTaskListResult, KbTaskSetCheckedParams, KbTaskSetCheckedResult,
    };
    let profile = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let path = root.path().join("资料");
    let mut host = boot_test_host(profile.path()).await;
    let created: KbCreateResult = desktop_call(
        &host,
        desktop_only::KB_CREATE,
        &KbCreateParams {
            name: "验收".into(),
            root_path: Some(path.display().to_string()),
            description: None,
            global_enabled: Some(true),
            default_agent_policy: Some(KbAgentPolicy::ReadOnly),
            trash_retention_days: None,
        },
    )
    .await
    .unwrap();
    let kb_id = created.kb.id;
    let peer = make_mobile_peer("shared-tasks");
    let _rx = host
        .mobile_rpc()
        .unwrap()
        .connect_channel(peer.clone(), 64)
        .await;
    let mut writing = created.kb.manifest.unwrap();
    writing.inbox.dir = "归档/移动记录".into();
    let _: pigcode_protocol::kb::KbConfigureResult = desktop_call(
        &host,
        desktop_only::KB_CONFIGURE,
        &json!({"kbId":kb_id,"manifest":writing}),
    )
    .await
    .unwrap();
    let mobile: pigcode_protocol::kb::KbListResult =
        mobile_call(&host, &peer, shared::KB_LIST, &json!({}))
            .await
            .unwrap();
    let library = mobile.kbs.iter().find(|k| k.id == kb_id).unwrap();
    assert_eq!(library.inbox_dir.as_deref(), Some("归档/移动记录"));
    assert!(library.root_path.is_none() && library.manifest.is_none());
    for rel in ["清单.md", "讨论.md"] {
        let _: KbNoteCreateResult = desktop_call(
            &host,
            shared::KB_NOTE_CREATE,
            &json!({"kbId":kb_id,"relPath":rel,"body":"# 项目\n\n- [ ] 收尾\n- [x] 已办"}),
        )
        .await
        .unwrap();
    }
    let star =
        |rel: &str| json!({"kbId":kb_id,"changedNote":rel,"items":[{"kind":"note","target":rel}]});
    let _: KbBookmarksSetResult = desktop_call(&host, shared::KB_BOOKMARKS_SET, &star("清单.md"))
        .await
        .unwrap();
    let pair: KbBookmarksSetResult =
        mobile_call(&host, &peer, shared::KB_BOOKMARKS_SET, &star("讨论.md"))
            .await
            .unwrap();
    assert_eq!(
        pair.items.len(),
        2,
        "stale client must not replace the whole list"
    );
    let single: KbBookmarksSetResult = desktop_call(
        &host,
        shared::KB_BOOKMARKS_SET,
        &json!({"kbId":kb_id,"changedNote":"清单.md","items":[]}),
    )
    .await
    .unwrap();
    assert_eq!(single.items[0].target, "讨论.md");
    let query = json!({"kbId":kb_id,"query":"收尾","checked":false,"limit":1});
    let page: KbTaskListResult = mobile_call(&host, &peer, shared::KB_TASK_LIST, &query)
        .await
        .unwrap();
    assert_eq!(
        (page.total, page.remaining, page.next_offset),
        (2, 2, Some(1))
    );
    let item: &KbTaskItem = &page.items[0];
    assert_eq!(item.line, 3);
    let edit = KbTaskSetCheckedParams {
        kb_id: kb_id.clone(),
        rel_path: item.rel_path.clone(),
        checked: true,
        block_index: item.block_index,
        base_revision: item.revision,
        expected_sha256: item.content_sha256.clone(),
    };
    let saved: KbTaskSetCheckedResult =
        mobile_call(&host, &peer, shared::KB_TASK_SET_CHECKED, &edit)
            .await
            .unwrap();
    assert!(saved.revision > item.revision);
    assert!(
        fs::read_to_string(path.join(&item.rel_path))
            .unwrap()
            .contains("- [x] 收尾")
    );
    let conflict =
        desktop_call::<_, KbTaskSetCheckedResult>(&host, shared::KB_TASK_SET_CHECKED, &edit)
            .await
            .unwrap_err();
    assert_eq!(conflict.code, ErrorCode::Conflict);
    let refreshed: KbTaskListResult = desktop_call(&host, shared::KB_TASK_LIST, &query)
        .await
        .unwrap();
    assert_eq!(
        (refreshed.total, refreshed.remaining, refreshed.next_offset),
        (2, 1, None)
    );
    let remaining = &refreshed.items[0];
    let target = json!({"kbId":kb_id,"relPath":remaining.rel_path,"blockIndex":remaining.block_index,"checked":remaining.checked,
        "expectedSha256":remaining.content_sha256,"baseRevision":remaining.revision});
    let due = json!({"target":target,"dueDate":"2026-12-14"});
    let written: KbTaskSetCheckedResult = mobile_call(&host, &peer, shared::KB_TASK_SET_DUE, &due)
        .await
        .unwrap();
    assert!(written.revision > remaining.revision);
    let page: KbTaskListResult = desktop_call(
        &host,
        shared::KB_TASK_LIST,
        &json!({"kbId":kb_id,"due":"overdue","today":"2026-12-15","limit":1}),
    )
    .await
    .unwrap();
    assert_eq!(
        (page.due_today, page.overdue, page.next_offset),
        (Some(0), Some(1), None)
    );
    assert_eq!(page.items[0].label, "收尾");
    assert_eq!(page.items[0].due_date.as_deref(), Some("2026-12-14"));
    let conflict = desktop_call::<_, KbTaskSetCheckedResult>(
        &host,
        shared::KB_TASK_SET_DUE,
        &json!({"target":target}),
    )
    .await
    .unwrap_err();
    assert_eq!(conflict.code, ErrorCode::Conflict);
    let note = fs::read_to_string(path.join(&remaining.rel_path)).unwrap();
    assert!(note.contains("- [ ] 收尾 📅 2026-12-14"));
    host.shutdown().await;
}

#[tokio::test]
async fn kb_exact_search_combines_folder_text_and_tag_while_summary_paging_omits_bodies() {
    let profile = TempDir::new().unwrap();
    let vault = TempDir::new().unwrap();
    let root = vault.path();
    fs::create_dir(root.join("版本里程碑")).unwrap();
    fs::write(
        root.join("版本里程碑/复查.md"),
        "---\ntags: [会议]\naliases: [交付方案]\n---\n检查离线恢复\n\n[[引言]]",
    )
    .unwrap();
    fs::write(
        root.join("版本里程碑/上架.md"),
        "---\ntags: [会议]\n---\n这次不用重新提交。",
    )
    .unwrap();
    fs::write(
        root.join("其它.md"),
        "---\ntags: [会议]\n---\n检查离线恢复\n\n[[引言]]",
    )
    .unwrap();
    fs::write(root.join("引言.md"), "纯粹是被其它文章提到的背景。").unwrap();
    let mut host = boot_test_host(profile.path()).await;
    let registered: KbRegisterResult = desktop_call(
        &host,
        desktop_only::KB_REGISTER,
        &KbRegisterParams {
            root_path: root.display().to_string(),
            name: Some("搜索".into()),
            description: None,
            global_enabled: Some(false),
            default_agent_policy: None,
            trash_retention_days: None,
        },
    )
    .await
    .unwrap();
    let kb_id = registered.kb.id;
    let req = json!({"kbId":kb_id,"query":{"text":"版本里程碑 离线恢复 #会议","matchAll":true}});
    let q: KbSearchResult = desktop_call(&host, shared::KB_SEARCH, &req).await.unwrap();
    assert_eq!(
        q.total_count, 1,
        "only rows satisfying all words and tags should appear"
    );
    assert_eq!(q.hits[0].note.rel_path, "版本里程碑/复查.md");
    assert!(q.hits[0].snippet.as_ref().unwrap().contains("离线恢复"));
    let req = json!({"kbId":kb_id,"query":{"text":"离线恢复","matchAll":true}});
    let q: KbSearchResult = desktop_call(&host, shared::KB_SEARCH, &req).await.unwrap();
    assert_eq!(
        q.total_count, 2,
        "graph-only neighbors must not hide direct matches"
    );
    let mut cursor: Option<String> = None;
    let mut rows = std::collections::BTreeMap::new();
    for _ in 0..2 {
        let req = json!({"kbId":kb_id,"query":{"limit":2,"cursor":cursor,"includeSnippets":false}});
        let page: KbSearchResult = desktop_call(&host, shared::KB_SEARCH, &req).await.unwrap();
        assert_eq!(page.total_count, 4);
        assert_eq!(page.hits.len(), 2);
        assert!(page.hits.iter().all(|h| h.snippet.is_none()));
        for hit in page.hits {
            rows.insert(hit.note.rel_path.clone(), hit.note);
        }
        cursor = page.next_cursor;
    }
    assert!(cursor.is_none());
    assert_eq!(rows.len(), 4);
    assert_eq!(rows["版本里程碑/复查.md"].aliases, ["交付方案"]);
    assert_eq!(rows["引言.md"].backlink_count, 2);
    assert!(!root.join(".pigcode-kb").exists());
    host.shutdown().await;
}

#[tokio::test]
async fn quick_capture_retries_after_a_lost_reply_never_duplicate_the_note() {
    let profile = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let mut host = boot_test_host(profile.path()).await;
    let library: KbRegisterResult = desktop_call(
        &host,
        desktop_only::KB_REGISTER,
        &KbRegisterParams {
            root_path: root.path().display().to_string(),
            name: Some("速记".into()),
            description: None,
            global_enabled: Some(false),
            default_agent_policy: None,
            trash_retention_days: None,
        },
    )
    .await
    .unwrap();
    let id = library.kb.id;
    let token = "83c2aacf-9c22-4134-9e79-d323d0b1adc0";
    let check = json!({"kbId":id,"captureId":token});
    let req = json!({"kbId":id,"captureId":token,"stem":"会议","body":"- [ ] 跟进"});
    let existing = root.path().join("inbox");
    fs::create_dir_all(&existing).unwrap();
    fs::write(existing.join("会议.md"), "原文").unwrap();
    let missing: Value = desktop_call(&host, "kb.capture", &check).await.unwrap();
    assert!(missing["relPath"].is_null());
    let receipt: Value = desktop_call(&host, "kb.capture", &req).await.unwrap();
    assert_eq!(receipt["relPath"], "inbox/会议 2.md");
    host.shutdown().await;
    drop(host);

    let mut host = boot_test_host(profile.path()).await;
    let peer = make_mobile_peer("capture-retry");
    let _rx = host
        .mobile_rpc()
        .unwrap()
        .connect_channel(peer.clone(), 64)
        .await;
    let prior: Value = mobile_call(&host, &peer, "kb.capture", &check)
        .await
        .unwrap();
    assert_eq!(prior, receipt);
    let again: Value = mobile_call(&host, &peer, "kb.capture", &req).await.unwrap();
    assert_eq!(again, receipt);
    let mut changed = req.clone();
    changed["body"] = json!("不能误提交");
    assert!(
        desktop_call::<_, Value>(&host, "kb.capture", &changed)
            .await
            .is_err()
    );
    assert_eq!(
        fs::read_to_string(existing.join("会议.md")).unwrap(),
        "原文"
    );
    assert_eq!(
        fs::read_to_string(existing.join("会议 2.md")).unwrap(),
        "- [ ] 跟进"
    );
    assert_eq!(fs::read_dir(&existing).unwrap().count(), 2);
    host.shutdown().await;
}
