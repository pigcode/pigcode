//! Canonical JSON-RPC 2.0 method names, role authorization, and request/response/notification payloads.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::{
    AcpProbeResult, AcpRegistryEntry, AgentAuthState, AgentAuthStatusResult, AgentDefaultsConfig,
    AgentFallbackNotice, AgentInstanceOption, AgentInstanceUsageSnapshot, AgentModelSelection,
    AgentVersionInfo, ApprovalDecision, AttachmentId, CapabilityChangeKind, CheckpointId,
    CheckpointSummary, CommandId, CommandReceipt, DelegatedTaskView, DeltaKind, DeviceId,
    DeviceRole, DeviceSummary, HostId, ImageAttachmentRef, McpDiscoveredFile, McpProbeSummary,
    McpServerEntry, McpServerScope, McpTransport, PendingRequestView, PermissionMode, ProjectId,
    ProjectSummary, QuestionAnswer, RequestActionState, RequestId, RunId, RunStatus, RunSummary,
    SkillDetail, SkillRef, SkillScope, SkillSummary, SubagentProfile, ThreadContextUsage,
    ThreadEvent, ThreadId, ThreadSummary, UsageInstanceBreakdown, UsageKpiSummary, UsageLogEntry,
    UsageLogSortBy, UsageModelBreakdown, UsageRange, UsageTimeBucket, WorktreeId, WorktreeSummary,
};
use crate::pairing::HandshakeStage;
use crate::relay::RelayApnsEnvironment;
use crate::rpc::ErrorCode;

/// Method names shared by both Desktop and Mobile clients.
pub mod shared {
    pub const HOST_STATUS: &str = "host.status";
    pub const RELAY_ACKNOWLEDGE: &str = "relay.acknowledge";
    pub const PROJECT_LIST: &str = "project.list";
    pub const THREAD_LIST: &str = "thread.list";
    pub const THREAD_LIST_SUBAGENTS: &str = "thread.listSubagents";
    pub const THREAD_DRAFT_OPTIONS: &str = "thread.draftOptions";
    pub const THREAD_CREATE: &str = "thread.create";
    pub const THREAD_UPDATE: &str = "thread.update";
    pub const THREAD_SUBSCRIBE: &str = "thread.subscribe";
    pub const THREAD_UNSUBSCRIBE: &str = "thread.unsubscribe";
    pub const THREAD_EVENTS: &str = "thread.events";
    pub const THREAD_REWIND: &str = "thread.rewind";
    pub const THREAD_FORK: &str = "thread.fork";
    pub const THREAD_COMPACT: &str = "thread.compact";
    pub const RUN_START: &str = "run.start";
    pub const RUN_INTERRUPT: &str = "run.interrupt";
    pub const RUN_STEER: &str = "run.steer";
    pub const COMMAND_RECEIPT: &str = "command.receipt";
    pub const REQUEST_DETAILS: &str = "request.details";
    pub const RUN_RESPOND_APPROVAL: &str = "run.respondApproval";
    pub const RUN_ANSWER_QUESTION: &str = "run.answerQuestion";
    pub const MCP_LIST: &str = "mcp.list";
    pub const SKILL_LIST: &str = "skill.list";
    pub const ATTACHMENT_UPLOAD: &str = "attachment.upload";
    pub const ATTACHMENT_READ: &str = "attachment.read";
    pub const PUSH_REGISTER: &str = "push.register";
    pub const PUSH_UNREGISTER: &str = "push.unregister";
    pub const TERMINAL_OPEN: &str = "terminal.open";
    pub const TERMINAL_WRITE: &str = "terminal.write";
    pub const TERMINAL_RESIZE: &str = "terminal.resize";
    pub const TERMINAL_CLOSE: &str = "terminal.close";
    pub const BOT_LIST: &str = "bot.list";
    pub const BOT_GET: &str = "bot.get";
    pub const BOT_TASK_LIST: &str = "bot.task.list";
    pub const BOT_TASK_CREATE: &str = "bot.task.create";
    pub const BOT_TASK_ARCHIVE: &str = "bot.task.archive";
    pub const BOT_ITEM_LIST: &str = "bot.item.list";
    pub const BOT_ITEM_ANSWER: &str = "bot.item.answer";
    pub const BOT_ITEM_SNOOZE: &str = "bot.item.snooze";
    pub const BOT_ROUTINE_LIST: &str = "bot.routine.list";
    pub const BOT_ROUTINE_RUN_NOW: &str = "bot.routine.runNow";
    pub const BOT_ROUTINE_TOGGLE: &str = "bot.routine.toggle";
    pub const BOT_ESTOP_GET: &str = "bot.estop.get";
    pub const BOT_ESTOP_SET: &str = "bot.estop.set";
    pub const BOT_LEARNING_LIST: &str = "bot.learning.list";
    pub const BOT_LEARNING_DECIDE: &str = "bot.learning.decide";
    pub const BOT_CONNECTOR_PAIRING_LIST: &str = "bot.connector.pairingList";
    pub const BOT_CONNECTOR_PAIRING_RESOLVE: &str = "bot.connector.pairingResolve";
    pub const BOT_CHANNEL_LIST: &str = "bot.channel.list";
    pub const BOT_CHANNEL_MESSAGES: &str = "bot.channel.messages";
    pub const BOT_CHANNEL_SEND: &str = "bot.channel.send";
    pub const BOT_TOPIC_NEW: &str = "bot.topic.new";
    pub const BOT_CHANNEL_RETRY: &str = "bot.channel.retry";
    pub const KB_LIST: &str = "kb.list";
    pub const KB_TREE: &str = "kb.tree";
    pub const KB_SUBSCRIBE: &str = "kb.subscribe";
    pub const KB_UNSUBSCRIBE: &str = "kb.unsubscribe";
    pub const KB_NOTE_READ: &str = "kb.note.read";
    pub const KB_NOTE_CREATE: &str = "kb.note.create";
    pub const KB_NOTE_UPDATE: &str = "kb.note.update";
    pub const KB_NOTE_RENAME: &str = "kb.note.rename";
    pub const KB_NOTE_DELETE: &str = "kb.note.delete";
    pub const KB_NOTE_RESTORE: &str = "kb.note.restore";
    pub const KB_TRASH_LIST: &str = "kb.trash.list";
    pub const KB_TRASH_PURGE: &str = "kb.trash.purge";
    pub const KB_HISTORY_LIST: &str = "kb.history.list";
    pub const KB_HISTORY_DIFF: &str = "kb.history.diff";
    pub const KB_HISTORY_RESTORE: &str = "kb.history.restore";
    pub const KB_SEARCH: &str = "kb.search";
    pub const KB_LINKS_BACKLINKS: &str = "kb.links.backlinks";
    pub const KB_LINKS_OUTLINKS: &str = "kb.links.outlinks";
    pub const KB_GRAPH_LOCAL: &str = "kb.graph.local";
    pub const KB_GRAPH_GLOBAL: &str = "kb.graph.global";
    pub const KB_TYPE_LIST: &str = "kb.type.list";
    pub const KB_TYPE_UPSERT: &str = "kb.type.upsert";
    pub const KB_TYPE_DELETE: &str = "kb.type.delete";
    pub const KB_VIEW_LIST: &str = "kb.view.list";
    pub const KB_VIEW_QUERY: &str = "kb.view.query";
    pub const KB_VIEW_UPSERT: &str = "kb.view.upsert";
    pub const KB_VIEW_DELETE: &str = "kb.view.delete";
    pub const KB_TEMPLATE_LIST: &str = "kb.template.list";
    pub const KB_TEMPLATE_APPLY: &str = "kb.template.apply";
    pub const KB_DAILY_OPEN: &str = "kb.daily.open";
    pub const KB_BOOKMARKS_LIST: &str = "kb.bookmarks.list";
    pub const KB_BOOKMARKS_SET: &str = "kb.bookmarks.set";
    pub const KB_CAPTURE: &str = "kb.capture";
    pub const KB_TASK_LIST: &str = "kb.task.list";
    pub const KB_TASK_SET_DUE: &str = "kb.task.setDue";
    pub const KB_TASK_SET_CHECKED: &str = "kb.task.setChecked";
    pub const KB_ASSET_UPLOAD_CHUNK: &str = "kb.asset.uploadChunk";
    pub const KB_ASSET_READ_CHUNK: &str = "kb.asset.readChunk";
    pub const KB_DISTILL_PREVIEW: &str = "kb.distill.preview";
    pub const KB_DISTILL_COMMIT: &str = "kb.distill.commit";
    pub const KB_ASK_STATUS: &str = "kb.ask.status";
    pub const KB_ASK_PREPARE: &str = "kb.ask.prepare";
    pub const KB_ASK_ANSWER: &str = "kb.ask.answer";
    pub const KB_ASK_OPEN: &str = "kb.ask.open";
    pub const KB_ASK_RELEASE: &str = "kb.ask.release";
    pub const KB_MANUAL_TARGETS: &str = "kb.manual.targets";
    pub const KB_MANUAL_OUTLINE: &str = "kb.manual.outline";
    pub const KB_MANUAL_REVIEW: &str = "kb.manual.review";
    pub const KB_MANUAL_COMMIT: &str = "kb.manual.commit";
    pub const KB_MANUAL_REVERT: &str = "kb.manual.revert";
    pub const KB_MANUAL_RELEASE: &str = "kb.manual.release";
    pub const KB_MANUAL_REFINE: &str = "kb.manual.refine";
    pub const KB_REVIEW_LIST: &str = "kb.review.list";
    pub const KB_REVIEW_VERIFY: &str = "kb.review.verify";
    pub const KB_REVIEW_REMOVE: &str = "kb.review.remove";
    pub const KB_REVIEW_CASE: &str = "kb.review.case";
    pub const KB_REVIEW_FILES: &str = "kb.review.files";
    pub const KB_BOARD_PAGE: &str = "kb.board.page";
}

