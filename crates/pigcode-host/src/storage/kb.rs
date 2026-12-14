//! Persistence operations for Knowledge Base registration (`knowledge_bases`) and per-project
//! mounting (`project_knowledge_bases`) via an additive idempotent v1 schema hook.
//!
//! Per ADR-0004 and `research/knowledge-base.md` §4.1:
//! - Main `pigcode.db` stays strictly at `PRAGMA user_version = 1` (`CURRENT_SCHEMA_VERSION = 1`).
//! - Only lightweight registration, project mounting, and Agent policy metadata live in
//!   `pigcode.db`; per-KB FTS5 indexes, graphs, snapshots, and trash live in isolated
//!   `<profileDir>/kb/<kb-id>/` directories.

use pigcode_kb::new_kb_id;
use pigcode_protocol::ProjectId;
use pigcode_protocol::kb::{KbAgentPolicy, KbProjectMount};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use super::db::AdditiveSchemaHook;
use super::{
    StorageError, StorageHandle, bool_to_i64, i64_to_bool, map_sqlite_err, now_utc_iso8601,
};

/// Default retention period (in days) for soft-deleted KB trash items.
pub const DEFAULT_KB_TRASH_RETENTION_DAYS: u32 = 30;

/// Upper bound on configurable KB trash retention days.
pub const MAX_KB_TRASH_RETENTION_DAYS: u32 = 3_650;

/// Idempotent v1 DDL for Knowledge Base registration and project mounting tables.
pub const KB_TABLES_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS knowledge_bases (
    id                   TEXT PRIMARY KEY,
    name                 TEXT NOT NULL,
    root_path            TEXT NOT NULL UNIQUE,
    description          TEXT NOT NULL DEFAULT '',
    global_enabled       INTEGER NOT NULL DEFAULT 0 CHECK (global_enabled IN (0, 1)),
    default_agent_policy TEXT NOT NULL DEFAULT 'read_only'
                         CHECK (default_agent_policy IN ('read_only', 'approval_write', 'auto_write')),
    trash_retention_days INTEGER NOT NULL DEFAULT 30,
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS project_knowledge_bases (
    project_id            TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    kb_id                 TEXT NOT NULL REFERENCES knowledge_bases(id) ON DELETE CASCADE,
    agent_policy_override TEXT
                          CHECK (agent_policy_override IS NULL OR agent_policy_override IN ('read_only', 'approval_write', 'auto_write')),
    mounted_at            TEXT NOT NULL,
    PRIMARY KEY (project_id, kb_id)
);

CREATE INDEX IF NOT EXISTS idx_project_kb_kb ON project_knowledge_bases(kb_id);
"#;

/// Built-in additive v1 schema hook creating `knowledge_bases` and `project_knowledge_bases`
/// without bumping `CURRENT_SCHEMA_VERSION`.
pub const KB_ADDITIVE_SCHEMA_HOOK: AdditiveSchemaHook = AdditiveSchemaHook {
    name: "knowledge_bases",
    apply: ensure_kb_tables,
};

/// Idempotently creates `knowledge_bases`, `project_knowledge_bases`, and their secondary index.
pub fn ensure_kb_tables(conn: &mut Connection) -> Result<(), StorageError> {
    let exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master
         WHERE type = 'table' AND name IN ('knowledge_bases', 'project_knowledge_bases')",
        [],
        |row| row.get(0),
    )?;
    if exists < 2 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(KB_TABLES_SQL)?;
        tx.commit()?;
    } else {
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_project_kb_kb ON project_knowledge_bases(kb_id)",
            [],
        )?;
    }
    Ok(())
}

/// Persisted Agent access policy for a Knowledge Base (`knowledge_bases.default_agent_policy` and
/// `project_knowledge_bases.agent_policy_override`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum StoredKbAgentPolicy {
    #[default]
    ReadOnly,
    ApprovalWrite,
    AutoWrite,
}

impl StoredKbAgentPolicy {
    /// Returns the canonical SQL column representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::ApprovalWrite => "approval_write",
            Self::AutoWrite => "auto_write",
        }
    }

    /// Parses the canonical SQL column value.
    pub fn parse(raw: &str) -> Result<Self, StorageError> {
        match raw {
            "read_only" => Ok(Self::ReadOnly),
            "approval_write" => Ok(Self::ApprovalWrite),
            "auto_write" => Ok(Self::AutoWrite),
            other => Err(StorageError::DataCorruption(format!(
                "unknown knowledge base agent policy: {other}"
            ))),
        }
    }
}

