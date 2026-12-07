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
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper::{Method, Request, header};
use hyper_util::rt::TokioIo;
use pigcode_host::agents::adapter::CancelSignal;
use pigcode_host::agents::approval::is_auto_approved_tool;
use pigcode_host::agents::mcp_bridge::{McpBridgeEndpoint, ToolCallContext};
use pigcode_host::kb::{KB_ASSET_MAX_CHUNK_BYTES, sha256_hex};
use pigcode_host::storage::{
    CURRENT_SCHEMA_VERSION, NewThread, NewThreadEvent,
};
use pigcode_host::transport::AuthenticatedPeer;
use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
use pigcode_protocol::domain::{
    DeviceId, DevicePlatform, DeviceRole, HostEvent, PermissionMode, RunId, ThreadEventPayload,
    ThreadId,
};
use pigcode_protocol::pairing::TransportChannel;
use pigcode_protocol::kb::{
    KB_SCHEMA_VERSION, KbAgentPolicy, KbAssetReadChunkParams, KbAssetReadChunkResult,
    KbAssetUploadChunkParams, KbAssetUploadChunkResult, KbBookmarkItem, KbBookmarksListParams,
    KbBookmarksListResult, KbBookmarksSetParams, KbBookmarksSetResult, KbChangedParams,
    KbConfigureParams, KbConfigureResult, KbConflictDetail, KbCreateParams, KbCreateResult,
    KbDailyOpenParams, KbDailyOpenResult, KbDataView, KbDistillCommitParams,
    KbDistillCommitResult, KbDistillPreviewParams, KbDistillPreviewResult, KbFieldDef, KbFieldKind,
    KbFilterExpr, KbFilterOp, KbGraphGlobalParams, KbGraphLocalParams, KbGraphResult,
    KbHistoryDiffParams, KbHistoryDiffResult, KbHistoryListParams, KbHistoryListResult,
    KbHistoryRestoreParams, KbHistoryRestoreResult, KbImportExternalParams,
    KbImportSourceKind, KbLinksBacklinksParams, KbLinksBacklinksResult, KbLinksOutlinksParams,
    KbLinksOutlinksResult, KbListParams, KbListResult, KbMountProjectParams, KbMountProjectResult,
    KbNoteChangeKind, KbNoteChangedParams, KbNoteCreateParams, KbNoteCreateResult,
    KbNoteDeleteParams, KbNoteDeleteResult, KbNoteReadParams, KbNoteReadResult, KbNoteRenameParams,
    KbNoteRenameResult, KbNoteRestoreParams, KbNoteRestoreResult, KbNoteType, KbNoteUpdateParams,
    KbNoteUpdateResult, KbRegisterParams, KbRegisterResult, KbReindexParams, KbReindexResult,
    KbSchemaChangeKind, KbSchemaChangedParams, KbSearchParams, KbSearchQuery, KbSearchResult,
    KbSelectOption, KbSnapshotReason,
    KbSortDirection, KbSortRule, KbSubscribeParams, KbSubscribeResult, KbTemplateApplyParams,
    KbTemplateApplyResult, KbTemplateListParams, KbTemplateListResult, KbTrashListParams,
    KbTrashListResult, KbTrashPurgeParams, KbTrashPurgeResult, KbTreeParams, KbTreeResult,
    KbTypeListParams, KbTypeListResult, KbTypeUpsertParams, KbTypeUpsertResult,
    KbUnmountProjectParams, KbUnmountProjectResult, KbUnregisterParams, KbUnregisterResult,
    KbUnsubscribeParams, KbUnsubscribeResult, KbViewLayout, KbViewListParams, KbViewListResult,
    KbViewQueryParams, KbViewQueryResult, KbViewSource, KbViewUpsertParams, KbViewUpsertResult,
};
use pigcode_protocol::methods::{
    ProjectAddParams, ProjectAddResult, desktop_only, notifications, shared,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError, RpcMessage, RpcRequest};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio::time::timeout;