/// Real-time server-to-client JSON-RPC notification method names.
pub mod notifications {
    pub const PROJECT_CHANGED: &str = "project.changed";
    pub const THREAD_CHANGED: &str = "thread.changed";
    pub const THREAD_EVENT: &str = "thread.event";
    pub const THREAD_DELTA: &str = "thread.delta";
    pub const THREAD_CONTEXT_USAGE: &str = "thread.contextUsage";
    pub const THREAD_REWOUND: &str = "thread.rewound";
    pub const REQUEST_PENDING: &str = "request.pending";
    pub const REQUEST_RESOLVED: &str = "request.resolved";
    pub const CAPABILITIES_CHANGED: &str = "capabilities.changed";
    pub const TERMINAL_OUTPUT: &str = "terminal.output";
    pub const TERMINAL_EXIT: &str = "terminal.exit";
    pub const BOT_CHANGED: &str = "bot.changed";
    pub const BOT_TASK_CHANGED: &str = "bot.task.changed";
    pub const BOT_ITEM_CHANGED: &str = "bot.item.changed";
    pub const BOT_ROUTINE_RUN_CHANGED: &str = "bot.routine.runChanged";
    pub const BOT_ESTOP_CHANGED: &str = "bot.estop.changed";
    pub const BOT_LEARNING_CHANGED: &str = "bot.learning.changed";
    pub const BOT_CONNECTOR_CHANGED: &str = "bot.connector.changed";
    pub const BOT_CONNECTOR_PAIRING_CHANGED: &str = "bot.connector.pairingChanged";
    pub const BOT_CHANNEL_CHANGED: &str = "bot.channel.changed";
    pub const BOT_CHANNEL_MESSAGE_APPENDED: &str = "bot.channel.messageAppended";
    pub const BOT_CHANNEL_DISPATCH_CHANGED: &str = "bot.channel.dispatchChanged";
    pub const KB_CHANGED: &str = "kb.changed";
    pub const KB_NOTE_CHANGED: &str = "kb.noteChanged";
    pub const KB_SCHEMA_CHANGED: &str = "kb.schemaChanged";
}