impl From<StoredKbAgentPolicy> for KbAgentPolicy {
    fn from(value: StoredKbAgentPolicy) -> Self {
        match value {
            StoredKbAgentPolicy::ReadOnly => Self::ReadOnly,
            StoredKbAgentPolicy::ApprovalWrite => Self::ApprovalWrite,
            StoredKbAgentPolicy::AutoWrite => Self::AutoWrite,
        }
    }
}

impl From<KbAgentPolicy> for StoredKbAgentPolicy {
    fn from(value: KbAgentPolicy) -> Self {
        match value {
            KbAgentPolicy::ReadOnly => Self::ReadOnly,
            KbAgentPolicy::ApprovalWrite => Self::ApprovalWrite,
            KbAgentPolicy::AutoWrite => Self::AutoWrite,
        }
    }
}

impl KbProjectMountRecord {
    /// Projects this persisted mount row into the canonical wire [`KbProjectMount`] DTO.
    #[must_use]
    pub fn to_wire(&self) -> KbProjectMount {
        KbProjectMount {
            project_id: self.project_id.clone(),
            agent_policy_override: self.agent_policy_override.map(Into::into),
            mounted_at: self.mounted_at.clone(),
        }
    }
}

/// Registered Knowledge Base metadata row persisted in `pigcode.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KbRecord {
    pub id: String,
    pub name: String,
    pub root_path: String,
    pub description: String,
    pub global_enabled: bool,
    pub default_agent_policy: StoredKbAgentPolicy,
    pub trash_retention_days: u32,
    pub created_at: String,
    pub updated_at: String,
}

/// Input payload for registering a new Knowledge Base row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewKnowledgeBase {
    pub id: Option<String>,
    pub name: String,
    pub root_path: String,
    pub description: String,
    pub global_enabled: bool,
    pub default_agent_policy: StoredKbAgentPolicy,
    pub trash_retention_days: Option<u32>,
    pub created_at: Option<String>,
}

/// Partial update patch for an existing Knowledge Base registration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnowledgeBasePatch {
    pub name: Option<String>,
    pub description: Option<String>,
    pub global_enabled: Option<bool>,
    pub default_agent_policy: Option<StoredKbAgentPolicy>,
    pub trash_retention_days: Option<u32>,
}

/// Explicit project-to-KB mount row persisted in `project_knowledge_bases`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KbProjectMountRecord {
    pub project_id: ProjectId,
    pub kb_id: String,
    pub agent_policy_override: Option<StoredKbAgentPolicy>,
    pub mounted_at: String,
}

/// Computed per-run visible Knowledge Base combining `global_enabled` and `project_knowledge_bases`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleKbRecord {
    pub kb: KbRecord,
    pub effective_agent_policy: StoredKbAgentPolicy,
    pub agent_policy_override: Option<StoredKbAgentPolicy>,
    pub explicitly_mounted: bool,
}

/// Generates a monotonic Crockford Base32 ULID prefixed with `kb_` via `pigcode-kb`.
#[must_use]
pub fn generate_kb_id() -> String {
    new_kb_id()
}

fn validate_retention_days(days: u32) -> Result<i64, StorageError> {
    if days == 0 || days > MAX_KB_TRASH_RETENTION_DAYS {
        return Err(StorageError::InvalidInput(format!(
            "trash_retention_days must be between 1 and {MAX_KB_TRASH_RETENTION_DAYS}"
        )));
    }
    Ok(i64::from(days))
}

