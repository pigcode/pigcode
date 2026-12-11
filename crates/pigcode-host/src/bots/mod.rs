//! Host-side Pigcode Bots subsystems: `BotHome` filesystem layout, `SOUL.md`/`MEMORY.md`/Journal
//! documents, fail-safe global `ESTOP` sentinel, zero-dependency cron/interval/once scheduler
//! parser, and per-Bot initiator-aware policy engine.

pub mod channels;
pub mod connectors;
pub mod cron;
pub mod estop;
pub mod home;
pub mod learning;
pub mod mcp_tools;
pub mod policy;
pub mod routine_scheduler;
pub mod service;
pub mod tool_relay;
mod topic_title;
pub mod webhook_server;

pub(crate) mod approvals;

use std::path::PathBuf;

use pigcode_protocol::{BotId, ErrorCode};
use thiserror::Error;

use crate::agents::scheduler::SchedulerError;
use crate::config::ConfigError;
use crate::git::GitError;
use crate::storage::StorageError;

pub use cron::{
    CronExpr, MAX_ENABLED_ROUTINES_PER_BOT, MAX_ROUTINE_INTERVAL_SECS,
    MIN_BOT_ROUTINE_INTERVAL_SECS, MIN_OWNER_ROUTINE_INTERVAL_SECS, compute_next_run,
    parse_timezone_offset, validate_routine_schedule,
};
pub use estop::{ESTOP_FILE_NAME, EstopController, MAX_ESTOP_REASON_BYTES};
pub use home::{
    BOT_MANIFEST_SCHEMA_VERSION, BotHome, BotManifest, MAX_BOT_SLUG_LEN, MAX_DOC_READ_BYTES,
    MAX_MANIFEST_BYTES, MAX_MEMORY_BYTES, MAX_MEMORY_LINES, MAX_MEMORY_SEARCH_HITS, MAX_SOUL_BYTES,
    MAX_TOPIC_MEMORY_BYTES, MAX_TOPIC_SLUG_LEN, MemorySearchHit, slugify_bot_name,
    validate_bot_slug, validate_topic_slug,
};
pub use mcp_tools::{
    BUILTIN_BOT_TOOL_NAMES, MAX_BOT_MCP_SCHEMA_BYTES, MAX_BOT_MCP_TOOL_COUNT,
    builtin_bot_tool_descriptors, register_builtin_bot_tools, unregister_builtin_bot_tools,
};
pub use policy::{
    BotPolicySnapshot, ExternalIrreversibleCategory, MAX_REVIEWABLE_APPROVAL_CHARS,
    MAX_REVIEWABLE_APPROVAL_LINES, PolicyAction, PolicyEvaluation, PolicyOutcome,
    classify_external_tool_verb, is_path_under, is_reviewable_approval_payload,
    widens_bot_permission,
};
pub use routine_scheduler::{
    BotRoutineScheduler, LegacyScheduleMigrationReport, RoutineSchedulerConfig,
    migrate_legacy_desktop_schedules,
};
pub use service::{
    BotAgentResolver, BotItemAskParams, BotRunRequest, BotService, BotTaskStartParams,
    ResolvedBotAgentInstance, StartedBotRun,
};
pub use tool_relay::{
    BOT_TOOL_CATALOG_SERVER_NAME, BOT_TOOL_CATALOG_SLUG, BOT_TOOL_RELAY_PREFIX, glob_matches_ci,
    grants_allow_builtin_tool, grants_allow_server, grants_allow_tool, parse_bot_tool_grants,
};
pub use webhook_server::BotWebhookServer;

fn format_estop_reason(reason: Option<&str>) -> String {
    match reason.map(str::trim).filter(|s| !s.is_empty()) {
        Some(detail) => format!(": {detail}"),
        None => String::new(),
    }
}

