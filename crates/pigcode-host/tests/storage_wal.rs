use std::collections::BTreeSet;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use pigcode_host::storage::{
    AgentSessionStatus, CURRENT_SCHEMA_VERSION, HOST_RESTART_REASON, HOST_RESTARTED_NOTICE_KEY,
    HandoffDelivery, HandoffStrategy, ItemAttribution, NewAgentSession, NewCheckpoint,
    NewPendingRequest, NewProject, NewRun, NewThread, NewThreadEvent, NewThreadHandoff,
    NewWorktree, PendingRequestStatus, ProjectListQuery, ReceiptLookup, ReceiptOutcome,
    RunStatusUpdate, StorageError, StorageHandle, ThreadEventsQuery, ThreadItemKind,
    ThreadListQuery, ThreadPatch, compute_request_fingerprint, open_read_only, plan_item_id,
    subagent_item_id, tool_item_id,
};
use pigcode_protocol::{
    ApprovalPayload, CheckpointId, CheckpointPhase, CommandId, ErrorCode, HostId, NoticeLevel,
    PendingRequestKind, PermissionMode, PlanStep, PlanStepStatus, ProjectId, QuestionItem,
    QuestionOption, RequestActionState, RequestId, RunId, RunStatus, ThreadEventPayload, ThreadId,
    ThreadStatus, WorktreeStatus,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use tempfile::TempDir;

async fn setup_project_and_thread(
    storage: &StorageHandle,
    suffix: &str,
) -> (ProjectId, ThreadId, String) {
    let project = storage
        .create_project(NewProject {
            id: None,
            root_path: format!("/workspace/project-{suffix}"),
            name: format!("Project {suffix}"),
            created_at: None,
        })
        .await
        .expect("create project");
    let thread = storage
        .create_thread(NewThread {
            id: None,
            project_id: project.id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: format!("Thread {suffix}"),
            default_agent_id: "claude".to_owned(),
            default_instance_id: Some("inst-claude".to_owned()),
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread");
    let session = storage
        .create_agent_session(NewAgentSession {
            id: None,
            thread_id: thread.id.clone(),
            agent_id: "claude".to_owned(),
            instance_id: Some("inst-claude".to_owned()),
            native_session_id: Some(format!("native-{suffix}")),
            cwd: format!("/workspace/project-{suffix}"),
            status: AgentSessionStatus::Active,
            created_at: None,
        })
        .await
        .expect("create session");
    (project.id, thread.id, session.id)
}

#[tokio::test]
async fn schema_v1_pragmas_tables_indexes_permissions_and_reopen() {
    let temp = TempDir::new().expect("tempdir");
    let db_path = temp.path().join("nested").join("pigcode.db");

    let storage = StorageHandle::open(&db_path).expect("open fresh v1 db");
    assert_eq!(storage.db_path(), db_path.as_path());
    assert_eq!(
        storage.schema_version().await.expect("schema version"),
        CURRENT_SCHEMA_VERSION
    );

    let pragmas = storage.inspect_pragmas().await.expect("inspect pragmas");
    assert_eq!(pragmas.journal_mode.to_ascii_lowercase(), "wal");
    assert_eq!(pragmas.synchronous, 1, "expected PRAGMA synchronous=NORMAL");
    assert!(pragmas.foreign_keys, "expected PRAGMA foreign_keys=ON");
    assert_eq!(pragmas.busy_timeout, 5_000);
    assert_eq!(pragmas.user_version, 1);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&db_path)
            .expect("stat db")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "pigcode.db must have 0600 POSIX permissions");
    }

    // Verify the v1 tables, additive Bot tables, and expected indexes via read-only connection.
    let ro = open_read_only(&db_path).expect("open read-only");
    let mut stmt = ro
        .prepare(
            "SELECT name FROM sqlite_master
             WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
             ORDER BY name",
        )
        .expect("prepare table list");
    let tables: BTreeSet<String> = stmt
        .query_map([], |row| row.get(0))
        .expect("query tables")
        .map(|res| res.expect("table name"))
        .collect();
    let expected_tables: BTreeSet<String> = [
        "agent_sessions",
        "attachments",
        "bot_action_approvals",
        "bot_audit_events",
        "bot_channel_dispatches",
        "bot_channel_members",
        "bot_channel_messages",
        "bot_channels",
        "bot_connector_events",
        "bot_connector_pairing_failures",
        "bot_connector_pairing_requests",
        "bot_connector_pending_deliveries",
        "bot_connectors",
        "bot_forgotten_memory_hashes",
        "bot_item_events",
        "bot_items",
        "bot_learning_cursors",
        "bot_learning_proposals",
        "bot_reminders",
        "bot_routine_runs",
        "bot_routines",
        "bot_side_task_queue",
        "bots",
        "checkpoints",
        "command_receipts",
        "delegated_tasks",
        "external_usage_records",
        "knowledge_bases",
        "pending_requests",
        "project_knowledge_bases",
        "projects",
        "run_usage",
        "runs",
        "thread_events",
        "thread_handoffs",
        "thread_items",
        "threads",
        "usage_sync_state",
        "worktrees",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(tables, expected_tables);

    let mut idx_stmt = ro
        .prepare(
            "SELECT name FROM sqlite_master
             WHERE type = 'index' AND name NOT LIKE 'sqlite_%'
             ORDER BY name",
        )
        .expect("prepare index list");
    let indexes: BTreeSet<String> = idx_stmt
        .query_map([], |row| row.get(0))
        .expect("query indexes")
        .map(|res| res.expect("index name"))
        .collect();
    for expected_idx in [
        "idx_worktrees_checkout",
        "idx_worktrees_origin",
        "idx_threads_parent",
        "idx_threads_worktree",
        "idx_threads_project",
        "idx_runs_thread",
        "idx_runs_status",
        "idx_thread_events_thread_seq",
        "idx_thread_items_position",
        "idx_thread_handoffs_thread",
        "idx_agent_sessions_lookup",
        "idx_pending_requests_thread_status",
        "idx_checkpoints_thread_created",
        "idx_checkpoints_thread_run",
        "idx_ext_usage_time",
        "idx_ext_usage_inst_time",
        "idx_bot_action_approvals_subject",
        "idx_bot_reminders_due",
        "idx_bot_connectors_bot",
        "idx_bot_connectors_route",
        "idx_bot_connector_events_dedup",
        "idx_bot_connector_events_inbound_run",
        "idx_bot_connector_pending_deliveries_conn",
        "idx_bot_channel_members_channel",
        "idx_bot_channel_messages_channel_time",
        "idx_project_kb_kb",
    ] {
        assert!(
            indexes.contains(expected_idx),
            "missing required index {expected_idx}; found {indexes:?}"
        );
    }
    drop(stmt);
    drop(idx_stmt);
    drop(ro);

    // Seed a project, shut down cleanly, verify post-shutdown rejection, and re-open idempotently.
    let created = storage
        .create_project(NewProject {
            id: None,
            root_path: "/repo/reopen".to_owned(),
            name: "Reopen".to_owned(),
            created_at: None,
        })
        .await
        .expect("create project");
    storage.shutdown().await.expect("first shutdown");
    storage
        .shutdown()
        .await
        .expect("second shutdown idempotent");

    let closed_err = storage
        .get_project(created.id.clone())
        .await
        .expect_err("actor must reject requests after shutdown");
    assert!(matches!(closed_err, StorageError::ActorClosed));

    let reopened = StorageHandle::open(&db_path).expect("reopen existing v1 db");
    let fetched = reopened
        .get_project(created.id.clone())
        .await
        .expect("fetch after reopen")
        .expect("project persisted across reopen");
    assert_eq!(fetched.name, "Reopen");
    reopened.shutdown().await.expect("shutdown reopened");
}

#[tokio::test]
async fn higher_user_version_rejected_with_zero_writes() {
    let temp = TempDir::new().expect("tempdir");

    // Case 1: Rollback-journal database with user_version = 2 must suffer zero bytes written
    // and zero -wal/-shm sidecar files created.
    let db_path = temp.path().join("future_v2.db");
    {
        let conn = Connection::open(&db_path).expect("create future db");
        conn.execute_batch(
            "CREATE TABLE future_v2_only (id INTEGER PRIMARY KEY, label TEXT NOT NULL);
             INSERT INTO future_v2_only (id, label) VALUES (1, 'preserve-me');
             PRAGMA user_version = 2;",
        )
        .expect("seed v2 db");
    }
    let bytes_before = fs::read(&db_path).expect("read raw bytes before");
    let wal_path = temp.path().join("future_v2.db-wal");
    let shm_path = temp.path().join("future_v2.db-shm");
    assert!(!wal_path.exists());
    assert!(!shm_path.exists());

    let err = StorageHandle::open(&db_path).expect_err("must reject user_version = 2");
    assert!(
        matches!(
            err,
            StorageError::UnsupportedSchemaVersion {
                found: 2,
                max_supported: 1
            }
        ),
        "unexpected error: {err:?}"
    );

    let bytes_after = fs::read(&db_path).expect("read raw bytes after");
    assert_eq!(
        bytes_before, bytes_after,
        "rejected higher-version DB must have zero bytes modified"
    );
    assert!(
        !wal_path.exists() && !shm_path.exists(),
        "rejected DB must not create -wal or -shm files"
    );

    // Case 2: WAL-mode database with user_version = 2 must also be rejected with zero mutation.
    let wal_db_path = temp.path().join("future_v2_wal.db");
    {
        let conn = Connection::open(&wal_db_path).expect("create wal v2 db");
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE future_v2_wal (id INTEGER PRIMARY KEY);
             INSERT INTO future_v2_wal (id) VALUES (42);
             PRAGMA user_version = 2;",
        )
        .expect("seed wal v2 db");
    }
    let wal_err = StorageHandle::open(&wal_db_path).expect_err("must reject WAL user_version = 2");
    assert!(matches!(
        wal_err,
        StorageError::UnsupportedSchemaVersion {
            found: 2,
            max_supported: 1
        }
    ));
    let check_conn = Connection::open_with_flags(
        &wal_db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("reopen wal v2 ro");
    let version: i32 = check_conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read user_version");
    assert_eq!(version, 2);
    let projects_table_count: i64 = check_conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'projects'",
            [],
            |row| row.get(0),
        )
        .expect("check no v1 tables created");
    assert_eq!(projects_table_count, 0);

    // Case 3: Negative user_version rejected with zero writes.
    let neg_db_path = temp.path().join("negative.db");
    {
        let conn = Connection::open(&neg_db_path).expect("create negative db");
        conn.pragma_update(None, "user_version", -1)
            .expect("set negative user_version");
    }
    let neg_before = fs::read(&neg_db_path).expect("neg bytes before");
    let neg_err = StorageHandle::open(&neg_db_path).expect_err("must reject negative version");
    assert!(matches!(
        neg_err,
        StorageError::InvalidSchemaVersion { found: -1 }
    ));
    assert_eq!(neg_before, fs::read(&neg_db_path).expect("neg bytes after"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wal_concurrent_read_write_stress_and_graceful_drain() {
    let temp = TempDir::new().expect("tempdir");
    let db_path = temp.path().join("stress.db");
    // Deliberately tight bounded channel capacity to exercise real backpressure.
    let storage = StorageHandle::open_with_capacity(&db_path, 16).expect("open stress db");

    let mut thread_ids = Vec::new();
    for i in 0..4 {
        let (_proj, tid, _sess) = setup_project_and_thread(&storage, &format!("stress-{i}")).await;
        thread_ids.push(tid);
    }

    let stop_readers = Arc::new(AtomicBool::new(false));
    let mut os_readers = Vec::new();
    for _ in 0..2 {
        let path_clone = db_path.clone();
        let stop_flag = Arc::clone(&stop_readers);
        os_readers.push(thread::spawn(move || -> u64 {
            let conn = open_read_only(&path_clone).expect("open concurrent RO WAL reader");
            let mut reads = 0u64;
            while !stop_flag.load(Ordering::Acquire) {
                let count: i64 = conn
                    .query_row("SELECT COUNT(*) FROM thread_events", [], |r| r.get(0))
                    .expect("concurrent WAL SELECT must not fail with SQLITE_BUSY");
                assert!(count >= 0);
                reads += 1;
            }
            reads
        }));
    }

    let mut writer_tasks = Vec::new();
    for (idx, tid) in thread_ids.iter().cloned().enumerate() {
        let handle = storage.clone();
        writer_tasks.push(tokio::spawn(async move {
            let mut prev_seq = 0u64;
            for step in 0..40 {
                let ev = handle
                    .append_event(NewThreadEvent::new(
                        tid.clone(),
                        None,
                        ThreadEventPayload::MessageUser {
                            text: format!("writer-{idx}-msg-{step}"),
                            attachments: Vec::new(),
                            skill_refs: Vec::new(),
                        },
                    ))
                    .await
                    .expect("concurrent append");
                assert!(ev.seq > prev_seq, "seq must strictly increase");
                prev_seq = ev.seq;
            }
        }));
    }

    let mut async_reader_tasks = Vec::new();
    for tid in &thread_ids {
        let tid = tid.clone();
        let handle = storage.clone();
        async_reader_tasks.push(tokio::spawn(async move {
            for _ in 0..25 {
                let page = handle
                    .history_events(tid.clone(), None, Some(10))
                    .await
                    .expect("concurrent async read");
                let items = handle
                    .list_thread_items(tid.clone())
                    .await
                    .expect("concurrent list items");
                assert!(page.latest_seq >= page.events.last().map_or(0, |e| e.seq));
                assert!(items.len() <= 40);
            }
        }));
    }

    for task in writer_tasks {
        task.await.expect("writer task join");
    }
    for task in async_reader_tasks {
        task.await.expect("reader task join");
    }

    stop_readers.store(true, Ordering::Release);
    for reader in os_readers {
        let count = reader.join().expect("os reader join");
        assert!(count > 0, "external RO WAL reader should complete reads");
    }

    // Verify all 4 * 40 = 160 events and 160 projected items landed cleanly.
    let mut total_events = 0usize;
    let mut total_items = 0usize;
    for tid in &thread_ids {
        let page = storage
            .catch_up_events(tid.clone(), 0, Some(100))
            .await
            .expect("verify events");
        assert_eq!(page.events.len(), 40);
        assert!(!page.has_more);
        total_events += page.events.len();

        let items = storage
            .list_thread_items(tid.clone())
            .await
            .expect("verify items");
        assert_eq!(items.len(), 40);
        for (pos, item) in items.iter().enumerate() {
            assert_eq!(item.position, pos as i64);
            assert_eq!(item.kind, ThreadItemKind::UserMessage);
        }
        total_items += items.len();
    }
    assert_eq!(total_events, 160);
    assert_eq!(total_items, 160);

    // Enqueue one final write right before shutdown to confirm FIFO drain before exit.
    let drain_handle = storage.clone();
    let drain_tid = thread_ids[0].clone();
    let pending_write = tokio::spawn(async move {
        drain_handle
            .append_event(NewThreadEvent::new(
                drain_tid,
                None,
                ThreadEventPayload::Notice {
                    key: Some("drain.check".to_owned()),
                    message: "must commit before shutdown".to_owned(),
                    level: Some(NoticeLevel::Info),
                },
            ))
            .await
            .expect("queued write before shutdown must succeed")
    });
    let drained_ev = pending_write.await.expect("join drain write");
    storage.shutdown().await.expect("graceful shutdown");

    let reopened = StorageHandle::open(&db_path).expect("reopen after shutdown");
    assert_eq!(
        reopened
            .get_event(drained_ev.seq)
            .await
            .expect("get drained event")
            .expect("drained event persisted")
            .seq,
        drained_ev.seq
    );
    reopened.shutdown().await.expect("final shutdown");
}

#[tokio::test]
async fn atomic_dual_write_event_and_item_projection_consistency() {
    let temp = TempDir::new().expect("tempdir");
    let db_path = temp.path().join("dual_write.db");
    let storage = StorageHandle::open(&db_path).expect("open db");

    let (_proj_id, thread_id, session_id) = setup_project_and_thread(&storage, "dual").await;
    let run = storage
        .create_run(NewRun {
            id: None,
            thread_id: thread_id.clone(),
            agent_session_id: session_id.clone(),
            status: RunStatus::Running,
            started_at: Some("2026-11-30T10:00:00.000Z".to_owned()),
        })
        .await
        .expect("create run");

    // 1. RunStarted updates thread's last_agent/instance/model without creating an item.
    let e_start = storage
        .append_event_with_item(
            NewThreadEvent::new(
                thread_id.clone(),
                Some(run.id.clone()),
                ThreadEventPayload::RunStarted {
                    agent_id: Some("claude".to_owned()),
                    instance_id: Some("inst-claude".to_owned()),
                    model_id: Some("claude-sonnet-4".to_owned()),
                },
            )
            .with_created_at("2026-11-30T10:00:01.000Z"),
        )
        .await
        .expect("append run-started");
    assert!(e_start.projected_item.is_none());

    let thread_after_start = storage
        .get_thread(thread_id.clone())
        .await
        .expect("get thread")
        .expect("thread exists");
    assert_eq!(thread_after_start.last_agent_id.as_deref(), Some("claude"));
    assert_eq!(
        thread_after_start.last_instance_id.as_deref(),
        Some("inst-claude")
    );
    assert_eq!(
        thread_after_start.last_model_id.as_deref(),
        Some("claude-sonnet-4")
    );
    assert_eq!(thread_after_start.updated_at, "2026-11-30T10:00:01.000Z");
    assert_eq!(thread_after_start.latest_seq, e_start.event.seq);

    // 2. User message -> position 0, attribution auto-resolved from run/session.
    let e_user = storage
        .append_event_with_item(NewThreadEvent::new(
            thread_id.clone(),
            Some(run.id.clone()),
            ThreadEventPayload::MessageUser {
                text: "Run cargo test".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ))
        .await
        .expect("append user msg");
    let user_item = e_user.projected_item.expect("user item projected");
    assert_eq!(user_item.position, 0);
    assert_eq!(user_item.kind, ThreadItemKind::UserMessage);
    assert_eq!(user_item.updated_seq, e_user.event.seq);
    assert_eq!(user_item.agent_id.as_deref(), Some("claude"));
    assert_eq!(user_item.instance_id.as_deref(), Some("inst-claude"));
    assert_eq!(
        user_item.agent_session_id.as_deref(),
        Some(session_id.as_str())
    );

    // 3. ToolStarted + ToolCompleted (Bash -> Command) update a single item in place.
    let e_bash_start = storage
        .append_event_with_item(NewThreadEvent::new(
            thread_id.clone(),
            Some(run.id.clone()),
            ThreadEventPayload::ToolStarted {
                tool_id: "t-bash".to_owned(),
                tool_name: "Bash".to_owned(),
                summary: Some("cargo test".to_owned()),
                input: Some(json!({"cmd": "cargo test"})),
                parent_tool_use_id: None,
            },
        ))
        .await
        .expect("append bash start");
    let bash_started = e_bash_start.projected_item.expect("bash item");
    assert_eq!(bash_started.id, tool_item_id(&thread_id, "t-bash"));
    assert_eq!(bash_started.position, 1);
    assert_eq!(bash_started.kind, ThreadItemKind::Command);
    assert_eq!(bash_started.status, "running");

    let e_bash_done = storage
        .append_event_with_item(NewThreadEvent::new(
            thread_id.clone(),
            Some(run.id.clone()),
            ThreadEventPayload::ToolCompleted {
                tool_id: "t-bash".to_owned(),
                tool_name: "Bash".to_owned(),
                is_error: false,
                output: Some("test result: ok".to_owned()),
                parent_tool_use_id: None,
            },
        ))
        .await
        .expect("append bash completed");
    let bash_done = e_bash_done.projected_item.expect("bash completed item");
    assert_eq!(bash_done.id, bash_started.id);
    assert_eq!(bash_done.position, 1, "in-place update keeps position");
    assert_eq!(bash_done.status, "completed");
    assert_eq!(bash_done.text, "test result: ok");
    assert_eq!(bash_done.updated_seq, e_bash_done.event.seq);

    // 4. File change (Edit -> FileChange with error), generic Tool (Read), Subagent, Plan, Assistant, Error, Interrupt.
    storage
        .append_events_batch(vec![
            NewThreadEvent::new(
                thread_id.clone(),
                Some(run.id.clone()),
                ThreadEventPayload::ToolStarted {
                    tool_id: "t-edit".to_owned(),
                    tool_name: "Edit".to_owned(),
                    summary: Some("edit lib.rs".to_owned()),
                    input: None,
                    parent_tool_use_id: None,
                },
            ),
            NewThreadEvent::new(
                thread_id.clone(),
                Some(run.id.clone()),
                ThreadEventPayload::ToolCompleted {
                    tool_id: "t-edit".to_owned(),
                    tool_name: "Edit".to_owned(),
                    is_error: true,
                    output: Some("conflict".to_owned()),
                    parent_tool_use_id: None,
                },
            ),
            NewThreadEvent::new(
                thread_id.clone(),
                Some(run.id.clone()),
                ThreadEventPayload::ToolStarted {
                    tool_id: "t-read".to_owned(),
                    tool_name: "Read".to_owned(),
                    summary: Some("read Cargo.toml".to_owned()),
                    input: None,
                    parent_tool_use_id: None,
                },
            ),
            NewThreadEvent::new(
                thread_id.clone(),
                Some(run.id.clone()),
                ThreadEventPayload::SubagentStarted {
                    tool_id: "sub-1".to_owned(),
                    name: Some("scout".to_owned()),
                    prompt: Some("inspect crate".to_owned()),
                    child_thread_id: None,
                    target_agent_id: None,
                    target_model_id: None,
                    isolation: None,
                },
            ),
            NewThreadEvent::new(
                thread_id.clone(),
                Some(run.id.clone()),
                ThreadEventPayload::SubagentCompleted {
                    tool_id: "sub-1".to_owned(),
                    is_error: false,
                    summary: Some("scout done".to_owned()),
                    child_thread_id: None,
                },
            ),
            NewThreadEvent::new(
                thread_id.clone(),
                Some(run.id.clone()),
                ThreadEventPayload::PlanUpdated {
                    steps: vec![PlanStep {
                        id: Some("1".to_owned()),
                        title: "Implement".to_owned(),
                        status: PlanStepStatus::InProgress,
                    }],
                },
            ),
            NewThreadEvent::new(
                thread_id.clone(),
                Some(run.id.clone()),
                ThreadEventPayload::PlanUpdated {
                    steps: vec![PlanStep {
                        id: Some("1".to_owned()),
                        title: "Implement".to_owned(),
                        status: PlanStepStatus::Completed,
                    }],
                },
            ),
            NewThreadEvent::new(
                thread_id.clone(),
                Some(run.id.clone()),
                ThreadEventPayload::MessageAssistant {
                    text: "All done".to_owned(),
                    parent_tool_use_id: Some("sub-1".to_owned()),
                },
            )
            .with_attribution(ItemAttribution {
                agent_id: Some("claude".to_owned()),
                instance_id: Some("inst-claude".to_owned()),
                agent_session_id: Some(session_id.clone()),
            }),
            NewThreadEvent::new(
                thread_id.clone(),
                Some(run.id.clone()),
                ThreadEventPayload::RunFailed {
                    error_code: Some(ErrorCode::AgentUnavailable),
                    message: "crash".to_owned(),
                },
            ),
            NewThreadEvent::new(
                thread_id.clone(),
                Some(run.id.clone()),
                ThreadEventPayload::RunInterrupted {
                    reason: Some("user-cancel".to_owned()),
                },
            ),
        ])
        .await
        .expect("append batch");

    let items = storage
        .list_thread_items(thread_id.clone())
        .await
        .expect("list items");
    let kinds: Vec<ThreadItemKind> = items.iter().map(|i| i.kind).collect();
    assert_eq!(
        kinds,
        vec![
            ThreadItemKind::UserMessage,
            ThreadItemKind::Command,
            ThreadItemKind::FileChange,
            ThreadItemKind::Tool,
            ThreadItemKind::Subagent,
            ThreadItemKind::Plan,
            ThreadItemKind::AssistantMessage,
            ThreadItemKind::Error,
            ThreadItemKind::Interrupt,
        ]
    );
    assert_eq!(items[2].status, "error");
    assert_eq!(items[4].id, subagent_item_id(&thread_id, "sub-1"));
    assert_eq!(items[4].status, "completed");
    assert_eq!(items[4].text, "scout done");
    assert_eq!(items[5].id, plan_item_id(&thread_id, Some(&run.id)));
    assert_eq!(items[5].status, "completed");
    assert_eq!(items[6].parent_tool_use_id.as_deref(), Some("sub-1"));

    // 5. Verify `thread_events.kind` column matches canonical kebab-case tags directly in SQLite.
    let ro = open_read_only(&db_path).expect("ro check");
    let first_kind: String = ro
        .query_row(
            "SELECT kind FROM thread_events WHERE seq = ?1",
            [e_bash_start.event.seq as i64],
            |row| row.get(0),
        )
        .expect("read event kind");
    assert_eq!(first_kind, "tool-started");
    drop(ro);

    // 6. Verify atomic batch rollback: if the second event fails FK check, neither event nor item persists.
    let latest_before_bad_batch = storage
        .latest_seq(thread_id.clone())
        .await
        .expect("latest seq before");
    let items_before_bad_batch = storage
        .list_thread_items(thread_id.clone())
        .await
        .expect("items before")
        .len();
    let bad_err = storage
        .append_events_batch(vec![
            NewThreadEvent::new(
                thread_id.clone(),
                None,
                ThreadEventPayload::MessageUser {
                    text: "must roll back".to_owned(),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                },
            ),
            NewThreadEvent::new(
                ThreadId("th_does_not_exist".to_owned()),
                None,
                ThreadEventPayload::MessageUser {
                    text: "fk failure".to_owned(),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                },
            ),
        ])
        .await
        .expect_err("batch with bad FK must fail");
    assert!(matches!(bad_err, StorageError::ForeignKeyViolation(_)));
    assert_eq!(
        storage
            .latest_seq(thread_id.clone())
            .await
            .expect("latest seq unchanged"),
        latest_before_bad_batch
    );
    assert_eq!(
        storage
            .list_thread_items(thread_id.clone())
            .await
            .expect("items unchanged")
            .len(),
        items_before_bad_batch
    );

    // 7. Unknown event payload is rejected on append.
    let unknown_err = storage
        .append_event(NewThreadEvent::new(
            thread_id,
            None,
            ThreadEventPayload::Unknown,
        ))
        .await
        .expect_err("must reject Unknown payload");
    assert!(matches!(unknown_err, StorageError::InvalidInput(_)));

    storage.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn foreign_keys_check_constraints_and_partial_unique_worktree_index() {
    let temp = TempDir::new().expect("tempdir");
    let db_path = temp.path().join("constraints.db");
    let storage = StorageHandle::open(&db_path).expect("open db");

    // 1. Foreign key rejection across core tables.
    let bad_thread = storage
        .create_thread(NewThread {
            id: None,
            project_id: ProjectId("proj_missing".to_owned()),
            parent_thread_id: None,
            worktree_id: None,
            title: "Orphan".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect_err("FK violation on threads.project_id");
    assert!(matches!(bad_thread, StorageError::ForeignKeyViolation(_)));

    let (project_id, thread_id, _session_id) = setup_project_and_thread(&storage, "fk").await;

    // Duplicate project root_path triggers Conflict.
    let dup_proj = storage
        .create_project(NewProject {
            id: None,
            root_path: "/workspace/project-fk".to_owned(),
            name: "Duplicate".to_owned(),
            created_at: None,
        })
        .await
        .expect_err("unique root_path");
    assert!(matches!(
        dup_proj,
        StorageError::Conflict {
            entity: "project",
            ..
        }
    ));

    // Deleting a project referenced by threads fails with FK violation.
    let del_proj_err = storage
        .delete_project(project_id.clone())
        .await
        .expect_err("project referenced by thread");
    assert!(matches!(del_proj_err, StorageError::ForeignKeyViolation(_)));

    // Pending request referencing non-existent run fails with FK violation.
    let bad_req = storage
        .create_pending_request(
            NewPendingRequest::approval(
                thread_id.clone(),
                RunId("run_missing".to_owned()),
                None,
                &ApprovalPayload {
                    tool_name: "bash".to_owned(),
                    summary: None,
                    command: Some("ls".to_owned()),
                    input: None,
                    risk_level: None,
                    allows_session_grant: false,
                },
            )
            .expect("build approval"),
        )
        .await
        .expect_err("FK violation on pending_requests.run_id");
    assert!(matches!(bad_req, StorageError::ForeignKeyViolation(_)));

    // 2. Partial unique index on active worktrees(project_id, path) WHERE status <> 'deleted'.
    let wt1 = storage
        .create_worktree(NewWorktree {
            id: None,
            project_id: project_id.clone(),
            thread_id: Some(thread_id.clone()),
            path: "/workspace/project-fk-wt1".to_owned(),
            branch: Some("feat/a".to_owned()),
            cwd: Some("/workspace/project-fk-wt1".to_owned()),
            external: false,
            created_at: None,
        })
        .await
        .expect("create active worktree 1");
    assert_eq!(wt1.status, WorktreeStatus::Active);

    let dup_wt = storage
        .create_worktree(NewWorktree {
            id: None,
            project_id: project_id.clone(),
            thread_id: None,
            path: "/workspace/project-fk-wt1".to_owned(),
            branch: Some("feat/b".to_owned()),
            cwd: None,
            external: false,
            created_at: None,
        })
        .await
        .expect_err("duplicate active (project_id, path) must conflict");
    assert!(matches!(
        dup_wt,
        StorageError::Conflict {
            entity: "worktree",
            ..
        }
    ));

    // Marking wt1 deleted frees the path slot in the partial unique index.
    let wt1_deleted = storage
        .mark_worktree_deleted(wt1.id.clone())
        .await
        .expect("mark worktree deleted");
    assert_eq!(wt1_deleted.status, WorktreeStatus::Deleted);
    assert!(wt1_deleted.removed_at.is_some());

    let wt2 = storage
        .create_worktree(NewWorktree {
            id: None,
            project_id: project_id.clone(),
            thread_id: None,
            path: "/workspace/project-fk-wt1".to_owned(),
            branch: Some("feat/c".to_owned()),
            cwd: None,
            external: true,
            created_at: None,
        })
        .await
        .expect("recreating deleted worktree path must succeed");
    assert_eq!(wt2.status, WorktreeStatus::Active);
    assert!(wt2.external);

    // 3. `worktrees.thread_id REFERENCES threads(id) ON DELETE SET NULL`.
    let disposable_thread = storage
        .create_thread(NewThread {
            id: None,
            project_id: project_id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "Disposable".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::Auto,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create disposable thread");
    let wt_linked = storage
        .set_worktree_origin_thread(wt2.id.clone(), Some(disposable_thread.id.clone()))
        .await
        .expect("link worktree origin thread");
    assert_eq!(wt_linked.thread_id, Some(disposable_thread.id.clone()));

    assert!(
        storage
            .delete_thread(disposable_thread.id.clone())
            .await
            .expect("delete disposable thread")
    );
    let wt_after_del = storage
        .get_worktree(wt2.id.clone())
        .await
        .expect("fetch worktree")
        .expect("worktree remains");
    assert_eq!(
        wt_after_del.thread_id, None,
        "ON DELETE SET NULL must clear worktrees.thread_id"
    );

    // 4. Verify SQL CHECK constraints directly reject invalid enum strings.
    storage.shutdown().await.expect("shutdown");
    let raw = Connection::open(&db_path).expect("raw open");
    raw.pragma_update(None, "foreign_keys", "ON")
        .expect("enable fk");
    assert!(
        raw.execute(
            "INSERT INTO runs (id, thread_id, agent_session_id, status, started_at)
             VALUES ('r_bad', ?1, 's1', 'bogus-status', '2026-11-30T00:00:00Z')",
            [thread_id.0.as_str()],
        )
        .is_err(),
        "runs.status CHECK constraint must reject invalid status"
    );
    assert!(
        raw.execute(
            "INSERT INTO thread_items (
                id, thread_id, position, kind, status, text, payload_json, updated_seq
             ) VALUES ('i_bad', ?1, 0, 'invalid_kind', 'ok', 'x', '{}', 1)",
            [thread_id.0.as_str()],
        )
        .is_err(),
        "thread_items.kind CHECK constraint must reject invalid kind"
    );
}

#[tokio::test]
async fn idempotent_command_receipts_replay_and_conflict_detection() {
    let temp = TempDir::new().expect("tempdir");
    let db_path = temp.path().join("receipts.db");
    let storage = StorageHandle::open(&db_path).expect("open db");

    // Key-order independent fingerprinting.
    let fp1 = compute_request_fingerprint(
        "thread.create",
        &json!({"projectId": "p1", "nested": {"b": 2, "a": 1}, "text": "hello"}),
    );
    let fp1_reordered = compute_request_fingerprint(
        "thread.create",
        &json!({"text": "hello", "nested": {"a": 1, "b": 2}, "projectId": "p1"}),
    );
    let fp_different_params = compute_request_fingerprint(
        "thread.create",
        &json!({"projectId": "p1", "nested": {"a": 1, "b": 2}, "text": "different"}),
    );
    let fp_different_method = compute_request_fingerprint(
        "run.start",
        &json!({"projectId": "p1", "nested": {"a": 1, "b": 2}, "text": "hello"}),
    );
    assert_eq!(fp1, fp1_reordered);
    assert_ne!(fp1, fp_different_params);
    assert_ne!(fp1, fp_different_method);

    let cmd1 = CommandId("11111111-1111-4111-8111-111111111111".to_owned());
    assert_eq!(
        storage
            .check_command_receipt(cmd1.clone(), Some(fp1.clone()))
            .await
            .expect("check unseen"),
        ReceiptLookup::Missing
    );

    let original_payload = json!({"threadId": "th_1", "runId": "run_1"});
    let recorded = storage
        .record_command_receipt(cmd1.clone(), Some(fp1.clone()), original_payload.clone())
        .await
        .expect("record first");
    let original_receipt = match recorded {
        ReceiptOutcome::Recorded(r) => r,
        ReceiptOutcome::Replayed(_) => panic!("first insert must be Recorded"),
    };
    assert_eq!(original_receipt.result, original_payload);

    // Direct lookup unwraps cleanly without leaking any internal wrapper fields.
    let fetched = storage
        .get_command_receipt(cmd1.clone())
        .await
        .expect("get receipt")
        .expect("receipt exists");
    assert_eq!(fetched, original_receipt);

    // Retry with same fingerprint (even with newly generated result payload) replays original.
    assert_eq!(
        storage
            .check_command_receipt(cmd1.clone(), Some(fp1_reordered.clone()))
            .await
            .expect("check replay"),
        ReceiptLookup::Replayed(original_receipt.clone())
    );
    let replayed = storage
        .record_command_receipt(
            cmd1.clone(),
            Some(fp1_reordered),
            json!({"threadId": "th_2_unused", "runId": "run_2_unused"}),
        )
        .await
        .expect("record replay");
    assert_eq!(replayed, ReceiptOutcome::Replayed(original_receipt.clone()));

    // Reuse with different params or method MUST return CommandIdConflict.
    let check_conflict = storage
        .check_command_receipt(cmd1.clone(), Some(fp_different_params.clone()))
        .await
        .expect_err("check conflict");
    assert!(matches!(
        check_conflict,
        StorageError::CommandIdConflict { .. }
    ));
    assert_eq!(check_conflict.to_error_code(), ErrorCode::CommandIdConflict);

    let record_conflict = storage
        .record_command_receipt(
            cmd1.clone(),
            Some(fp_different_method),
            json!({"runId": "run_3"}),
        )
        .await
        .expect_err("record conflict");
    assert!(matches!(
        record_conflict,
        StorageError::CommandIdConflict { .. }
    ));

    // Non-fingerprinted receipt deduplicates by result equality and rejects diverging payloads.
    let cmd2 = CommandId("22222222-2222-4222-8222-222222222222".to_owned());
    let r2 = storage
        .record_command_receipt(cmd2.clone(), None, json!({"status": "ok", "n": 1}))
        .await
        .expect("record raw receipt");
    assert!(matches!(r2, ReceiptOutcome::Recorded(_)));

    let r2_replay = storage
        .record_command_receipt(cmd2.clone(), None, json!({"n": 1, "status": "ok"}))
        .await
        .expect("replay identical raw json");
    assert_eq!(r2_replay, ReceiptOutcome::Replayed(r2.into_receipt()));

    let r2_conflict = storage
        .record_command_receipt(cmd2.clone(), None, json!({"status": "ok", "n": 2}))
        .await
        .expect_err("conflicting raw json must error");
    assert!(matches!(
        r2_conflict,
        StorageError::CommandIdConflict { .. }
    ));

    assert!(
        storage
            .delete_command_receipt(cmd2)
            .await
            .expect("delete receipt")
    );
    storage.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn pure_seq_pagination_and_read_seq_unread_watermarks() {
    let temp = TempDir::new().expect("tempdir");
    let db_path = temp.path().join("pagination.db");
    let storage = StorageHandle::open(&db_path).expect("open db");

    let (_p1, th_a, _s1) = setup_project_and_thread(&storage, "a").await;
    let (_p2, th_b, _s2) = setup_project_and_thread(&storage, "b").await;

    // Interleave events across two threads so th_a has non-contiguous seqs.
    let mut seqs_a = Vec::new();
    for i in 0..6 {
        let ev_a = storage
            .append_event(NewThreadEvent::new(
                th_a.clone(),
                None,
                ThreadEventPayload::MessageUser {
                    text: format!("a-{i}"),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                },
            ))
            .await
            .expect("append a");
        seqs_a.push(ev_a.seq);

        let _ev_b = storage
            .append_event(NewThreadEvent::new(
                th_b.clone(),
                None,
                ThreadEventPayload::MessageUser {
                    text: format!("b-{i}"),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                },
            ))
            .await
            .expect("append b");
    }
    assert_eq!(seqs_a, vec![1, 3, 5, 7, 9, 11]);

    // 1. Initial tail (latest 2 events in ascending seq order).
    let tail = storage
        .history_events(th_a.clone(), None, Some(2))
        .await
        .expect("initial tail");
    assert_eq!(
        tail.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![9, 11]
    );
    assert_eq!(tail.latest_seq, 11);
    assert!(tail.has_more);

    // 2. Backward history scroll (`before_seq`).
    let hist_1 = storage
        .history_events(th_a.clone(), Some(9), Some(2))
        .await
        .expect("history page 1");
    assert_eq!(
        hist_1.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![5, 7]
    );
    assert_eq!(hist_1.latest_seq, 11);
    assert!(hist_1.has_more);

    let hist_2 = storage
        .history_events(th_a.clone(), Some(5), Some(2))
        .await
        .expect("history page 2");
    assert_eq!(
        hist_2.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![1, 3]
    );
    assert_eq!(hist_2.latest_seq, 11);
    assert!(!hist_2.has_more);

    // 3. Forward catchUp (`after_seq`).
    let catch_1 = storage
        .catch_up_events(th_a.clone(), 3, Some(2))
        .await
        .expect("catchUp page 1");
    assert_eq!(
        catch_1.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![5, 7]
    );
    assert_eq!(catch_1.latest_seq, 11);
    assert!(catch_1.has_more);

    let catch_2 = storage
        .catch_up_events(th_a.clone(), 7, Some(2))
        .await
        .expect("catchUp page 2");
    assert_eq!(
        catch_2.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![9, 11]
    );
    assert_eq!(catch_2.latest_seq, 11);
    assert!(!catch_2.has_more);

    // 4. Bounded window (`after_seq < seq < before_seq`).
    let window = storage
        .query_events(ThreadEventsQuery {
            thread_id: th_a.clone(),
            after_seq: Some(3),
            before_seq: Some(9),
            limit: Some(10),
        })
        .await
        .expect("bounded window");
    assert_eq!(
        window.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![5, 7]
    );
    assert!(!window.has_more);

    // Nonexistent thread returns NotFound.
    let missing_err = storage
        .history_events(ThreadId("th_unknown".to_owned()), None, Some(10))
        .await
        .expect_err("missing thread");
    assert!(matches!(
        missing_err,
        StorageError::NotFound {
            entity: "thread",
            ..
        }
    ));

    // 5. `read_seq` watermark & unread calculation.
    let rec0 = storage
        .get_thread(th_a.clone())
        .await
        .expect("get th_a")
        .expect("exists");
    assert_eq!(rec0.read_seq, 0);
    assert_eq!(rec0.latest_seq, 11);
    assert!(rec0.is_unread());
    assert_eq!(
        storage
            .unread_event_count(th_a.clone())
            .await
            .expect("unread count"),
        6
    );

    // Partial read up to seq 5 -> 3 unread events left (7, 9, 11).
    let rec1 = storage
        .mark_thread_read(th_a.clone(), 5)
        .await
        .expect("mark read 5");
    assert_eq!(rec1.read_seq, 5);
    assert!(rec1.read_at.is_some());
    assert!(rec1.is_unread());
    assert_eq!(
        storage
            .unread_event_count(th_a.clone())
            .await
            .expect("unread count"),
        3
    );

    // Monotonic advance ignores stale smaller seq.
    let rec_stale = storage
        .advance_thread_read_seq(th_a.clone(), 3)
        .await
        .expect("advance stale");
    assert_eq!(rec_stale.read_seq, 5);

    // Setting read_seq above latest_seq clamps cleanly to latest_seq so future events still mark unread.
    let rec_all = storage
        .mark_thread_read(th_a.clone(), 99_999)
        .await
        .expect("mark read clamped");
    assert_eq!(rec_all.read_seq, 11);
    assert!(!rec_all.is_unread());
    assert_eq!(
        storage
            .unread_event_count(th_a.clone())
            .await
            .expect("unread 0"),
        0
    );

    let next_ev = storage
        .append_event(NewThreadEvent::new(
            th_a.clone(),
            None,
            ThreadEventPayload::MessageAssistant {
                text: "new arrival".to_owned(),
                parent_tool_use_id: None,
            },
        ))
        .await
        .expect("append new arrival");
    let rec_new = storage
        .get_thread(th_a.clone())
        .await
        .expect("get after new")
        .expect("exists");
    assert_eq!(rec_new.latest_seq, next_ev.seq);
    assert!(rec_new.is_unread());
    assert_eq!(
        storage
            .unread_event_count(th_a.clone())
            .await
            .expect("unread 1"),
        1
    );

    // Explicit reset to 0 marks entire thread unread again.
    let rec_unread = storage
        .mark_thread_read(th_a.clone(), 0)
        .await
        .expect("reset unread");
    assert_eq!(rec_unread.read_seq, 0);
    assert!(rec_unread.is_unread());
    assert_eq!(
        storage
            .unread_event_count(th_a.clone())
            .await
            .expect("unread 7"),
        7
    );

    storage.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn startup_crash_recovery_single_transaction_full_assertions() {
    let temp = TempDir::new().expect("tempdir");
    let db_path = temp.path().join("recovery.db");
    let storage = StorageHandle::open(&db_path).expect("open db");

    // Thread 1: running + active session (with native_session_id) + pending approval.
    let (_p1, th1, sess1) = setup_project_and_thread(&storage, "rec-1").await;
    let run1 = storage
        .create_run(NewRun {
            id: None,
            thread_id: th1.clone(),
            agent_session_id: sess1.clone(),
            status: RunStatus::Running,
            started_at: None,
        })
        .await
        .expect("run1");
    let req1 = storage
        .create_pending_request(
            NewPendingRequest::approval(
                th1.clone(),
                run1.id.clone(),
                Some("agent-req-1".to_owned()),
                &ApprovalPayload {
                    tool_name: "Bash".to_owned(),
                    summary: Some("rm -rf build".to_owned()),
                    command: Some("rm -rf build".to_owned()),
                    input: None,
                    risk_level: Some("high".to_owned()),
                    allows_session_grant: true,
                },
            )
            .expect("req1 input"),
        )
        .await
        .expect("req1");

    // Thread 2: waiting-input + active session + pending question.
    let (_p2, th2, sess2) = setup_project_and_thread(&storage, "rec-2").await;
    let run2 = storage
        .create_run(NewRun {
            id: None,
            thread_id: th2.clone(),
            agent_session_id: sess2.clone(),
            status: RunStatus::WaitingInput,
            started_at: None,
        })
        .await
        .expect("run2");
    let req2 = storage
        .create_pending_request(
            NewPendingRequest::question(
                th2.clone(),
                run2.id.clone(),
                Some("agent-req-2".to_owned()),
                &[QuestionItem {
                    id: "q1".to_owned(),
                    header: Some("Target".to_owned()),
                    question: "Which target?".to_owned(),
                    multi_select: false,
                    options: vec![QuestionOption {
                        label: "debug".to_owned(),
                        description: None,
                    }],
                }],
            )
            .expect("req2 input"),
        )
        .await
        .expect("req2");

    // Thread 3: queued + parked session (must stay parked).
    let (_p3, th3, sess3) = setup_project_and_thread(&storage, "rec-3").await;
    storage
        .update_agent_session_status(sess3.clone(), AgentSessionStatus::Parked)
        .await
        .expect("park sess3");
    let run3 = storage
        .create_run(NewRun {
            id: None,
            thread_id: th3.clone(),
            agent_session_id: sess3.clone(),
            status: RunStatus::Queued,
            started_at: None,
        })
        .await
        .expect("run3");

    // Thread 4: waiting-approval + already-resolved request (must stay resolved!).
    let (_p4, th4, sess4) = setup_project_and_thread(&storage, "rec-4").await;
    let run4 = storage
        .create_run(NewRun {
            id: None,
            thread_id: th4.clone(),
            agent_session_id: sess4.clone(),
            status: RunStatus::WaitingApproval,
            started_at: None,
        })
        .await
        .expect("run4");
    let req4 = storage
        .create_pending_request(
            NewPendingRequest::approval(
                th4.clone(),
                run4.id.clone(),
                None,
                &ApprovalPayload {
                    tool_name: "Read".to_owned(),
                    summary: None,
                    command: None,
                    input: None,
                    risk_level: None,
                    allows_session_grant: false,
                },
            )
            .expect("req4 input"),
        )
        .await
        .expect("req4");
    let resolved_res = storage
        .resolve_pending_request(req4.id.clone(), json!({"decision": "allow-once"}))
        .await
        .expect("resolve req4");
    assert_eq!(resolved_res.state, RequestActionState::Applied);

    // Thread 5: completed run + stopped session (must remain completely untouched).
    let (_p5, th5, sess5) = setup_project_and_thread(&storage, "rec-5").await;
    storage
        .update_agent_session_status(sess5.clone(), AgentSessionStatus::Stopped)
        .await
        .expect("stop sess5");
    let run5 = storage
        .create_run(NewRun {
            id: None,
            thread_id: th5.clone(),
            agent_session_id: sess5.clone(),
            status: RunStatus::Completed,
            started_at: None,
        })
        .await
        .expect("run5");

    // Execute startup crash recovery.
    let report = storage.recover().await.expect("run crash recovery");
    assert!(!report.is_clean());
    assert_eq!(
        report.orphaned_requests,
        vec![req1.id.clone(), req2.id.clone()]
    );
    assert_eq!(
        report.interrupted_runs,
        vec![
            run1.id.clone(),
            run2.id.clone(),
            run3.id.clone(),
            run4.id.clone()
        ]
    );
    assert_eq!(
        report.affected_threads,
        vec![th1.clone(), th2.clone(), th3.clone(), th4.clone()]
    );
    // Active sessions were sess1, sess2, sess4 (sess3 was parked, sess5 was stopped).
    assert_eq!(
        report.orphaned_sessions,
        vec![sess1.clone(), sess2.clone(), sess4.clone()]
    );
    // 4 run-interrupted events + 4 host.restarted notices = 8 appended events.
    assert_eq!(report.appended_event_seqs.len(), 8);

    // Verify pending requests state transitions.
    for req_id in [&req1.id, &req2.id] {
        let rec = storage
            .get_pending_request(req_id.clone())
            .await
            .expect("get req")
            .expect("exists");
        assert_eq!(rec.status, PendingRequestStatus::Orphaned);
        assert!(rec.resolved_at.is_some());

        // Attempting to resolve an orphaned request returns Expired.
        let outcome = storage
            .resolve_pending_request(req_id.clone(), json!({"decision": "allow-once"}))
            .await
            .expect("resolve orphaned");
        assert_eq!(outcome.state, RequestActionState::Expired);
    }
    let req4_after = storage
        .get_pending_request(req4.id.clone())
        .await
        .expect("get req4")
        .expect("exists");
    assert_eq!(req4_after.status, PendingRequestStatus::Resolved);
    assert_eq!(
        req4_after.resolution,
        Some(json!({"decision": "allow-once"}))
    );
    assert_eq!(storage.count_pending_requests().await.expect("count 0"), 0);
    assert_eq!(storage.count_active_runs().await.expect("active runs 0"), 0);

    // Verify affected threads have Interrupted status, no pending_kind, recovery events, and interrupt item.
    for (tid, rid) in [
        (&th1, &run1.id),
        (&th2, &run2.id),
        (&th3, &run3.id),
        (&th4, &run4.id),
    ] {
        let run_after = storage
            .get_run(rid.clone())
            .await
            .expect("get run")
            .expect("exists");
        assert_eq!(run_after.status, RunStatus::Interrupted);
        assert!(run_after.completed_at.is_some());

        let thread_after = storage
            .get_thread(tid.clone())
            .await
            .expect("get thread")
            .expect("exists");
        assert_eq!(thread_after.status, ThreadStatus::Interrupted);
        assert_eq!(thread_after.pending_kind, None);

        let page = storage
            .catch_up_events(tid.clone(), 0, Some(20))
            .await
            .expect("recovery events");
        assert_eq!(page.events.len(), 2);
        assert_eq!(
            page.events[0].payload,
            ThreadEventPayload::RunInterrupted {
                reason: Some(HOST_RESTART_REASON.to_owned()),
            }
        );
        assert_eq!(page.events[0].run_id, Some(rid.clone()));
        assert!(matches!(
            &page.events[1].payload,
            ThreadEventPayload::Notice {
                key: Some(k),
                level: Some(NoticeLevel::Warning),
                ..
            } if k == HOST_RESTARTED_NOTICE_KEY
        ));

        let items = storage
            .list_thread_items(tid.clone())
            .await
            .expect("recovery items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ThreadItemKind::Interrupt);
        assert_eq!(items[0].text, HOST_RESTART_REASON);
    }

    // Verify unaffected Thread 5 stays Completed with zero recovery events.
    let run5_after = storage
        .get_run(run5.id.clone())
        .await
        .expect("get run5")
        .expect("exists");
    assert_eq!(run5_after.status, RunStatus::Completed);
    let th5_after = storage
        .get_thread(th5.clone())
        .await
        .expect("get th5")
        .expect("exists");
    assert_eq!(th5_after.status, ThreadStatus::Completed);
    assert!(
        storage
            .catch_up_events(th5.clone(), 0, Some(20))
            .await
            .expect("th5 events")
            .events
            .is_empty()
    );

    // Verify orphaned sessions preserve `native_session_id` and remain resumable!
    let s1_after = storage
        .get_agent_session(sess1.clone())
        .await
        .expect("get s1")
        .expect("exists");
    assert_eq!(s1_after.status, AgentSessionStatus::Orphaned);
    assert_eq!(s1_after.native_session_id.as_deref(), Some("native-rec-1"));
    assert!(s1_after.stopped_at.is_none());

    let resumable = storage
        .find_resumable_agent_session(
            th1.clone(),
            "claude".to_owned(),
            Some("inst-claude".to_owned()),
        )
        .await
        .expect("find resumable")
        .expect("orphaned session must stay resumable");
    assert_eq!(resumable.id, sess1);
    assert_eq!(resumable.native_session_id.as_deref(), Some("native-rec-1"));

    assert_eq!(
        storage
            .get_agent_session(sess3)
            .await
            .expect("get s3")
            .expect("exists")
            .status,
        AgentSessionStatus::Parked
    );
    assert_eq!(
        storage
            .get_agent_session(sess5)
            .await
            .expect("get s5")
            .expect("exists")
            .status,
        AgentSessionStatus::Stopped
    );

    // Second recovery pass must be a complete idempotent no-op.
    let second_report = storage.recover().await.expect("second recovery");
    assert!(second_report.is_clean());
    assert!(second_report.appended_event_seqs.is_empty());

    storage.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn full_crud_coverage_projects_threads_handoffs_requests_and_checkpoints() {
    let temp = TempDir::new().expect("tempdir");
    let db_path = temp.path().join("crud.db");
    let storage = StorageHandle::open(&db_path).expect("open db");

    // 1. Projects pagination, rename, archive.
    let p1 = storage
        .create_project(NewProject {
            id: None,
            root_path: "/repo/one".to_owned(),
            name: "One".to_owned(),
            created_at: Some("2026-11-30T01:00:00.000Z".to_owned()),
        })
        .await
        .expect("p1");
    let p2 = storage
        .create_project(NewProject {
            id: None,
            root_path: "/repo/two".to_owned(),
            name: "Two".to_owned(),
            created_at: Some("2026-11-30T02:00:00.000Z".to_owned()),
        })
        .await
        .expect("p2");
    let p3 = storage
        .create_project(NewProject {
            id: None,
            root_path: "/repo/three".to_owned(),
            name: "Three".to_owned(),
            created_at: Some("2026-11-30T03:00:00.000Z".to_owned()),
        })
        .await
        .expect("p3");

    let renamed = storage
        .update_project_name(p2.id.clone(), "Two Renamed".to_owned())
        .await
        .expect("rename p2");
    assert_eq!(renamed.name, "Two Renamed");
    assert_eq!(
        storage
            .get_project_by_root_path("/repo/two".to_owned())
            .await
            .expect("by path")
            .expect("found")
            .name,
        "Two Renamed"
    );

    let archived_p1 = storage
        .archive_project(p1.id.clone(), true)
        .await
        .expect("archive p1");
    assert!(archived_p1.archived_at.is_some());

    let page1 = storage
        .list_projects(ProjectListQuery {
            include_archived: false,
            cursor: None,
            limit: Some(1),
        })
        .await
        .expect("proj page 1");
    assert_eq!(page1.projects.len(), 1);
    assert_eq!(page1.projects[0].id, p3.id);
    assert!(page1.next_cursor.is_some());

    let page2 = storage
        .list_projects(ProjectListQuery {
            include_archived: false,
            cursor: page1.next_cursor,
            limit: Some(5),
        })
        .await
        .expect("proj page 2");
    assert_eq!(page2.projects.len(), 1);
    assert_eq!(page2.projects[0].id, p2.id);
    assert!(page2.next_cursor.is_none());

    // 2. Threads pinned ordering, keyset pagination, parent/child & worktree counts.
    let wt = storage
        .create_worktree(NewWorktree {
            id: None,
            project_id: p3.id.clone(),
            thread_id: None,
            path: "/repo/three-wt".to_owned(),
            branch: Some("feat/wt".to_owned()),
            cwd: Some("/repo/three-wt".to_owned()),
            external: false,
            created_at: None,
        })
        .await
        .expect("create wt");

    let t_unpinned_old = storage
        .create_thread(NewThread {
            id: None,
            project_id: p3.id.clone(),
            parent_thread_id: None,
            worktree_id: Some(wt.id.clone()),
            title: "Old Unpinned".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: Some("2026-11-30T01:00:00.000Z".to_owned()),
        })
        .await
        .expect("t_unpinned_old");

    let t_pinned = storage
        .create_thread(NewThread {
            id: None,
            project_id: p3.id.clone(),
            parent_thread_id: Some(t_unpinned_old.id.clone()),
            worktree_id: Some(wt.id.clone()),
            title: "Pinned Child".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: true,
            pinned: true,
            created_at: Some("2026-11-30T00:30:00.000Z".to_owned()),
        })
        .await
        .expect("t_pinned");

    let t_unpinned_new = storage
        .create_thread(NewThread {
            id: None,
            project_id: p3.id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "New Unpinned".to_owned(),
            default_agent_id: "acp".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::Auto,
            plan_mode: false,
            pinned: false,
            created_at: Some("2026-11-30T05:00:00.000Z".to_owned()),
        })
        .await
        .expect("t_unpinned_new");

    assert_eq!(
        storage
            .count_threads_using_worktree(wt.id.clone())
            .await
            .expect("count wt threads"),
        2
    );
    assert_eq!(
        storage
            .list_child_threads(t_unpinned_old.id.clone())
            .await
            .expect("child threads")
            .len(),
        1
    );

    let tp1 = storage
        .list_threads(ThreadListQuery {
            host_id: HostId("host-abc".to_owned()),
            project_id: Some(p3.id.clone()),
            include_archived: false,
            cursor: None,
            limit: Some(2),
        })
        .await
        .expect("thread page 1");
    assert_eq!(
        tp1.threads.iter().map(|t| &t.id).collect::<Vec<_>>(),
        vec![&t_pinned.id, &t_unpinned_new.id]
    );
    assert_eq!(tp1.threads[0].host_id, HostId("host-abc".to_owned()));
    assert!(tp1.next_cursor.is_some());

    let tp2 = storage
        .list_threads(ThreadListQuery {
            host_id: HostId("host-abc".to_owned()),
            project_id: Some(p3.id.clone()),
            include_archived: false,
            cursor: tp1.next_cursor,
            limit: Some(2),
        })
        .await
        .expect("thread page 2");
    assert_eq!(
        tp2.threads.iter().map(|t| &t.id).collect::<Vec<_>>(),
        vec![&t_unpinned_old.id]
    );
    assert!(tp2.next_cursor.is_none());

    // Archive thread excludes it by default.
    storage
        .update_thread(
            t_unpinned_old.id.clone(),
            ThreadPatch {
                archived: Some(true),
                ..ThreadPatch::default()
            },
        )
        .await
        .expect("archive thread");
    let non_archived = storage
        .list_threads(ThreadListQuery {
            project_id: Some(p3.id.clone()),
            ..ThreadListQuery::default()
        })
        .await
        .expect("non-archived list");
    assert_eq!(non_archived.threads.len(), 2);

    // 3. Sessions, handoffs, runs, requests (view conversion + idempotent resolution), and checkpoints.
    let sess = storage
        .create_agent_session(NewAgentSession {
            id: None,
            thread_id: t_pinned.id.clone(),
            agent_id: "claude".to_owned(),
            instance_id: Some("inst-1".to_owned()),
            native_session_id: None,
            cwd: "/repo/three-wt".to_owned(),
            status: AgentSessionStatus::Active,
            created_at: None,
        })
        .await
        .expect("create sess");
    let sess = storage
        .update_agent_session_native_id(sess.id.clone(), "native-42".to_owned())
        .await
        .expect("set native id");
    assert_eq!(sess.native_session_id.as_deref(), Some("native-42"));

    let run = storage
        .create_run(NewRun {
            id: None,
            thread_id: t_pinned.id.clone(),
            agent_session_id: sess.id.clone(),
            status: RunStatus::WaitingApproval,
            started_at: None,
        })
        .await
        .expect("create run");
    assert_eq!(
        storage
            .get_active_run_for_thread(t_pinned.id.clone())
            .await
            .expect("active run")
            .expect("exists")
            .id,
        run.id
    );

    let req = storage
        .create_pending_request(
            NewPendingRequest::approval(
                t_pinned.id.clone(),
                run.id.clone(),
                Some("toolu_1".to_owned()),
                &ApprovalPayload {
                    tool_name: "Bash".to_owned(),
                    summary: Some("echo hi".to_owned()),
                    command: Some("echo hi".to_owned()),
                    input: Some(json!({"cmd": "echo hi"})),
                    risk_level: Some("low".to_owned()),
                    allows_session_grant: true,
                },
            )
            .expect("build approval"),
        )
        .await
        .expect("create req");
    let view = req.to_view().expect("convert to PendingRequestView");
    assert_eq!(view.kind, PendingRequestKind::Approval);
    assert_eq!(
        view.approval.as_ref().map(|a| a.tool_name.as_str()),
        Some("Bash")
    );
    let summary_waiting = storage
        .get_thread_summary(t_pinned.id.clone(), HostId("local".to_owned()))
        .await
        .expect("thread summary")
        .expect("exists");
    assert_eq!(summary_waiting.status, ThreadStatus::WaitingApproval);
    assert_eq!(
        summary_waiting.pending_kind,
        Some(PendingRequestKind::Approval)
    );

    let res1 = storage
        .resolve_pending_request(req.id.clone(), json!({"decision": "allow-for-session"}))
        .await
        .expect("first resolve");
    assert_eq!(res1.state, RequestActionState::Applied);
    let res2 = storage
        .resolve_pending_request(req.id.clone(), json!({"decision": "deny"}))
        .await
        .expect("second resolve");
    assert_eq!(res2.state, RequestActionState::AlreadyHandled);

    // Handoff lifecycle.
    let hoff = storage
        .create_thread_handoff(NewThreadHandoff {
            id: None,
            thread_id: t_pinned.id.clone(),
            strategy: HandoffStrategy::Switch,
            from_instance_ids: vec!["inst-1".to_owned()],
            to_instance_id: Some("inst-2".to_owned()),
            covered_from: Some(0),
            covered_to: Some(5),
            selected_item_ids: vec!["item_1".to_owned()],
            omitted_count: 1,
            text: "Handoff summary".to_owned(),
            delivery: HandoffDelivery::Pending,
            target_run_id: None,
            created_at: None,
        })
        .await
        .expect("create handoff");
    assert_eq!(
        storage
            .list_thread_handoffs(t_pinned.id.clone(), Some(HandoffDelivery::Pending))
            .await
            .expect("list pending handoffs")
            .len(),
        1
    );
    let injected = storage
        .update_thread_handoff_delivery(
            hoff.id.clone(),
            HandoffDelivery::Injected,
            Some(run.id.clone()),
        )
        .await
        .expect("mark injected");
    assert_eq!(injected.delivery, HandoffDelivery::Injected);
    assert_eq!(injected.target_run_id, Some(run.id.clone()));

    let _pending_hoff = storage
        .create_thread_handoff(NewThreadHandoff {
            id: None,
            thread_id: t_pinned.id.clone(),
            strategy: HandoffStrategy::FreshSession,
            from_instance_ids: vec![],
            to_instance_id: None,
            covered_from: None,
            covered_to: None,
            selected_item_ids: vec![],
            omitted_count: 0,
            text: "Superseded draft".to_owned(),
            delivery: HandoffDelivery::Pending,
            target_run_id: None,
            created_at: None,
        })
        .await
        .expect("pending handoff 2");
    assert_eq!(
        storage
            .supersede_pending_handoffs(t_pinned.id.clone())
            .await
            .expect("supersede"),
        1
    );

    // Checkpoints lifecycle + run attachment.
    let cp_base = storage
        .create_checkpoint(NewCheckpoint {
            id: None,
            thread_id: t_pinned.id.clone(),
            run_id: Some(run.id.clone()),
            phase: CheckpointPhase::Baseline,
            git_ref: format!(
                "refs/pigcode/checkpoints/{}/{}/baseline",
                t_pinned.id.0, run.id.0
            ),
            commit_sha: Some("1111111111111111111111111111111111111111".to_owned()),
            label: Some("before run".to_owned()),
            created_at: Some("2026-11-30T10:00:00.000Z".to_owned()),
        })
        .await
        .expect("cp_base");
    let cp_final = storage
        .create_checkpoint(NewCheckpoint {
            id: Some(CheckpointId("cp_final_1".to_owned())),
            thread_id: t_pinned.id.clone(),
            run_id: Some(run.id.clone()),
            phase: CheckpointPhase::Final,
            git_ref: format!(
                "refs/pigcode/checkpoints/{}/{}/final",
                t_pinned.id.0, run.id.0
            ),
            commit_sha: Some("2222222222222222222222222222222222222222".to_owned()),
            label: None,
            created_at: Some("2026-11-30T10:01:00.000Z".to_owned()),
        })
        .await
        .expect("cp_final");
    assert_eq!(
        storage
            .list_checkpoints_for_run(t_pinned.id.clone(), run.id.clone())
            .await
            .expect("list cp for run")
            .len(),
        2
    );
    assert_eq!(
        storage
            .latest_checkpoint_for_thread(t_pinned.id.clone(), Some(CheckpointPhase::Baseline))
            .await
            .expect("latest baseline")
            .expect("exists")
            .id,
        cp_base.id
    );

    let completed_run = storage
        .update_run_status(
            run.id.clone(),
            RunStatusUpdate {
                status: RunStatus::Completed,
                completed_at: None,
                error_code: None,
                error_message: None,
                checkpoint_id: Some(cp_final.id.clone()),
            },
        )
        .await
        .expect("complete run");
    assert_eq!(completed_run.status, RunStatus::Completed);
    assert_eq!(completed_run.checkpoint_id, Some(cp_final.id.clone()));
    assert!(completed_run.completed_at.is_some());

    // Nonexistent pending request returns NotFound on resolve.
    let missing_req = storage
        .resolve_pending_request(RequestId("req_missing".to_owned()), json!({}))
        .await
        .expect_err("missing req");
    assert!(matches!(
        missing_req,
        StorageError::NotFound {
            entity: "pending_request",
            ..
        }
    ));

    assert!(
        storage
            .delete_checkpoint(cp_base.id)
            .await
            .expect("delete checkpoint")
    );
    assert_eq!(
        storage
            .list_checkpoints_for_thread(t_pinned.id)
            .await
            .expect("remaining checkpoints")
            .len(),
        1
    );

    storage.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn sidebar_pagination_preserves_ties_visibility_and_git_hints_on_existing_v1() {
    let root = TempDir::new().unwrap();
    let db_path = root.path().join("sidebar.db");
    let project = root.path().join("repo");
    fs::create_dir_all(project.join(".git")).unwrap();
    StorageHandle::open(&db_path)
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    // Emulate a v1 profile before the additive list indexes. Timestamps
    // intentionally collide across both cursor boundaries and pinned groups.
    {
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            "DROP INDEX IF EXISTS idx_threads_list_order;
             DROP INDEX IF EXISTS idx_threads_project_order;
             DROP INDEX IF EXISTS idx_projects_list_order;
             INSERT INTO projects(id,root_path,name,created_at,archived_at,is_bot_home)
             VALUES ('p3','/archived','old','2026-10-01','2026-11-01',0),
                    ('p2','/unavailable','second','2026-10-01',NULL,0),
                    ('p4','/hidden','hidden','2026-10-03',NULL,1);",
        )
        .unwrap();
        db.execute("INSERT INTO projects(id,root_path,name,created_at) VALUES ('p1',?1,'first','2026-10-01')",[project.to_str().unwrap()]).unwrap();
        for (i, project_id, pinned, kind, archived) in [
            (1, "p1", true, "user", None),
            (2, "p1", true, "user", None),
            (3, "p2", false, "user", None),
            (4, "p1", false, "user", None),
            (5, "p1", false, "user", Some("2026-10-03")),
            (6, "p1", true, "bot-side-task", None),
        ] {
            db.execute(
                "INSERT INTO threads (id,project_id,title,default_agent_id,permission_mode,pinned,created_at,updated_at,archived_at,thread_kind)
                 VALUES (?1,?2,'shared','agent','full-access',?3,'2026-10-01','2026-10-02',?4,?5)",
                rusqlite::params![format!("t{i}"),project_id,pinned,archived,kind],
            ).unwrap();
        }
    }
    let storage = StorageHandle::open(&db_path).unwrap();
    for (project, include_archived, expected) in [
        (None, true, vec!["t2", "t1", "t5", "t4", "t3"]),
        (None, false, vec!["t2", "t1", "t4", "t3"]),
        (Some("p1"), true, vec!["t2", "t1", "t5", "t4"]),
        (Some("p1"), false, vec!["t2", "t1", "t4"]),
    ] {
        let mut cursor = None;
        let mut ids = Vec::new();
        loop {
            let page = storage
                .list_threads(ThreadListQuery {
                    project_id: project.map(|id| ProjectId(id.into())),
                    include_archived,
                    cursor,
                    limit: Some(1),
                    ..Default::default()
                })
                .await
                .unwrap();
            assert_eq!(page.threads.len(), 1);
            ids.push(page.threads[0].id.0.clone());
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
            assert!(ids.len() < expected.len());
        }
        assert_eq!(ids, expected);
    }
    for (include_archived, expected) in [(true, vec!["p3", "p2", "p1"]), (false, vec!["p2", "p1"])]
    {
        let mut cursor = None;
        for id in expected {
            let page = storage
                .list_projects(ProjectListQuery {
                    include_archived,
                    cursor,
                    limit: Some(1),
                })
                .await
                .unwrap();
            assert_eq!(page.projects.len(), 1);
            assert_eq!(page.projects[0].id.0, id);
            if id == "p1" {
                assert_eq!(page.projects[0].is_git, Some(true));
            }
            cursor = page.next_cursor;
        }
        assert!(cursor.is_none());
    }
    let db = open_read_only(&db_path).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
            .unwrap(),
        1
    );
    assert_eq!(db.query_row("SELECT count(*) FROM sqlite_master WHERE type='index' AND name IN ('idx_threads_list_order','idx_threads_project_order','idx_projects_list_order')",[],|row| row.get::<_,i64>(0)).unwrap(),3);
    drop(db);
    storage.shutdown().await.unwrap();
}