/// Desktop-only full-control method names (strictly rejected with `FORBIDDEN` for Mobile).
pub mod desktop_only {
    pub const PROJECT_ADD: &str = "project.add";
    pub const PROJECT_REMOVE: &str = "project.remove";
    pub const WORKTREE_LIST: &str = "worktree.list";
    pub const WORKTREE_CREATE: &str = "worktree.create";
    pub const WORKTREE_REMOVE: &str = "worktree.remove";
    pub const CHECKPOINT_LIST: &str = "checkpoint.list";
    pub const CHECKPOINT_CREATE: &str = "checkpoint.create";
    pub const CHECKPOINT_DIFF: &str = "checkpoint.diff";
    pub const CHECKPOINT_RESTORE: &str = "checkpoint.restore";
    pub const RELAY_VIEW: &str = "relay.view";
    pub const RELAY_TEST_AND_SAVE: &str = "relay.testAndSave";
    pub const RELAY_CLEAR: &str = "relay.clear";
    pub const PAIRING_VIEW: &str = "pairing.view";
    pub const PAIRING_START: &str = "pairing.start";
    pub const PAIRING_CONFIRM: &str = "pairing.confirm";
    pub const PAIRING_CANCEL: &str = "pairing.cancel";
    pub const DEVICES_LIST: &str = "devices.list";
    pub const DEVICES_REVOKE: &str = "devices.revoke";
    pub const HOST_SET_NAME: &str = "host.setName";
    pub const AGENT_LIST: &str = "agent.list";
    pub const AGENT_CONFIGURE: &str = "agent.configure";
    pub const MCP_UPSERT: &str = "mcp.upsert";
    pub const MCP_TOGGLE: &str = "mcp.toggle";
    pub const MCP_DELETE: &str = "mcp.delete";
    pub const MCP_PROBE: &str = "mcp.probe";
    pub const MCP_IMPORT: &str = "mcp.import";
    pub const SKILL_READ: &str = "skill.read";
    pub const SKILL_UPSERT: &str = "skill.upsert";
    pub const SKILL_TOGGLE: &str = "skill.toggle";
    pub const SKILL_DELETE: &str = "skill.delete";
    pub const SKILL_IMPORT: &str = "skill.import";
    pub const AGENT_DELETE: &str = "agent.delete";
    pub const AGENT_PROBE: &str = "agent.probe";
    pub const ACP_REGISTRY_LIST: &str = "acp.registry.list";
    pub const ACP_REGISTRY_INSTALL: &str = "acp.registry.install";
    pub const ACP_REGISTRY_UNINSTALL: &str = "acp.registry.uninstall";
    pub const AGENT_AUTH_START: &str = "agent.authStart";
    pub const AGENT_AUTH_STATUS: &str = "agent.authStatus";
    pub const AGENT_AUTH_RESPOND: &str = "agent.authRespond";
    pub const AGENT_AUTH_CANCEL: &str = "agent.authCancel";
    pub const AGENT_AUTH_LOGOUT: &str = "agent.authLogout";
    pub const AGENT_VERSION_CHECK: &str = "agent.versionCheck";
    pub const AGENT_VERSION_UPDATE: &str = "agent.versionUpdate";
    pub const AGENT_USAGE_CHECK: &str = "agent.usageCheck";
    pub const USAGE_SUMMARY: &str = "usage.summary";
    pub const AGENT_DEFAULTS_GET: &str = "agent.defaultsGet";
    pub const AGENT_DEFAULTS_SET: &str = "agent.defaultsSet";
    pub const BOT_CREATE: &str = "bot.create";
    pub const BOT_TERMINAL_OPEN: &str = "bot.terminal.open";
    pub const BOT_TASK_RENAME: &str = "bot.task.rename";
    pub const BOT_WORKSPACE_GET: &str = "bot.workspace.get";
    pub const BOT_UPDATE: &str = "bot.update";
    pub const BOT_DELETE: &str = "bot.delete";
    pub const BOT_SOUL_READ: &str = "bot.soul.read";
    pub const BOT_SOUL_WRITE: &str = "bot.soul.write";
    pub const BOT_MEMORY_READ: &str = "bot.memory.read";
    pub const BOT_MEMORY_WRITE: &str = "bot.memory.write";
    pub const BOT_ROUTINE_UPSERT: &str = "bot.routine.upsert";
    pub const BOT_ROUTINE_DELETE: &str = "bot.routine.delete";
    pub const HOST_DESKTOP_ACTIVITY: &str = "host.desktopActivity";
    pub const BOT_LEARNING_REVIEW: &str = "bot.learning.review";
    pub const BOT_LEARNING_CLEAR_GUARDS: &str = "bot.learning.clearGuards";
    pub const BOT_SKILL_LIST: &str = "bot.skill.list";
    pub const BOT_SKILL_DELETE: &str = "bot.skill.delete";
    pub const BOT_CONNECTOR_LIST: &str = "bot.connector.list";
    pub const BOT_CONNECTOR_UPSERT: &str = "bot.connector.upsert";
    pub const BOT_CONNECTOR_DELETE: &str = "bot.connector.delete";
    pub const BOT_CONNECTOR_TEST: &str = "bot.connector.test";
    pub const BOT_CONNECTOR_EVENTS: &str = "bot.connector.events";
    pub const BOT_CONNECTOR_DISPATCH_INBOUND: &str = "bot.connector.dispatchInbound";
    pub const BOT_CHANNEL_CREATE: &str = "bot.channel.create";
    pub const BOT_CHANNEL_UPDATE: &str = "bot.channel.update";
    pub const BOT_CHANNEL_DELETE: &str = "bot.channel.delete";
    pub const SUBAGENT_LIST: &str = "subagent.list";
    pub const SUBAGENT_UPSERT: &str = "subagent.upsert";
    pub const SUBAGENT_DELETE: &str = "subagent.delete";
    pub const AGENT_CATALOG: &str = "agent.catalog";
    pub const AGENT_CREATE: &str = "agent.create";
    pub const AGENT_RESET: &str = "agent.reset";
    pub const ACP_REGISTRY_PREPARE: &str = "acp.registry.prepare";
    pub const KB_CREATE: &str = "kb.create";
    pub const KB_REGISTER: &str = "kb.register";
    pub const KB_UNREGISTER: &str = "kb.unregister";
    pub const KB_CONFIGURE: &str = "kb.configure";
    pub const KB_MOUNT_PROJECT: &str = "kb.mountProject";
    pub const KB_UNMOUNT_PROJECT: &str = "kb.unmountProject";
    pub const KB_REINDEX: &str = "kb.reindex";
    pub const KB_IMPORT_EXTERNAL: &str = "kb.importExternal";
    pub const KB_ASK_INSTALL: &str = "kb.ask.install";
    pub const KB_SETUP_PREVIEW: &str = "kb.setup.preview";
    pub const KB_SETUP_CONFIRM: &str = "kb.setup.confirm";
}