fn row_to_kb_record(row: &Row<'_>) -> Result<KbRecord, StorageError> {
    let global_raw: i64 = row.get(4)?;
    let policy_raw: String = row.get(5)?;
    let retention_raw: i64 = row.get(6)?;
    let trash_retention_days = u32::try_from(retention_raw).map_err(|_| {
        StorageError::DataCorruption(format!(
            "invalid knowledge_bases.trash_retention_days value: {retention_raw}"
        ))
    })?;

    Ok(KbRecord {
        id: row.get(0)?,
        name: row.get(1)?,
        root_path: row.get(2)?,
        description: row.get(3)?,
        global_enabled: i64_to_bool(global_raw, "knowledge_bases.global_enabled")?,
        default_agent_policy: StoredKbAgentPolicy::parse(&policy_raw)?,
        trash_retention_days,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

fn row_to_mount_record(row: &Row<'_>) -> Result<KbProjectMountRecord, StorageError> {
    let override_raw: Option<String> = row.get(2)?;
    let agent_policy_override = override_raw
        .as_deref()
        .map(StoredKbAgentPolicy::parse)
        .transpose()?;
    Ok(KbProjectMountRecord {
        project_id: ProjectId(row.get(0)?),
        kb_id: row.get(1)?,
        agent_policy_override,
        mounted_at: row.get(3)?,
    })
}

pub(crate) fn create_knowledge_base_conn(
    conn: &Connection,
    input: NewKnowledgeBase,
) -> Result<KbRecord, StorageError> {
    let name = input.name.trim().to_owned();
    if name.is_empty() {
        return Err(StorageError::InvalidInput(
            "knowledge base name must not be empty".to_owned(),
        ));
    }
    let root_path = input.root_path.trim().to_owned();
    if root_path.is_empty() {
        return Err(StorageError::InvalidInput(
            "knowledge base root_path must not be empty".to_owned(),
        ));
    }

    let id = match input.id {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || !trimmed
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(StorageError::InvalidInput(
                    "knowledge base id must contain only ASCII alphanumeric, '_' or '-' characters"
                        .to_owned(),
                ));
            }
            trimmed.to_owned()
        }
        None => generate_kb_id(),
    };

    let trash_retention_days = input
        .trash_retention_days
        .unwrap_or(DEFAULT_KB_TRASH_RETENTION_DAYS);
    let retention_i64 = validate_retention_days(trash_retention_days)?;
    let now = input.created_at.unwrap_or_else(now_utc_iso8601);

    conn.execute(
        "INSERT INTO knowledge_bases (
            id, name, root_path, description, global_enabled,
            default_agent_policy, trash_retention_days, created_at, updated_at
         )
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            id,
            name,
            root_path,
            input.description,
            bool_to_i64(input.global_enabled),
            input.default_agent_policy.as_str(),
            retention_i64,
            now,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "knowledge_base"))?;

    Ok(KbRecord {
        id,
        name,
        root_path,
        description: input.description,
        global_enabled: input.global_enabled,
        default_agent_policy: input.default_agent_policy,
        trash_retention_days,
        created_at: now.clone(),
        updated_at: now,
    })
}

pub(crate) fn get_knowledge_base_conn(
    conn: &Connection,
    kb_id: &str,
) -> Result<Option<KbRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, name, root_path, description, global_enabled,
                default_agent_policy, trash_retention_days, created_at, updated_at
         FROM knowledge_bases
         WHERE id = ?1",
    )?;
    let mut rows = stmt.query(params![kb_id])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_kb_record(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn get_knowledge_base_by_root_path_conn(
    conn: &Connection,
    root_path: &str,
) -> Result<Option<KbRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, name, root_path, description, global_enabled,
                default_agent_policy, trash_retention_days, created_at, updated_at
         FROM knowledge_bases
         WHERE root_path = ?1",
    )?;
    let mut rows = stmt.query(params![root_path])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_kb_record(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn list_knowledge_bases_conn(conn: &Connection) -> Result<Vec<KbRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, name, root_path, description, global_enabled,
                default_agent_policy, trash_retention_days, created_at, updated_at
         FROM knowledge_bases
         ORDER BY created_at ASC, id ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_kb_record(row)?);
    }
    Ok(out)
}

