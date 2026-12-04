-- Pigcode Host SQLite WAL v1 schema (11 core tables, RFC 02 §2.2).
-- All timestamps are ISO-8601 UTC TEXT strings.

-- 1. Projects
CREATE TABLE projects (
    id          TEXT PRIMARY KEY,
    root_path   TEXT NOT NULL UNIQUE,
    name        TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    archived_at TEXT
);

-- 2. Session workspaces (Git Worktrees; nullable mutual FK with threads resolved at DML time)
CREATE TABLE worktrees (
    id          TEXT PRIMARY KEY,
    project_id  TEXT NOT NULL REFERENCES projects(id),
    thread_id   TEXT REFERENCES threads(id) ON DELETE SET NULL,
    path        TEXT NOT NULL,
    branch      TEXT,
    cwd         TEXT,
    status      TEXT NOT NULL CHECK (status IN ('active', 'deleted')),
    external    INTEGER NOT NULL DEFAULT 0 CHECK (external IN (0, 1)),
    created_at  TEXT NOT NULL,
    removed_at  TEXT
);
CREATE UNIQUE INDEX idx_worktrees_checkout
    ON worktrees(project_id, path) WHERE status <> 'deleted';
CREATE INDEX idx_worktrees_origin ON worktrees(thread_id);

-- 3. Threads
CREATE TABLE threads (
    id                  TEXT PRIMARY KEY,
    project_id          TEXT NOT NULL REFERENCES projects(id),
    parent_thread_id    TEXT REFERENCES threads(id),
    worktree_id         TEXT REFERENCES worktrees(id),
    title               TEXT NOT NULL,
    default_agent_id    TEXT NOT NULL,
    default_instance_id TEXT,
    last_agent_id       TEXT,
    last_instance_id    TEXT,
    last_model_id       TEXT,
    permission_mode     TEXT NOT NULL,
    plan_mode           INTEGER NOT NULL DEFAULT 0 CHECK (plan_mode IN (0, 1)),
    pinned              INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1)),
    last_run_id         TEXT,
    read_seq            INTEGER NOT NULL DEFAULT 0,
    read_at             TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    archived_at         TEXT
);
CREATE INDEX idx_threads_parent   ON threads(parent_thread_id);
CREATE INDEX idx_threads_worktree ON threads(worktree_id);
CREATE INDEX idx_threads_project  ON threads(project_id, archived_at, updated_at);

-- 4. Runs
CREATE TABLE runs (
    id               TEXT PRIMARY KEY,
    thread_id        TEXT NOT NULL REFERENCES threads(id),
    agent_session_id TEXT NOT NULL,
    status           TEXT NOT NULL CHECK (status IN (
        'queued', 'running', 'waiting-approval', 'waiting-input',
        'completed', 'failed', 'interrupted'
    )),
    started_at       TEXT NOT NULL,
    completed_at     TEXT,
    error_code       TEXT,
    error_message    TEXT,
    checkpoint_id    TEXT
);
CREATE INDEX idx_runs_thread ON runs(thread_id);
CREATE INDEX idx_runs_status ON runs(status);

-- 5. Append-only thread event log (monotonic seq is the canonical pagination cursor)
CREATE TABLE thread_events (
    seq            INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id      TEXT NOT NULL REFERENCES threads(id),
    run_id         TEXT,
    kind           TEXT NOT NULL,
    payload_json   TEXT NOT NULL,
    schema_version INTEGER NOT NULL DEFAULT 1,
    created_at     TEXT NOT NULL
);
CREATE INDEX idx_thread_events_thread_seq ON thread_events(thread_id, seq);

-- 6. Thread item projection (updated atomically in the same transaction as thread_events)
CREATE TABLE thread_items (
    id                 TEXT PRIMARY KEY,
    thread_id          TEXT NOT NULL REFERENCES threads(id),
    position           INTEGER NOT NULL,
    kind               TEXT NOT NULL CHECK (kind IN (
        'user_message', 'assistant_message', 'command', 'file_change',
        'tool', 'subagent', 'plan', 'error', 'interrupt'
    )),
    run_id             TEXT,
    agent_id           TEXT,
    instance_id        TEXT,
    agent_session_id   TEXT,
    parent_tool_use_id TEXT,
    status             TEXT NOT NULL,
    text               TEXT NOT NULL,
    payload_json       TEXT NOT NULL,
    updated_seq        INTEGER NOT NULL
);
CREATE INDEX idx_thread_items_position ON thread_items(thread_id, position);

-- 7. Cross-agent / cross-thread handoff records
CREATE TABLE thread_handoffs (
    id                TEXT PRIMARY KEY,
    thread_id         TEXT NOT NULL REFERENCES threads(id),
    strategy          TEXT NOT NULL CHECK (strategy IN (
        'switch', 'switch_delta', 'fresh_session', 'subagent_brief', 'thread_reference'
    )),
    from_instance_ids TEXT NOT NULL DEFAULT '[]',
    to_instance_id    TEXT,
    covered_from      INTEGER,
    covered_to        INTEGER,
    selected_item_ids TEXT NOT NULL DEFAULT '[]',
    omitted_count     INTEGER NOT NULL DEFAULT 0,
    text              TEXT NOT NULL,
    delivery          TEXT NOT NULL CHECK (delivery IN ('pending', 'inline', 'injected', 'superseded')),
    target_run_id     TEXT,
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL
);
CREATE INDEX idx_thread_handoffs_thread ON thread_handoffs(thread_id, delivery);