/// Explicit Mobile RPC allowlist. Any Desktop-only method is rejected with [`ErrorCode::Forbidden`].
pub const MOBILE_ALLOWED_METHODS: &[&str] = &[
    shared::HOST_STATUS,
    shared::RELAY_ACKNOWLEDGE,
    shared::PROJECT_LIST,
    shared::THREAD_LIST,
    shared::THREAD_LIST_SUBAGENTS,
    shared::THREAD_DRAFT_OPTIONS,
    shared::THREAD_CREATE,
    shared::THREAD_UPDATE,
    shared::THREAD_SUBSCRIBE,
    shared::THREAD_UNSUBSCRIBE,
    shared::THREAD_EVENTS,
    shared::THREAD_REWIND,
    shared::THREAD_FORK,
    shared::THREAD_COMPACT,
    shared::RUN_START,
    shared::RUN_INTERRUPT,
    shared::RUN_STEER,
    shared::COMMAND_RECEIPT,
    shared::REQUEST_DETAILS,
    shared::RUN_RESPOND_APPROVAL,
    shared::RUN_ANSWER_QUESTION,
    shared::MCP_LIST,
    shared::SKILL_LIST,
    shared::ATTACHMENT_UPLOAD,
    shared::ATTACHMENT_READ,
    shared::PUSH_REGISTER,
    shared::PUSH_UNREGISTER,
    shared::TERMINAL_OPEN,
    shared::TERMINAL_WRITE,
    shared::TERMINAL_RESIZE,
    shared::TERMINAL_CLOSE,
    shared::BOT_LIST,
    shared::BOT_GET,
    shared::BOT_TASK_LIST,
    shared::BOT_TASK_CREATE,
    shared::BOT_TASK_ARCHIVE,
    shared::BOT_ITEM_LIST,
    shared::BOT_ITEM_ANSWER,
    shared::BOT_ITEM_SNOOZE,
    shared::BOT_ROUTINE_LIST,
    shared::BOT_ROUTINE_RUN_NOW,
    shared::BOT_ROUTINE_TOGGLE,
    shared::BOT_ESTOP_GET,
    shared::BOT_ESTOP_SET,
    shared::BOT_LEARNING_LIST,
    shared::BOT_LEARNING_DECIDE,
    shared::BOT_CONNECTOR_PAIRING_LIST,
    shared::BOT_CONNECTOR_PAIRING_RESOLVE,
    shared::BOT_CHANNEL_LIST,
    shared::BOT_CHANNEL_MESSAGES,
    shared::BOT_CHANNEL_SEND,
    shared::BOT_TOPIC_NEW,
    shared::BOT_CHANNEL_RETRY,
    shared::KB_LIST,
    shared::KB_TREE,
    shared::KB_SUBSCRIBE,
    shared::KB_UNSUBSCRIBE,
    shared::KB_NOTE_READ,
    shared::KB_NOTE_CREATE,
    shared::KB_NOTE_UPDATE,
    shared::KB_NOTE_RENAME,
    shared::KB_NOTE_DELETE,
    shared::KB_NOTE_RESTORE,
    shared::KB_TRASH_LIST,
    shared::KB_TRASH_PURGE,
    shared::KB_HISTORY_LIST,
    shared::KB_HISTORY_DIFF,
    shared::KB_HISTORY_RESTORE,
    shared::KB_SEARCH,
    shared::KB_LINKS_BACKLINKS,
    shared::KB_LINKS_OUTLINKS,
    shared::KB_GRAPH_LOCAL,
    shared::KB_GRAPH_GLOBAL,
    shared::KB_TYPE_LIST,
    shared::KB_TYPE_UPSERT,
    shared::KB_TYPE_DELETE,
    shared::KB_VIEW_LIST,
    shared::KB_VIEW_QUERY,
    shared::KB_VIEW_UPSERT,
    shared::KB_VIEW_DELETE,
    shared::KB_TEMPLATE_LIST,
    shared::KB_TEMPLATE_APPLY,
    shared::KB_DAILY_OPEN,
    shared::KB_BOOKMARKS_LIST,
    shared::KB_BOOKMARKS_SET,
    shared::KB_CAPTURE,
    shared::KB_TASK_LIST,
    shared::KB_TASK_SET_CHECKED,
    shared::KB_TASK_SET_DUE,
    shared::KB_ASSET_UPLOAD_CHUNK,
    shared::KB_ASSET_READ_CHUNK,
    shared::KB_DISTILL_PREVIEW,
    shared::KB_DISTILL_COMMIT,
    shared::KB_ASK_STATUS,
    shared::KB_ASK_PREPARE,
    shared::KB_ASK_ANSWER,
    shared::KB_ASK_OPEN,
    shared::KB_ASK_RELEASE,
    shared::KB_MANUAL_TARGETS,
    shared::KB_MANUAL_OUTLINE,
    shared::KB_MANUAL_REVIEW,
    shared::KB_MANUAL_COMMIT,
    shared::KB_MANUAL_REVERT,
    shared::KB_MANUAL_RELEASE,
    shared::KB_MANUAL_REFINE,
    shared::KB_REVIEW_LIST,
    shared::KB_REVIEW_VERIFY,
    shared::KB_REVIEW_REMOVE,
    shared::KB_REVIEW_CASE,
    shared::KB_REVIEW_FILES,
    shared::KB_BOARD_PAGE,
];