pub(crate) fn update_knowledge_base_conn(
    conn: &Connection,
    kb_id: &str,
    patch: KnowledgeBasePatch,
) -> Result<KbRecord, StorageError> {
    let mut existing =
        get_knowledge_base_conn(conn, kb_id)?.ok_or_else(|| StorageError::NotFound {
            entity: "knowledge_base",
            id: kb_id.to_owned(),
        })?;

    if let Some(name) = patch.name {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(StorageError::InvalidInput(
                "knowledge base name must not be empty".to_owned(),
            ));
        }
        existing.name = trimmed.to_owned();
    }
    if let Some(description) = patch.description {
        existing.description = description;
    }
    if let Some(global_enabled) = patch.global_enabled {
        existing.global_enabled = global_enabled;
    }
    if let Some(default_agent_policy) = patch.default_agent_policy {
        existing.default_agent_policy = default_agent_policy;
    }
    if let Some(retention_days) = patch.trash_retention_days {
        let _ = validate_retention_days(retention_days)?;
        existing.trash_retention_days = retention_days;
    }

    let updated_at = now_utc_iso8601();
    let affected = conn
        .execute(
            "UPDATE knowledge_bases
             SET name = ?1,
                 description = ?2,
                 global_enabled = ?3,
                 default_agent_policy = ?4,
                 trash_retention_days = ?5,
                 updated_at = ?6
             WHERE id = ?7",
            params![
                existing.name,
                existing.description,
                bool_to_i64(existing.global_enabled),
                existing.default_agent_policy.as_str(),
                i64::from(existing.trash_retention_days),
                updated_at,
                kb_id,
            ],
        )
        .map_err(|err| map_sqlite_err(err, "knowledge_base"))?;

    if affected == 0 {
        return Err(StorageError::NotFound {
            entity: "knowledge_base",
            id: kb_id.to_owned(),
        });
    }

    existing.updated_at = updated_at;
    Ok(existing)
}

pub(crate) fn delete_knowledge_base_conn(
    conn: &Connection,
    kb_id: &str,
) -> Result<bool, StorageError> {
    let affected = conn
        .execute("DELETE FROM knowledge_bases WHERE id = ?1", params![kb_id])
        .map_err(|err| map_sqlite_err(err, "knowledge_base"))?;
    Ok(affected > 0)
}

pub(crate) fn mount_kb_to_project_conn(
    conn: &Connection,
    project_id: &ProjectId,
    kb_id: &str,
    agent_policy_override: Option<StoredKbAgentPolicy>,
) -> Result<KbProjectMountRecord, StorageError> {
    if project_id.0.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "project_id must not be empty".to_owned(),
        ));
    }
    if kb_id.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "kb_id must not be empty".to_owned(),
        ));
    }

    // Check existence explicitly for clearer NotFound errors instead of generic FK errors.
    let project_exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM projects WHERE id = ?1",
            params![project_id.0],
            |row| row.get(0),
        )
        .optional()?;
    if project_exists.is_none() {
        return Err(StorageError::NotFound {
            entity: "project",
            id: project_id.0.clone(),
        });
    }

    let kb_exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM knowledge_bases WHERE id = ?1",
            params![kb_id],
            |row| row.get(0),
        )
        .optional()?;
    if kb_exists.is_none() {
        return Err(StorageError::NotFound {
            entity: "knowledge_base",
            id: kb_id.to_owned(),
        });
    }

    let mounted_at = now_utc_iso8601();
    let policy_str = agent_policy_override.map(StoredKbAgentPolicy::as_str);

    conn.execute(
        "INSERT INTO project_knowledge_bases (project_id, kb_id, agent_policy_override, mounted_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(project_id, kb_id) DO UPDATE SET
             agent_policy_override = excluded.agent_policy_override,
             mounted_at = excluded.mounted_at",
        params![project_id.0, kb_id, policy_str, mounted_at],
    )
    .map_err(|err| map_sqlite_err(err, "project_knowledge_base"))?;

    Ok(KbProjectMountRecord {
        project_id: project_id.clone(),
        kb_id: kb_id.to_owned(),
        agent_policy_override,
        mounted_at,
    })
}

pub(crate) fn unmount_kb_from_project_conn(
    conn: &Connection,
    project_id: &ProjectId,
    kb_id: &str,
) -> Result<bool, StorageError> {
    let affected = conn
        .execute(
            "DELETE FROM project_knowledge_bases WHERE project_id = ?1 AND kb_id = ?2",
            params![project_id.0, kb_id],
        )
        .map_err(|err| map_sqlite_err(err, "project_knowledge_base"))?;
    Ok(affected > 0)
}

pub(crate) fn list_kb_project_mounts_conn(
    conn: &Connection,
    kb_id: &str,
) -> Result<Vec<KbProjectMountRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT project_id, kb_id, agent_policy_override, mounted_at
         FROM project_knowledge_bases
         WHERE kb_id = ?1
         ORDER BY mounted_at ASC, project_id ASC",
    )?;
    let mut rows = stmt.query(params![kb_id])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_mount_record(row)?);
    }
    Ok(out)
}