/// Canonical error type returned by Host-side Bot subsystems.
#[derive(Debug, Error)]
pub enum BotError {
    #[error("bot storage error: {0}")]
    Storage(#[from] StorageError),

    #[error("bot scheduler error: {0}")]
    Scheduler(#[from] SchedulerError),

    #[error("bot git error: {0}")]
    Git(#[from] GitError),

    #[error("bot configuration error: {0}")]
    Config(#[from] ConfigError),

    #[error("bot filesystem I/O error at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("参数无效: {0}")]
    InvalidInput(String),

    #[error("未找到目标资源: {0}")]
    NotFound(String),

    #[error("操作冲突: {0}")]
    Conflict(String),

    #[error("当前请求暂不可用，请稍后重试: {0}")]
    RetryLater(String),

    #[error("操作被拒绝: {0}")]
    Forbidden(String),

    #[error("全局急停 (ESTOP) 已开启{}", format_estop_reason(.0.as_deref()))]
    EstopEngaged(Option<String>),

    #[error(
        "bot home ownership mismatch for slug `{slug}`: expected `{}`, found `{}`",
        expected.0,
        found.as_deref().unwrap_or("<missing>")
    )]
    OwnershipMismatch {
        slug: String,
        expected: BotId,
        found: Option<String>,
    },
}

impl BotError {
    /// Maps this error onto the canonical wire [`ErrorCode`].
    #[must_use]
    pub const fn to_error_code(&self) -> ErrorCode {
        match self {
            Self::Storage(err) => err.to_error_code(),
            Self::Scheduler(err) => err.to_error_code(),
            Self::Git(err) => err.error_code(),
            Self::Config(_) | Self::Io { .. } => ErrorCode::InternalError,
            Self::InvalidInput(_) => ErrorCode::InvalidParams,
            Self::NotFound(_) => ErrorCode::NotFound,
            Self::Conflict(_)
            | Self::RetryLater(_)
            | Self::EstopEngaged(_)
            | Self::OwnershipMismatch { .. } => ErrorCode::Conflict,
            Self::Forbidden(_) => ErrorCode::Forbidden,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_error_maps_to_expected_error_codes() {
        assert_eq!(
            BotError::Storage(StorageError::NotFound {
                entity: "bot",
                id: "bot_1".into(),
            })
            .to_error_code(),
            ErrorCode::NotFound
        );
        assert_eq!(
            BotError::Config(ConfigError::EmptyProfileDir).to_error_code(),
            ErrorCode::InternalError
        );
        assert_eq!(
            BotError::Io {
                path: PathBuf::from("/tmp/x"),
                source: std::io::Error::other("boom"),
            }
            .to_error_code(),
            ErrorCode::InternalError
        );
        assert_eq!(
            BotError::InvalidInput("bad slug".into()).to_error_code(),
            ErrorCode::InvalidParams
        );
        assert_eq!(
            BotError::NotFound("bot_1".into()).to_error_code(),
            ErrorCode::NotFound
        );
        assert_eq!(
            BotError::Conflict("already exists".into()).to_error_code(),
            ErrorCode::Conflict
        );
        assert_eq!(
            BotError::Forbidden("symlink escape".into()).to_error_code(),
            ErrorCode::Forbidden
        );
        assert_eq!(
            BotError::EstopEngaged(Some("manual".into())).to_error_code(),
            ErrorCode::Conflict
        );
        assert_eq!(
            BotError::OwnershipMismatch {
                slug: "watch".into(),
                expected: BotId("bot_a".into()),
                found: Some("bot_b".into()),
            }
            .to_error_code(),
            ErrorCode::Conflict
        );
        assert_eq!(
            BotError::Scheduler(SchedulerError::AdapterNotFound {
                agent_id: "missing".into(),
            })
            .to_error_code(),
            ErrorCode::AgentUnavailable
        );
        assert_eq!(
            BotError::Git(GitError::InvalidBranchName {
                name: "bad..branch".into(),
                reason: "contains ..".into(),
            })
            .to_error_code(),
            ErrorCode::GitInvalidBranchName
        );
    }
}