/// Full list of Desktop-only methods forbidden to Mobile clients.
pub const DESKTOP_ONLY_METHODS: &[&str] = &[
    desktop_only::PROJECT_ADD,
    desktop_only::PROJECT_REMOVE,
    desktop_only::WORKTREE_LIST,
    desktop_only::WORKTREE_CREATE,
    desktop_only::WORKTREE_REMOVE,
    desktop_only::CHECKPOINT_LIST,
    desktop_only::CHECKPOINT_CREATE,
    desktop_only::CHECKPOINT_DIFF,
    desktop_only::CHECKPOINT_RESTORE,
    desktop_only::RELAY_VIEW,
    desktop_only::RELAY_TEST_AND_SAVE,
    desktop_only::RELAY_CLEAR,
    desktop_only::PAIRING_VIEW,
    desktop_only::PAIRING_START,
    desktop_only::PAIRING_CONFIRM,
    desktop_only::PAIRING_CANCEL,
    desktop_only::DEVICES_LIST,
    desktop_only::DEVICES_REVOKE,
    desktop_only::HOST_SET_NAME,
    desktop_only::AGENT_LIST,
    desktop_only::AGENT_CONFIGURE,
    desktop_only::MCP_UPSERT,
    desktop_only::MCP_TOGGLE,
    desktop_only::MCP_DELETE,
    desktop_only::MCP_PROBE,
    desktop_only::MCP_IMPORT,
    desktop_only::SKILL_READ,
    desktop_only::SKILL_UPSERT,
    desktop_only::SKILL_TOGGLE,
    desktop_only::SKILL_DELETE,
    desktop_only::SKILL_IMPORT,
    desktop_only::AGENT_DELETE,
    desktop_only::AGENT_PROBE,
    desktop_only::ACP_REGISTRY_LIST,
    desktop_only::ACP_REGISTRY_INSTALL,
    desktop_only::ACP_REGISTRY_UNINSTALL,
    desktop_only::AGENT_AUTH_START,
    desktop_only::AGENT_AUTH_STATUS,
    desktop_only::AGENT_AUTH_RESPOND,
    desktop_only::AGENT_AUTH_CANCEL,
    desktop_only::AGENT_AUTH_LOGOUT,
    desktop_only::AGENT_VERSION_CHECK,
    desktop_only::AGENT_VERSION_UPDATE,
    desktop_only::AGENT_USAGE_CHECK,
    desktop_only::USAGE_SUMMARY,
    desktop_only::AGENT_DEFAULTS_GET,
    desktop_only::AGENT_DEFAULTS_SET,
    desktop_only::BOT_CREATE,
    desktop_only::BOT_TERMINAL_OPEN,
    desktop_only::BOT_TASK_RENAME,
    desktop_only::BOT_WORKSPACE_GET,
    desktop_only::BOT_UPDATE,
    desktop_only::BOT_DELETE,
    desktop_only::BOT_SOUL_READ,
    desktop_only::BOT_SOUL_WRITE,
    desktop_only::BOT_MEMORY_READ,
    desktop_only::BOT_MEMORY_WRITE,
    desktop_only::BOT_ROUTINE_UPSERT,
    desktop_only::BOT_ROUTINE_DELETE,
    desktop_only::HOST_DESKTOP_ACTIVITY,
    desktop_only::BOT_LEARNING_REVIEW,
    desktop_only::BOT_LEARNING_CLEAR_GUARDS,
    desktop_only::BOT_SKILL_LIST,
    desktop_only::BOT_SKILL_DELETE,
    desktop_only::BOT_CONNECTOR_LIST,
    desktop_only::BOT_CONNECTOR_UPSERT,
    desktop_only::BOT_CONNECTOR_DELETE,
    desktop_only::BOT_CONNECTOR_TEST,
    desktop_only::BOT_CONNECTOR_EVENTS,
    desktop_only::BOT_CONNECTOR_DISPATCH_INBOUND,
    desktop_only::BOT_CHANNEL_CREATE,
    desktop_only::BOT_CHANNEL_UPDATE,
    desktop_only::BOT_CHANNEL_DELETE,
    desktop_only::SUBAGENT_LIST,
    desktop_only::SUBAGENT_UPSERT,
    desktop_only::SUBAGENT_DELETE,
    desktop_only::AGENT_CATALOG,
    desktop_only::AGENT_CREATE,
    desktop_only::AGENT_RESET,
    desktop_only::ACP_REGISTRY_PREPARE,
    desktop_only::KB_CREATE,
    desktop_only::KB_REGISTER,
    desktop_only::KB_UNREGISTER,
    desktop_only::KB_CONFIGURE,
    desktop_only::KB_MOUNT_PROJECT,
    desktop_only::KB_UNMOUNT_PROJECT,
    desktop_only::KB_REINDEX,
    desktop_only::KB_IMPORT_EXTERNAL,
    desktop_only::KB_ASK_INSTALL,
    desktop_only::KB_SETUP_PREVIEW,
    desktop_only::KB_SETUP_CONFIRM,
];

/// Extension namespaces reserved in `session.welcome.capabilities` / `extensions` for M2+.
pub const RESERVED_EXTENSION_NAMESPACES: &[&str] = &[
    "terminal",
    "push.apns",
    "workbench",
    "attachments",
    "queue",
    "mcp",
    "skills",
    "acp.registry",
    "browser",
    "computer-use",
    "bots",
    "kb",
];

/// Checks whether a given [`DeviceRole`] is authorized to invoke `method`.
pub fn authorize_method(role: DeviceRole, method: &str) -> Result<(), ErrorCode> {
    if MOBILE_ALLOWED_METHODS.contains(&method) {
        return Ok(());
    }
    if DESKTOP_ONLY_METHODS.contains(&method) {
        return match role {
            DeviceRole::Desktop => Ok(()),
            DeviceRole::Mobile => Err(ErrorCode::Forbidden),
        };
    }
    Err(ErrorCode::MethodNotFound)
}