pub(crate) fn list_all_kb_project_mounts_conn(
    conn: &Connection,
) -> Result<Vec<KbProjectMountRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT project_id, kb_id, agent_policy_override, mounted_at
         FROM project_knowledge_bases
         ORDER BY kb_id ASC, mounted_at ASC, project_id ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_mount_record(row)?);
    }
    Ok(out)
}

pub(crate) fn list_project_mounted_kbs_conn(
    conn: &Connection,
    project_id: &ProjectId,
) -> Result<Vec<KbProjectMountRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT project_id, kb_id, agent_policy_override, mounted_at
         FROM project_knowledge_bases
         WHERE project_id = ?1
         ORDER BY mounted_at ASC, kb_id ASC",
    )?;
    let mut rows = stmt.query(params![project_id.0])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_mount_record(row)?);
    }
    Ok(out)
}

/// Computes `VisibleKBs(run) = { kb ∈ Host | kb.global_enabled = 1 } ∪ MountedKBs(project_id)`
/// with effective policy `agent_policy_override ?? default_agent_policy` per RFC §6.1.
pub(crate) fn list_visible_kbs_for_project_conn(
    conn: &Connection,
    project_id: Option<&ProjectId>,
) -> Result<Vec<VisibleKbRecord>, StorageError> {
    let mut out = Vec::new();
    match project_id {
        Some(pid) => {
            let mut stmt = conn.prepare(
                "SELECT kb.id, kb.name, kb.root_path, kb.description, kb.global_enabled,
                        kb.default_agent_policy, kb.trash_retention_days, kb.created_at, kb.updated_at,
                        COALESCE(pkb.agent_policy_override, kb.default_agent_policy) AS effective_policy,
                        pkb.agent_policy_override,
                        CASE WHEN pkb.project_id IS NOT NULL THEN 1 ELSE 0 END AS explicitly_mounted
                 FROM knowledge_bases kb
                 LEFT JOIN project_knowledge_bases pkb
                   ON pkb.kb_id = kb.id AND pkb.project_id = ?1
                 WHERE kb.global_enabled = 1 OR pkb.project_id IS NOT NULL
                 ORDER BY kb.created_at ASC, kb.id ASC",
            )?;
            let mut rows = stmt.query(params![pid.0])?;
            while let Some(row) = rows.next()? {
                let kb = row_to_kb_record(row)?;
                let eff_raw: String = row.get(9)?;
                let override_raw: Option<String> = row.get(10)?;
                let mounted_raw: i64 = row.get(11)?;
                out.push(VisibleKbRecord {
                    kb,
                    effective_agent_policy: StoredKbAgentPolicy::parse(&eff_raw)?,
                    agent_policy_override: override_raw
                        .as_deref()
                        .map(StoredKbAgentPolicy::parse)
                        .transpose()?,
                    explicitly_mounted: i64_to_bool(mounted_raw, "explicitly_mounted")?,
                });
            }
        }
        None => {
            let mut stmt = conn.prepare(
                "SELECT id, name, root_path, description, global_enabled,
                        default_agent_policy, trash_retention_days, created_at, updated_at
                 FROM knowledge_bases
                 WHERE global_enabled = 1
                 ORDER BY created_at ASC, id ASC",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let kb = row_to_kb_record(row)?;
                let effective_agent_policy = kb.default_agent_policy;
                out.push(VisibleKbRecord {
                    kb,
                    effective_agent_policy,
                    agent_policy_override: None,
                    explicitly_mounted: false,
                });
            }
        }
    }
    Ok(out)
}

impl StorageHandle {
    /// Registers a new Knowledge Base record (enforcing unique `root_path`).
    pub async fn create_knowledge_base(
        &self,
        input: NewKnowledgeBase,
    ) -> Result<KbRecord, StorageError> {
        self.run(move |conn| create_knowledge_base_conn(conn, input))
            .await
    }

    /// Looks up a Knowledge Base record by `kb_id`.
    pub async fn get_knowledge_base(
        &self,
        kb_id: String,
    ) -> Result<Option<KbRecord>, StorageError> {
        self.run(move |conn| get_knowledge_base_conn(conn, &kb_id))
            .await
    }

    /// Looks up a Knowledge Base record by canonical `root_path`.
    pub async fn get_knowledge_base_by_root_path(
        &self,
        root_path: String,
    ) -> Result<Option<KbRecord>, StorageError> {
        self.run(move |conn| get_knowledge_base_by_root_path_conn(conn, &root_path))
            .await
    }