use uuid::Uuid;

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
    assert_eq!(resp.status(), hyper::StatusCode::OK);
    let raw = resp
        .into_body()
        .collect()
        .await
        .expect("read MCP body")
        .to_bytes();
    serde_json::from_slice(&raw).expect("parse MCP JSON-RPC response")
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
    assert!(!reg.kb.has_meta_layer, "zero-intrusion must not create .pigcode-kb");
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
    assert!(legacy_file.is_file(), "disk files must be preserved on default unregister");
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
    assert_eq!(mounted.mount.agent_policy_override, Some(KbAgentPolicy::ApprovalWrite));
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

    let import_err = desktop_call::<_, Value>(
        &host,
        desktop_only::KB_IMPORT_EXTERNAL,
        &KbImportExternalParams {
            source_path: legacy_dir.display().to_string(),
            source_kind: KbImportSourceKind::MarkdownFolder,
            target_name: "Imported".to_owned(),
            target_root_path: None,
            global_enabled: None,
            default_agent_policy: None,
        },
    )
    .await
    .expect_err("importExternal is Slice 7");
    assert_eq!(import_err.code, ErrorCode::MethodNotFound);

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
            view: adr_view,
        },
    )
    .await
    .expect("kb.view.upsert");
    assert_eq!(view_up.view.slug, "adr-board");

    // 4. Create structured notes with wikilinks, tags, anchors, and ghost link.
    let mut adr_props = BTreeMap::new();
    adr_props.insert("status".to_owned(), json!("accepted"));
    let adr_note: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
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
    assert!(adr_note.note.summary.note_id.as_deref().is_some_and(|id| id.starts_with("nt_")));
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
    assert_eq!(renamed.note.summary.rel_path, "decisions/0003-structured-kb.md");
    assert!(renamed.updated_backlinks >= 1);
    assert!(renamed.affected_paths.contains(&"engineering/overview.md".to_owned()));
    let batch_group_id = renamed.batch_group_id.clone().expect("batchGroupId");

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
            batch_group_id: Some(batch_group_id),
        },
    )
    .await
    .expect("batch rollback");
    assert!(rolled_back.restored_count >= 2);
    assert!(kb_root.join("adr/0003-kb-format.md").is_file());
    assert!(!kb_root.join("decisions/0003-structured-kb.md").exists());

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
                text: Some("事实源".to_owned()),
                note_types: vec!["adr".to_owned()],
                tags: vec!["architecture".to_owned()],
                folder_prefix: None,
                filter: None,
                near_note_key: None,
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

    let bm_set: KbBookmarksSetResult = desktop_call(
        &host,
        shared::KB_BOOKMARKS_SET,
        &KbBookmarksSetParams {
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
    assert_eq!(preview.draft.source.project_id, Some(proj.project.id.clone()));
    assert!(preview.draft.body.contains("Per-KB WAL SQLite"));

    let committed: KbDistillCommitResult = desktop_call(
        &host,
        shared::KB_DISTILL_COMMIT,
        &KbDistillCommitParams {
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
    fs::write(kb_root.join(".git/config"), "[core]\n\trepositoryformatversion = 0\n")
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
            matches!(read_err.code, ErrorCode::Forbidden | ErrorCode::InvalidParams),
            "bad path `{bad}` got unexpected code {:?}",
            read_err.code
        );

        let create_err = mobile_call::<_, KbNoteCreateResult>(
            &host,
            &peer,
            shared::KB_NOTE_CREATE,
            &KbNoteCreateParams {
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
            matches!(create_err.code, ErrorCode::Forbidden | ErrorCode::InvalidParams),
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
            matches!(asset_err.code, ErrorCode::Forbidden | ErrorCode::InvalidParams),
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
            kb_id: kb_id.clone(),
            rel_path: "mobile/field-notes.md".to_owned(),
            base_revision: 1,
            raw_content: None,
            body: Some("# 移动端现场记录\n\n已更新内容 [[mobile/target]] #field/ops。\n".to_owned()),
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
    assert!(desk_saw_external, "Desktop event bus must receive external FS KbNoteChanged");

    // 4b. External `.pigcode-kb/types/*.json` edit on a `kb.create` KB (whose manifest ignoreGlobs
    //     contains `".pigcode-kb/**"`) MUST emit `kb.schemaChanged` to BOTH Desktop & subscribed
    //     Mobile AND refresh soft diagnostics for existing notes!
    let adr_note: KbNoteCreateResult = desktop_call(
        &host,
        shared::KB_NOTE_CREATE,
        &KbNoteCreateParams {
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
    assert!(desk_saw_upsert, "Desktop bus must receive immediate kb.type.upsert KbSchemaChanged");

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
        "mcp__pigcode__kb_list",
        "mcp__pigcode__kb_search",
        "mcp__pigcode__kb_read_note",
        "mcp__pigcode__kb_graph_neighbors",
        "mcp__pigcode__kb_query_view",
    ] {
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
            kb_id: kb_beta.kb.id.clone(),
            rel_path: "beta-secret.md".to_owned(),
            title: Some("Beta Confidential".to_owned()),
            note_type: None,
            body: "# Beta Confidential\n\nShared keyword: quantum-shared and quantum-beta-only.\n".to_owned(),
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
    assert!(!graph_a["backlinks"].as_array().expect("backlinks").is_empty());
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

    // 11. Base MCP route (no session token) sees ONLY globally enabled KBs (fail-closed!).
    let base_endpoint = bridge.endpoint();
    let res_list_base = mcp_post_json(
        &base_endpoint,
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": { "name": "kb_list", "arguments": {} }
        }),
    )
    .await;
    let list_base_json: Value = serde_json::from_str(
        res_list_base["result"]["content"][0]["text"]
            .as_str()
            .expect("base kb_list text"),
    )
    .expect("parse base kb_list");
    let kbs_base = list_base_json["knowledgeBases"].as_array().expect("kbs base");
    assert_eq!(kbs_base.len(), 1);
    assert_eq!(kbs_base[0]["kbId"], json!(kb_global.kb.id.0));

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