-- 8. Native agent session mappings
CREATE TABLE agent_sessions (
    id                TEXT PRIMARY KEY,
    thread_id         TEXT NOT NULL REFERENCES threads(id),
    agent_id          TEXT NOT NULL,
    instance_id       TEXT,
    native_session_id TEXT,
    cwd               TEXT NOT NULL,
    status            TEXT NOT NULL CHECK (status IN ('active', 'parked', 'orphaned', 'stopped')),
    created_at        TEXT NOT NULL,
    stopped_at        TEXT
);
CREATE INDEX idx_agent_sessions_lookup
    ON agent_sessions(thread_id, agent_id, instance_id, status);

-- 9. Pending approval and question requests
CREATE TABLE pending_requests (
    id               TEXT PRIMARY KEY,
    thread_id        TEXT NOT NULL REFERENCES threads(id),
    run_id           TEXT NOT NULL REFERENCES runs(id),
    kind             TEXT NOT NULL CHECK (kind IN ('approval', 'question')),
    agent_request_id TEXT,
    payload_json     TEXT NOT NULL,
    status           TEXT NOT NULL CHECK (status IN ('pending', 'resolved', 'orphaned')),
    created_at       TEXT NOT NULL,
    resolved_at      TEXT,
    resolution_json  TEXT
);
CREATE INDEX idx_pending_requests_thread_status ON pending_requests(thread_id, status);

-- 10. Checkpoints
CREATE TABLE checkpoints (
    id          TEXT PRIMARY KEY,
    thread_id   TEXT NOT NULL REFERENCES threads(id),
    run_id      TEXT,
    phase       TEXT NOT NULL CHECK (phase IN ('baseline', 'final', 'manual')),
    git_ref     TEXT NOT NULL,
    commit_sha  TEXT,
    label       TEXT,
    created_at  TEXT NOT NULL
);
CREATE INDEX idx_checkpoints_thread_created ON checkpoints(thread_id, created_at);
CREATE INDEX idx_checkpoints_thread_run     ON checkpoints(thread_id, run_id);

-- 11. Idempotent RPC command receipts
CREATE TABLE command_receipts (
    command_id  TEXT PRIMARY KEY,
    result_json TEXT NOT NULL,
    created_at  TEXT NOT NULL
);

-- 12. Composer image attachments (staging thread_id IS NULL or bound to a thread)
CREATE TABLE IF NOT EXISTS attachments (
    id           TEXT PRIMARY KEY,
    thread_id    TEXT REFERENCES threads(id) ON DELETE CASCADE,
    storage_name TEXT NOT NULL,
    mime_type    TEXT NOT NULL,
    file_name    TEXT NOT NULL,
    size_bytes   INTEGER NOT NULL,
    width        INTEGER,
    height       INTEGER,
    sha256       TEXT NOT NULL,
    created_at   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_attachments_thread ON attachments(thread_id);
CREATE INDEX IF NOT EXISTS idx_attachments_staging
    ON attachments(created_at) WHERE thread_id IS NULL;

-- 13. Per-run token & cost usage telemetry
CREATE TABLE IF NOT EXISTS run_usage (
    run_id                     TEXT PRIMARY KEY,
    thread_id                  TEXT NOT NULL,
    instance_id                TEXT NOT NULL,
    agent_id                   TEXT NOT NULL,
    model_id                   TEXT,
    input_tokens               INTEGER NOT NULL DEFAULT 0,
    output_tokens              INTEGER NOT NULL DEFAULT 0,
    cached_input_tokens        INTEGER NOT NULL DEFAULT 0,
    cache_creation_tokens      INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens           INTEGER NOT NULL DEFAULT 0,
    context_used_tokens        INTEGER,
    context_window             INTEGER,
    last_input_tokens          INTEGER,
    last_cache_read_tokens     INTEGER,
    last_cache_creation_tokens INTEGER,
    last_output_tokens         INTEGER,
    last_reasoning_tokens      INTEGER,
    cost_usd                   REAL,
    created_at_ms              INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_run_usage_instance_time
    ON run_usage(instance_id, created_at_ms);
CREATE INDEX IF NOT EXISTS idx_run_usage_thread_time
    ON run_usage(thread_id, created_at_ms);

-- 14. Cached external CLI usage records (Claude JSONL, OpenCode SQLite, Codex JSONL/.zst, Antigravity DB)
CREATE TABLE IF NOT EXISTS external_usage_records (
    record_key              TEXT PRIMARY KEY,
    instance_id             TEXT NOT NULL,
    provider_kind           TEXT NOT NULL,
    model_id                TEXT NOT NULL,
    input_tokens            INTEGER NOT NULL DEFAULT 0,
    output_tokens           INTEGER NOT NULL DEFAULT 0,
    cached_input_tokens     INTEGER NOT NULL DEFAULT 0,
    cache_creation_tokens   INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens        INTEGER NOT NULL DEFAULT 0,
    cost_usd                REAL,
    input_cost_usd          REAL,
    output_cost_usd         REAL,
    cache_read_cost_usd     REAL,
    cache_creation_cost_usd REAL,
    latency_ms              INTEGER,
    first_token_ms          INTEGER,
    output_tps              REAL,
    session_id              TEXT,
    data_source             TEXT,
    created_at_ms           INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_ext_usage_time
    ON external_usage_records(created_at_ms);
CREATE INDEX IF NOT EXISTS idx_ext_usage_inst_time
    ON external_usage_records(instance_id, created_at_ms);
CREATE INDEX IF NOT EXISTS idx_ext_usage_session_time
    ON external_usage_records(session_id, created_at_ms);

-- 15. Incremental scan watermarks for external CLI usage sources
CREATE TABLE IF NOT EXISTS usage_sync_state (
    sync_key       TEXT PRIMARY KEY,
    last_mtime_ns  INTEGER NOT NULL DEFAULT 0,
    last_offset    INTEGER NOT NULL DEFAULT 0,
    updated_at_ms  INTEGER NOT NULL
);