    /// Lists all registered Knowledge Bases on this host.
    pub async fn list_knowledge_bases(&self) -> Result<Vec<KbRecord>, StorageError> {
        self.run(|conn| list_knowledge_bases_conn(conn)).await
    }

    /// Updates mutable configuration fields of an existing Knowledge Base registration.
    pub async fn update_knowledge_base(
        &self,
        kb_id: String,
        patch: KnowledgeBasePatch,
    ) -> Result<KbRecord, StorageError> {
        self.run(move |conn| update_knowledge_base_conn(conn, &kb_id, patch))
            .await
    }

    /// Deletes a Knowledge Base registration (cascading any project mounts).
    pub async fn delete_knowledge_base(&self, kb_id: String) -> Result<bool, StorageError> {
        self.run(move |conn| delete_knowledge_base_conn(conn, &kb_id))
            .await
    }

    /// Mounts (or updates the policy override of) a Knowledge Base on a same-host project.
    pub async fn mount_kb_to_project(
        &self,
        project_id: ProjectId,
        kb_id: String,
        agent_policy_override: Option<StoredKbAgentPolicy>,
    ) -> Result<KbProjectMountRecord, StorageError> {
        self.run(move |conn| {
            mount_kb_to_project_conn(conn, &project_id, &kb_id, agent_policy_override)
        })
        .await
    }

    /// Unmounts a Knowledge Base from a project.
    pub async fn unmount_kb_from_project(
        &self,
        project_id: ProjectId,
        kb_id: String,
    ) -> Result<bool, StorageError> {
        self.run(move |conn| unmount_kb_from_project_conn(conn, &project_id, &kb_id))
            .await
    }

    /// Lists all projects onto which `kb_id` is explicitly mounted.
    pub async fn list_kb_project_mounts(
        &self,
        kb_id: String,
    ) -> Result<Vec<KbProjectMountRecord>, StorageError> {
        self.run(move |conn| list_kb_project_mounts_conn(conn, &kb_id))
            .await
    }

    /// Lists all project-to-KB mounts across the host.
    pub async fn list_all_kb_project_mounts(
        &self,
    ) -> Result<Vec<KbProjectMountRecord>, StorageError> {
        self.run(|conn| list_all_kb_project_mounts_conn(conn)).await
    }

    /// Lists all Knowledge Bases explicitly mounted onto `project_id`.
    pub async fn list_project_mounted_kbs(
        &self,
        project_id: ProjectId,
    ) -> Result<Vec<KbProjectMountRecord>, StorageError> {
        self.run(move |conn| list_project_mounted_kbs_conn(conn, &project_id))
            .await
    }