/// Convenience boolean wrapper around [`authorize_method`].
#[must_use]
pub fn is_method_allowed(role: DeviceRole, method: &str) -> bool {
    authorize_method(role, method).is_ok()
}

// ---------------------------------------------------------------------------
// Shared RPC Payloads (Desktop + Mobile)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HostStatusResult {
    pub host_id: HostId,
    pub host_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<DeviceId>,
    pub runtime: String,
    pub protocol_version: u32,
    pub active_runs: u32,
    pub pending_requests: u32,
    #[serde(default)]
    pub apns_enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apns_environments: Vec<RelayApnsEnvironment>,
    #[serde(default)]
    pub remote_terminal_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelayAcknowledgeParams {
    pub relay_revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelayAcknowledgeResult {
    pub acknowledged: bool,
    pub relay_revision: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectListResult {
    pub projects: Vec<ProjectSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_archived: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadListResult {
    pub threads: Vec<ThreadSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadListSubagentsParams {
    pub thread_id: ThreadId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadListSubagentsResult {
    pub tasks: Vec<DelegatedTaskView>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadDraftOptionsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadDraftOptionsResult {
    pub instances: Vec<AgentInstanceOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_notice: Option<AgentFallbackNotice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadCreateParams {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kb_refs: Vec<crate::kb::KbTurnRef>,
    pub command_id: CommandId,
    pub project_id: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<WorktreeId>,
    pub instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub permission_mode: PermissionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_mode: Option<bool>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_ids: Vec<AttachmentId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_refs: Vec<SkillRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadCreateResult {
    pub receipt: CommandReceipt,
    pub thread: ThreadSummary,
    pub run_id: RunId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadUpdateParams {
    pub thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadUpdateResult {
    pub thread: ThreadSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSubscribeParams {
    pub thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSubscribeResult {
    pub events: Vec<ThreadEvent>,
    pub latest_seq: u64,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_run: Option<RunSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_usage: Option<ThreadContextUsage>,
    /// Current thread metadata, including whether a thread opened directly is archived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<ThreadSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadUnsubscribeParams {
    pub thread_id: ThreadId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadUnsubscribeResult {
    pub unsubscribed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadEventsParams {
    pub thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadEventsResult {
    pub events: Vec<ThreadEvent>,
    pub latest_seq: u64,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunStartParams {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kb_refs: Vec<crate::kb::KbTurnRef>,
    pub command_id: CommandId,
    pub thread_id: ThreadId,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_ids: Vec<AttachmentId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_refs: Vec<SkillRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunStartResult {
    pub receipt: CommandReceipt,
    pub run_id: RunId,
    pub status: RunStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunInterruptParams {
    pub thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunInterruptResult {
    pub interrupted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRewindParams {
    pub thread_id: ThreadId,
    pub before_seq: u64,
    #[serde(default)]
    pub restore_code: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<CheckpointId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRewindResult {
    pub rewound: bool,
    pub removed_events: u64,
    pub code_restored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_checkpoint_id: Option<CheckpointId>,
    pub latest_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadForkParams {
    pub thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadForkResult {
    pub thread: ThreadSummary,
    pub copied_events: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadCompactParams {
    pub thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadCompactResult {
    pub compacted: bool,
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_tokens: Option<u64>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunSteerParams {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kb_refs: Vec<crate::kb::KbTurnRef>,
    pub thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_ids: Vec<AttachmentId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_refs: Vec<SkillRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunSteerResult {
    pub steered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CommandReceiptParams {
    pub command_id: CommandId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CommandReceiptResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<CommandReceipt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RequestDetailsParams {
    pub request_id: RequestId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RequestDetailsResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<PendingRequestView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunRespondApprovalParams {
    pub request_id: RequestId,
    pub decision: ApprovalDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunRespondApprovalResult {
    pub state: RequestActionState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunAnswerQuestionParams {
    pub request_id: RequestId,
    pub answers: Vec<QuestionAnswer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunAnswerQuestionResult {
    pub state: RequestActionState,
}

// ---------------------------------------------------------------------------
// Real-Time Notification Payloads
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectChangedParams {
    pub project: ProjectSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadChangedParams {
    pub thread: ThreadSummary,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadEventParams {
    pub event: ThreadEvent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadDeltaParams {
    pub thread_id: ThreadId,
    pub run_id: RunId,
    pub revision: u64,
    pub kind: DeltaKind,
    pub delta: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadContextUsageParams {
    pub thread_id: ThreadId,
    pub usage: ThreadContextUsage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRewoundParams {
    pub thread_id: ThreadId,
    pub before_seq: u64,
    pub latest_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RequestPendingParams {
    pub request: PendingRequestView,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RequestResolvedParams {
    pub request_id: RequestId,
    pub thread_id: ThreadId,
    pub run_id: RunId,
    pub state: RequestActionState,
}

// ---------------------------------------------------------------------------
// Desktop-Only Full-Control Payloads
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectAddParams {
    pub root_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectAddResult {
    pub project: ProjectSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRemoveParams {
    pub project_id: ProjectId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRemoveResult {
    pub removed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeListParams {
    pub project_id: ProjectId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeListResult {
    pub worktrees: Vec<WorktreeSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeCreateParams {
    pub project_id: ProjectId,
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<ThreadId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeCreateResult {
    pub worktree: WorktreeSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeRemoveParams {
    pub worktree_id: WorktreeId,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeRemoveResult {
    pub removed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointListParams {
    pub thread_id: ThreadId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointListResult {
    pub checkpoints: Vec<CheckpointSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointCreateParams {
    pub thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointCreateResult {
    pub checkpoint: CheckpointSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointDiffParams {
    pub thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_checkpoint_id: Option<CheckpointId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_checkpoint_id: Option<CheckpointId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_bytes: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointDiffResult {
    pub patch: String,
    pub changed_paths: Vec<String>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointRestoreParams {
    pub thread_id: ThreadId,
    pub checkpoint_id: CheckpointId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointRestoreResult {
    pub restored: bool,
    pub checkpoint_id: CheckpointId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelayViewResult {
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_revision: Option<String>,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelayTestAndSaveParams {
    pub relay_url: String,
    pub relay_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelayTestAndSaveResult {
    pub saved: bool,
    pub relay_url: String,
    pub relay_revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelayClearResult {
    pub cleared: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairingStartParams {
    pub role: DeviceRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairingStartResult {
    pub session_id: String,
    pub role: DeviceRole,
    pub expires_at: i64,
    pub payload_json: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_uri: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairingConfirmParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub verification_code: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairingConfirmResult {
    pub approved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<DeviceSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairingCancelParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairingCancelResult {
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairingViewResult {
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<DeviceRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<HandshakeStage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DevicesListResult {
    pub devices: Vec<DeviceSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DevicesRevokeParams {
    pub device_id: DeviceId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DevicesRevokeResult {
    pub revoked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HostSetNameParams {
    pub host_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HostSetNameResult {
    pub host_name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentListResult {
    pub instances: Vec<AgentInstanceOption>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentConfigureParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub config: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentConfigureResult {
    pub instance: AgentInstanceOption,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentUploadParams {
    pub data_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<ThreadId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentUploadResult {
    pub attachment: ImageAttachmentRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentReadParams {
    pub attachment_id: AttachmentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<ThreadId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentReadResult {
    pub attachment: ImageAttachmentRef,
    pub mime_type: String,
    pub data_base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitiesChangedParams {
    pub kind: CapabilityChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpListResult {
    pub servers: Vec<McpServerEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discovered_files: Vec<McpDiscoveredFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpUpsertParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub scope: McpServerScope,
    pub transport: McpTransport,
    /// Sensitive env entries sealed into `local:v1:` on the Host. Empty string clears an existing
    /// key; omitted keys keep their previously sealed value.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secret_env: BTreeMap<String, String>,
    /// Sensitive HTTP/SSE header entries sealed into `local:v1:` on the Host.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secret_headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_allowlist: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpUpsertResult {
    pub server: McpServerEntry,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpToggleParams {
    pub id: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpToggleResult {
    pub server: McpServerEntry,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpDeleteParams {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpDeleteResult {
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpProbeParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpProbeResult {
    pub id: String,
    pub probe: McpProbeSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpImportParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_json: Option<String>,
    pub scope: McpServerScope,
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpImportResult {
    pub imported: Vec<McpServerEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}

// ---------------------------------------------------------------------------
// Slice 2: Skills Payloads (RFC 05 §3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillListResult {
    pub skills: Vec<SkillSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillReadParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillReadResult {
    pub skill: SkillDetail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillUpsertParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub slug: String,
    pub scope: SkillScope,
    pub name: String,
    pub description: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillUpsertResult {
    pub skill: SkillSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillToggleParams {
    pub id: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillToggleResult {
    pub skill: SkillSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillDeleteParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillDeleteResult {
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillImportParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_skill_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    pub target_scope: SkillScope,
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillImportResult {
    pub skill: SkillSummary,
}

// ---------------------------------------------------------------------------
// Slice 3: Custom ACP Lifecycle & Official ACP Registry Payloads (RFC 05 §4)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentDeleteParams {
    pub instance_id: String,
    #[serde(default)]
    pub remove_registry_files: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentDeleteResult {
    pub deleted: bool,
    #[serde(default)]
    pub removed_registry_files: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentProbeParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_config: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentProbeResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub probe: AcpProbeResult,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryListParams {
    #[serde(default)]
    pub force_refresh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryListResult {
    pub fetched_at_ms: i64,
    pub from_cache: bool,
    pub host_platform: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    pub entries: Vec<AcpRegistryEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryInstallParams {
    pub registry_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryInstallResult {
    pub instance: AgentInstanceOption,
    pub probe: AcpProbeResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryUninstallParams {
    pub instance_id: String,
    pub remove_files: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryUninstallResult {
    pub uninstalled: bool,
    pub removed_files: bool,
}

// ---------------------------------------------------------------------------
// Per-Instance Agent Authentication Payloads (Desktop-only)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentAuthStartParams {
    pub instance_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentAuthStatusParams {
    pub login_session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentAuthRespondParams {
    pub login_session_id: String,
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentAuthCancelParams {
    pub login_session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentAuthCancelResult {
    pub login_session_id: String,
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentAuthLogoutParams {
    pub instance_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentAuthLogoutResult {
    pub instance_id: String,
    pub logged_out: bool,
    pub auth_state: AgentAuthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_summary: Option<String>,
}

/// Alias ensuring [`AgentAuthStatusResult`] is also reachable from `methods`.
pub type AgentAuthStartResult = AgentAuthStatusResult;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentVersionCheckParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub force_refresh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentVersionCheckResult {
    pub versions: BTreeMap<String, AgentVersionInfo>,
    pub checked_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentVersionUpdateParams {
    pub instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentVersionUpdateResult {
    pub instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_version: Option<String>,
    pub updated: bool,
    pub message: String,
    pub version_info: AgentVersionInfo,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentUsageCheckParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub force_refresh: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentUsageCheckResult {
    pub usage: BTreeMap<String, AgentInstanceUsageSnapshot>,
    pub checked_at_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummaryParams {
    #[serde(default)]
    pub range: UsageRange,
    /// Custom inclusive range start in Unix epoch milliseconds (used when `range == Custom`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_ms: Option<i64>,
    /// Custom exclusive range end in Unix epoch milliseconds (used when `range == Custom`; `None` means now).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Optional case-insensitive search substring matched against model, session ID, request ID, or instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default)]
    pub sort_by: UsageLogSortBy,
    /// Zero-based page index for `recent_logs`.
    #[serde(default)]
    pub page: u32,
    /// Page size for `recent_logs` (`0` uses the server default of `25`; clamped to `1..=100`).
    #[serde(default)]
    pub page_size: u32,
    #[serde(default)]
    pub force_sync: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummaryResult {
    pub range: UsageRange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_start_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_end_ms: Option<i64>,
    pub kpis: UsageKpiSummary,
    #[serde(default)]
    pub buckets: Vec<UsageTimeBucket>,
    #[serde(default)]
    pub by_instance: Vec<UsageInstanceBreakdown>,
    #[serde(default)]
    pub by_model: Vec<UsageModelBreakdown>,
    #[serde(default)]
    pub recent_logs: Vec<UsageLogEntry>,
    /// Total number of filtered request logs across all pages.
    #[serde(default)]
    pub total_log_count: u64,
    #[serde(default)]
    pub page: u32,
    #[serde(default)]
    pub page_size: u32,
    #[serde(default)]
    pub available_models: Vec<String>,
    pub synced_at_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentDefaultsGetResult {
    pub defaults: AgentDefaultsConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectAgentAvailability {
    pub project_id: ProjectId,
    pub instance_id: String,
    /// None removes this one override and follows the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentDefaultsSetParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_availability: Option<ProjectAgentAvailability>,
    /// When `Some(inner)`, replaces global `defaultSelection` (`Some(None)` clears it).
    #[serde(
        default,
        deserialize_with = "crate::domain::deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub default_selection: Option<Option<AgentModelSelection>>,
    /// When `Some(inner)`, replaces global `fallbackSelection` (`Some(None)` clears it).
    #[serde(
        default,
        deserialize_with = "crate::domain::deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub fallback_selection: Option<Option<AgentModelSelection>>,
    /// When `Some(project_id)`, updates or clears (`project_selection = None`) that project's override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_selection: Option<AgentModelSelection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentDefaultsSetResult {
    pub defaults: AgentDefaultsConfig,
}

// ---------------------------------------------------------------------------
// APNs Push Registration & Mobile Remote Terminal Payloads (Shared)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PushRegisterParams {
    pub device_token: String,
    pub environment: RelayApnsEnvironment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_approvals: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_run_completed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_run_failed: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PushRegisterResult {
    pub registered: bool,
    pub apns_enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environments: Vec<RelayApnsEnvironment>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PushUnregisterParams {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PushUnregisterResult {
    pub unregistered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TerminalOpenParams {
    pub project_id: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<WorktreeId>,
    pub cols: u16,
    pub rows: u16,
}

/// A desktop viewer opening a terminal in a particular assistant topic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotTerminalOpenParams {
    pub bot_id: crate::BotId,
    pub thread_id: ThreadId,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TerminalOpenResult {
    pub session_id: String,
    pub project_id: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<WorktreeId>,
    pub cwd_label: String,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TerminalWriteParams {
    pub session_id: String,
    pub data: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TerminalWriteResult {
    pub accepted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TerminalResizeParams {
    pub session_id: String,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TerminalResizeResult {
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TerminalCloseParams {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TerminalCloseResult {
    pub closed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TerminalOutputNotification {
    pub session_id: String,
    pub data: String,
    pub seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubagentListResult {
    pub profiles: Vec<SubagentProfile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubagentUpsertParams {
    pub profile: SubagentProfile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubagentUpsertResult {
    pub profile: SubagentProfile,
    pub profiles: Vec<SubagentProfile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubagentDeleteParams {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubagentDeleteResult {
    pub removed: bool,
    pub profiles: Vec<SubagentProfile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TerminalExitNotification {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

mod agent_catalog;
pub use agent_catalog::*;
// Re-export Knowledge Base RPC params, results, and notification payloads from `crate::kb`.
pub use crate::kb::{
    KbAssetReadChunkParams, KbAssetReadChunkResult, KbAssetUploadChunkParams,
    KbAssetUploadChunkResult, KbBookmarksListParams, KbBookmarksListResult, KbBookmarksSetParams,
    KbBookmarksSetResult, KbCaptureParams, KbCaptureResult, KbChangedParams, KbConfigureParams,
    KbConfigureResult, KbCreateParams, KbCreateResult, KbDailyOpenParams, KbDailyOpenResult,
    KbDistillCommitParams, KbDistillCommitResult, KbDistillPreviewParams, KbDistillPreviewResult,
    KbGraphGlobalParams, KbGraphLocalParams, KbGraphResult, KbHistoryDiffParams,
    KbHistoryDiffResult, KbHistoryListParams, KbHistoryListResult, KbHistoryRestoreParams,
    KbHistoryRestoreResult, KbImportExternalParams, KbImportExternalResult, KbLinksBacklinksParams,
    KbLinksBacklinksResult, KbLinksOutlinksParams, KbLinksOutlinksResult, KbListParams,
    KbListResult, KbMountProjectParams, KbMountProjectResult, KbNoteChangedParams,
    KbNoteCreateParams, KbNoteCreateResult, KbNoteDeleteParams, KbNoteDeleteResult,
    KbNoteReadParams, KbNoteReadResult, KbNoteRenameParams, KbNoteRenameResult,
    KbNoteRestoreParams, KbNoteRestoreResult, KbNoteUpdateParams, KbNoteUpdateResult,
    KbRegisterParams, KbRegisterResult, KbReindexParams, KbReindexResult, KbSchemaChangedParams,
    KbSearchParams, KbSearchResult, KbSubscribeParams, KbSubscribeResult, KbTaskListParams,
    KbTaskListResult, KbTaskSetCheckedParams, KbTaskSetCheckedResult, KbTaskSetDueParams,
    KbTemplateApplyParams, KbTemplateApplyResult, KbTemplateListParams, KbTemplateListResult,
    KbTrashListParams, KbTrashListResult, KbTrashPurgeParams, KbTrashPurgeResult, KbTreeParams,
    KbTreeResult, KbTypeDeleteParams, KbTypeDeleteResult, KbTypeListParams, KbTypeListResult,
    KbTypeUpsertParams, KbTypeUpsertResult, KbUnmountProjectParams, KbUnmountProjectResult,
    KbUnregisterParams, KbUnregisterResult, KbUnsubscribeParams, KbUnsubscribeResult,
    KbViewDeleteParams, KbViewDeleteResult, KbViewListParams, KbViewListResult, KbViewQueryParams,
    KbViewQueryResult, KbViewUpsertParams, KbViewUpsertResult,
};