    /// Dynamically computes `VisibleKBs(run)` for `project_id` (`global_enabled == 1` OR
    /// explicitly mounted onto `project_id`), resolving effective Agent policy overrides.
    pub async fn list_visible_kbs_for_project(
        &self,
        project_id: Option<ProjectId>,
    ) -> Result<Vec<VisibleKbRecord>, StorageError> {
        self.run(move |conn| list_visible_kbs_for_project_conn(conn, project_id.as_ref()))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{CURRENT_SCHEMA_VERSION, NewProject};

    #[tokio::test]
    async fn kb_additive_hook_keeps_schema_v1_and_supports_crud_mounts_and_visibility() {
        let storage = StorageHandle::open(":memory:").expect("open in-memory storage");

        let pragmas = storage.inspect_pragmas().await.expect("inspect pragmas");
        assert_eq!(pragmas.user_version, 1);
        assert_eq!(CURRENT_SCHEMA_VERSION, 1);

        // Idempotent re-apply stays at v1.
        storage
            .apply_additive_hook(KB_ADDITIVE_SCHEMA_HOOK)
            .await
            .expect("re-apply KB additive hook");
        let pragmas_after = storage.inspect_pragmas().await.expect("inspect pragmas");
        assert_eq!(pragmas_after.user_version, 1);

        let proj_a = storage
            .create_project(NewProject {
                id: None,
                root_path: "/tmp/proj-a".to_owned(),
                name: "Project A".to_owned(),
                created_at: None,
            })
            .await
            .expect("create proj_a");
        let proj_b = storage
            .create_project(NewProject {
                id: None,
                root_path: "/tmp/proj-b".to_owned(),
                name: "Project B".to_owned(),
                created_at: None,
            })
            .await
            .expect("create proj_b");

        let kb_global = storage
            .create_knowledge_base(NewKnowledgeBase {
                id: None,
                name: "Global KB".to_owned(),
                root_path: "/tmp/kb-global".to_owned(),
                description: "Global handbook".to_owned(),
                global_enabled: true,
                default_agent_policy: StoredKbAgentPolicy::ReadOnly,
                trash_retention_days: Some(30),
                created_at: None,
            })
            .await
            .expect("create kb_global");
        assert!(kb_global.id.starts_with("kb_"));
        assert_eq!(kb_global.id.len(), 29);

        let kb_proj_a = storage
            .create_knowledge_base(NewKnowledgeBase {
                id: None,
                name: "Project A Docs".to_owned(),
                root_path: "/tmp/kb-proj-a".to_owned(),
                description: "Scoped to Project A".to_owned(),
                global_enabled: false,
                default_agent_policy: StoredKbAgentPolicy::ApprovalWrite,
                trash_retention_days: None,
                created_at: None,
            })
            .await
            .expect("create kb_proj_a");

        // Duplicate root_path rejected with Conflict.
        let dup_err = storage
            .create_knowledge_base(NewKnowledgeBase {
                id: None,
                name: "Duplicate".to_owned(),
                root_path: "/tmp/kb-proj-a".to_owned(),
                description: String::new(),
                global_enabled: false,
                default_agent_policy: StoredKbAgentPolicy::ReadOnly,
                trash_retention_days: None,
                created_at: None,
            })
            .await
            .expect_err("duplicate root_path must fail");
        assert!(matches!(dup_err, StorageError::Conflict { .. }));

        // Mount kb_proj_a onto proj_a with auto_write override.
        let mount = storage
            .mount_kb_to_project(
                proj_a.id.clone(),
                kb_proj_a.id.clone(),
                Some(StoredKbAgentPolicy::AutoWrite),
            )
            .await
            .expect("mount kb_proj_a");
        assert_eq!(
            mount.agent_policy_override,
            Some(StoredKbAgentPolicy::AutoWrite)
        );

        // Project A sees both kb_global (read_only) and kb_proj_a (auto_write override).
        let vis_a = storage
            .list_visible_kbs_for_project(Some(proj_a.id.clone()))
            .await
            .expect("visible for proj_a");
        assert_eq!(vis_a.len(), 2);
        let entry_global = vis_a
            .iter()
            .find(|v| v.kb.id == kb_global.id)
            .expect("kb_global visible");
        assert_eq!(
            entry_global.effective_agent_policy,
            StoredKbAgentPolicy::ReadOnly
        );
        assert!(!entry_global.explicitly_mounted);
        let entry_proj_a = vis_a
            .iter()
            .find(|v| v.kb.id == kb_proj_a.id)
            .expect("kb_proj_a visible");
        assert_eq!(
            entry_proj_a.effective_agent_policy,
            StoredKbAgentPolicy::AutoWrite
        );
        assert!(entry_proj_a.explicitly_mounted);

        // Project B sees ONLY kb_global (strict isolation from kb_proj_a).
        let vis_b = storage
            .list_visible_kbs_for_project(Some(proj_b.id.clone()))
            .await
            .expect("visible for proj_b");
        assert_eq!(vis_b.len(), 1);
        assert_eq!(vis_b[0].kb.id, kb_global.id);

        // Update KB config.
        let updated = storage
            .update_knowledge_base(
                kb_proj_a.id.clone(),
                KnowledgeBasePatch {
                    name: Some("Project A Handbook".to_owned()),
                    trash_retention_days: Some(60),
                    ..KnowledgeBasePatch::default()
                },
            )
            .await
            .expect("update kb");
        assert_eq!(updated.name, "Project A Handbook");
        assert_eq!(updated.trash_retention_days, 60);

        // Deleting KB cascades project_knowledge_bases rows.
        assert!(
            storage
                .delete_knowledge_base(kb_proj_a.id.clone())
                .await
                .expect("delete kb")
        );
        assert!(
            storage
                .list_project_mounted_kbs(proj_a.id.clone())
                .await
                .expect("list mounts after delete")
                .is_empty()
        );

        storage.shutdown().await.expect("shutdown");
    }
}
