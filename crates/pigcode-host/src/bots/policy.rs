//! Per-Bot 4-setting initiator-aware policy engine, path containment guard, external
//! irreversible tool classifier (first-verb rule), anti-truncation reviewable cap, and audit
//! event builder.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};

use pigcode_protocol::{
    BotExternalActionPolicy, BotId, BotPermissionLevel, BotUnattendedPolicy, InitiatorKind, RunId,
};

use crate::storage::{BotRecord, NewBotAuditEvent};

/// Maximum character count allowed in an inline approval prompt without forcing an expandable
/// full-payload viewer (CopilotKit `desktop_host_access.rs` anti-truncation invariant).
pub const MAX_REVIEWABLE_APPROVAL_CHARS: usize = 2_000;

/// Maximum line count allowed in an inline approval prompt without forcing an expandable
/// full-payload viewer.
pub const MAX_REVIEWABLE_APPROVAL_LINES: usize = 24;

/// Maximum single-line character length retained in `bot_audit_events.target_summary`.
const MAX_AUDIT_TARGET_SUMMARY_CHARS: usize = 256;

/// Maximum single-line character length retained in `bot_audit_events.tool_name`.
const MAX_AUDIT_TOOL_NAME_CHARS: usize = 128;

/// Maximum single-line character length retained in `bot_audit_events.reason`.
const MAX_AUDIT_REASON_CHARS: usize = 512;

/// Upper bound on raw characters scanned per audit field to guarantee bounded work even on huge
/// command strings.
const MAX_AUDIT_RAW_SCAN_CHARS: usize = 16_384;

/// Upper bound on collapsed single-line characters passed into inline secret redaction before
/// truncating to the target field width.
const MAX_AUDIT_COLLAPSED_SCAN_CHARS: usize = 4_096;

/// Maximum symlink hops followed while resolving paths for containment checks (above Linux
/// `SYMLOOP_MAX = 40`). Exceeding this cap fails closed.
const MAX_SYMLINK_HOPS: usize = 48;

/// Returns `true` iff `text` fits within the inline reviewable approval ceiling
/// (`<= 2,000` Unicode scalar values and `<= 24` lines) so callers never silently truncate
/// approval payloads.
#[must_use]
pub fn is_reviewable_approval_payload(text: &str) -> bool {
    text.chars().take(MAX_REVIEWABLE_APPROVAL_CHARS + 1).count() <= MAX_REVIEWABLE_APPROVAL_CHARS
        && text.lines().take(MAX_REVIEWABLE_APPROVAL_LINES + 1).count()
            <= MAX_REVIEWABLE_APPROVAL_LINES
}

/// Returns `true` iff changing a Bot's permission level from `from` to `to` widens its authority
/// (`Workspace < Ask < Full`), indicating that Desktop UI should request secondary confirmation.
#[must_use]
pub const fn widens_bot_permission(from: BotPermissionLevel, to: BotPermissionLevel) -> bool {
    permission_level_rank(to) > permission_level_rank(from)
}

const fn permission_level_rank(level: BotPermissionLevel) -> u8 {
    match level {
        BotPermissionLevel::Workspace => 0,
        BotPermissionLevel::Ask => 1,
        BotPermissionLevel::Full => 2,
    }
}

/// The 6 categories of external irreversible actions guarded by `external_action_policy` even when
/// a Bot runs at `BotPermissionLevel::Full`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExternalIrreversibleCategory {
    Payment,
    SecurityOrCredentialChange,
    ExternalDelete,
    ExternalSendToOther,
    PermissionOrShareChange,
    PublicPublish,
}

impl ExternalIrreversibleCategory {
    /// Canonical kebab-case identifier used in policy reasons and audit records.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Payment => "payment",
            Self::SecurityOrCredentialChange => "security-or-credential-change",
            Self::ExternalDelete => "external-delete",
            Self::ExternalSendToOther => "external-send-to-other",
            Self::PermissionOrShareChange => "permission-or-share-change",
            Self::PublicPublish => "public-publish",
        }
    }
}

/// Concrete host or external action evaluated by [`BotPolicySnapshot::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyAction {
    ReadOnly {
        target: String,
    },
    WorkspaceWrite {
        path: PathBuf,
    },
    ShellCommand {
        command: String,
        cwd: PathBuf,
    },
    ExternalIrreversible {
        category: ExternalIrreversibleCategory,
        tool_name: String,
        target: String,
        destructive_hint: bool,
    },
    ExternalRead {
        tool_name: String,
        target: String,
    },
}

/// Deterministic decision returned by the per-Bot policy engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PolicyOutcome {
    Allow,
    AskInteractive,
    ParkNeedsYou,
    Deny,
}

impl PolicyOutcome {
    /// Projects this outcome onto the SQLite `bot_audit_events.decision` vocabulary
    /// (`"allow" | "ask" | "deny"`).
    #[must_use]
    pub const fn audit_decision(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::AskInteractive | Self::ParkNeedsYou => "ask",
            Self::Deny => "deny",
        }
    }
}

/// Outcome paired with a human-readable rationale suitable for UI cards and audit logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyEvaluation {
    pub outcome: PolicyOutcome,
    pub reason: String,
}

impl PolicyEvaluation {
    fn new(outcome: PolicyOutcome, reason: impl Into<String>) -> Self {
        Self {
            outcome,
            reason: reason.into(),
        }
    }
}

/// Immutable per-run snapshot of a Bot's 4 policy knobs plus resolved workspace/exclusion roots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotPolicySnapshot {
    pub bot_id: BotId,
    pub permission_level: BotPermissionLevel,
    pub external_action_policy: BotExternalActionPolicy,
    pub unattended_policy: BotUnattendedPolicy,
    pub unattended_override: Option<BotUnattendedPolicy>,
    /// Orthogonal root boundary constraint propagated across `@mention` handoffs: whenever either
    /// source or target Bot is `Workspace`, out-of-root writes/shell commands are hard-denied even
    /// if the effective permission level was folded to `Ask` with `unattended_policy=Auto`.
    pub restrict_to_allowed_roots: bool,
    pub allowed_roots: Vec<PathBuf>,
    pub excluded_folders: Vec<PathBuf>,
}

/// Expands a leading `~`, `~/...`, `~\...`, or `~<current_user>/...` path using `HOME` / `USERPROFILE`.
/// Returns `Ok(None)` when the path does not start with a tilde prefix for the current user,
/// `Ok(Some(expanded))` when resolved, or `Err` when a tilde prefix was supplied but no host home
/// directory is available.
pub(crate) fn expand_tilde_prefix(raw: &str) -> Result<Option<PathBuf>, &'static str> {
    expand_tilde_prefix_with_cwd(raw, None, false)
}

pub(crate) fn expand_tilde_prefix_with_cwd(
    raw: &str,
    cwd: Option<&Path>,
    is_dir_switch_target: bool,
) -> Result<Option<PathBuf>, &'static str> {
    let trimmed = raw.trim();
    let home_dir = || {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
    };
    if trimmed == "~" {
        return home_dir()
            .map(Some)
            .ok_or("无法解析用户家目录（HOME/USERPROFILE 缺失），拒绝降级处理 `~` 路径");
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        return home_dir()
            .map(|h| Some(h.join(rest)))
            .ok_or("无法解析用户家目录（HOME/USERPROFILE 缺失），拒绝降级处理 `~/` 路径");
    }
    if trimmed == "~+" {
        return cwd
            .map(|c| Some(c.to_path_buf()))
            .ok_or("无法解析 `~+` 当前工作目录，拒绝降级处理");
    }
    if let Some(rest) = trimmed
        .strip_prefix("~+/")
        .or_else(|| trimmed.strip_prefix("~+\\"))
    {
        return cwd
            .map(|c| Some(c.join(rest)))
            .ok_or("无法解析 `~+/` 当前工作目录，拒绝降级处理");
    }
    if trimmed == "~-" || trimmed.starts_with("~-/") || trimmed.starts_with("~-\\") {
        return Err("无法安全解析历史工作目录 `~-`，拒绝在存在排除目录时放行");
    }
    if let Some(after_tilde) = trimmed.strip_prefix('~')
        && !after_tilde.is_empty()
    {
        let sep_idx = after_tilde.find(['/', '\\']);
        let user_seg = sep_idx.map_or(after_tilde, |idx| &after_tilde[..idx]);
        let rest_after_sep = sep_idx.map(|idx| &after_tilde[idx + 1..]);
        let looks_like_posix_user = user_seg
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && user_seg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if looks_like_posix_user {
            let current_user = std::env::var("USER")
                .or_else(|_| std::env::var("LOGNAME"))
                .or_else(|_| std::env::var("USERNAME"))
                .ok()
                .map(|u| u.trim().to_owned())
                .filter(|u| !u.is_empty());
            if current_user.as_deref() == Some(user_seg) {
                return match rest_after_sep {
                    None => home_dir().map(Some).ok_or(
                        "无法解析用户家目录（HOME/USERPROFILE 缺失），拒绝降级处理 `~user` 路径",
                    ),
                    Some(rest) => home_dir().map(|h| Some(h.join(rest))).ok_or(
                        "无法解析用户家目录（HOME/USERPROFILE 缺失），拒绝降级处理 `~user/` 路径",
                    ),
                };
            }
            if rest_after_sep.is_some() || is_dir_switch_target {
                return Err("无法安全解析其它用户家目录 `~user` 路径，拒绝降级处理");
            }
        }
    }
    Ok(None)
}

impl BotPolicySnapshot {
    /// Builds a policy snapshot from a hydrated [`BotRecord`], explicit allowed filesystem roots
    /// (Bot Home, linked project roots, active worktree), and an optional per-routine unattended
    /// policy override.
    #[must_use]
    pub fn from_bot_record(
        bot: &BotRecord,
        allowed_roots: Vec<PathBuf>,
        unattended_override: Option<BotUnattendedPolicy>,
    ) -> Self {
        let excluded_folders = bot
            .excluded_folders
            .iter()
            .map(|raw| raw.trim())
            .filter(|trimmed| !trimmed.is_empty())
            .map(PathBuf::from)
            .collect();

        Self {
            bot_id: bot.id.clone(),
            permission_level: bot.permission_level,
            external_action_policy: bot.external_action_policy,
            unattended_policy: bot.unattended_policy,
            unattended_override,
            restrict_to_allowed_roots: matches!(
                bot.permission_level,
                BotPermissionLevel::Workspace
            ),
            allowed_roots,
            excluded_folders,
        }
    }

    /// Returns the effective unattended policy, honoring `unattended_override` when present.
    #[must_use]
    pub const fn effective_unattended_policy(&self) -> BotUnattendedPolicy {
        match self.unattended_override {
            Some(override_policy) => override_policy,
            None => self.unattended_policy,
        }
    }

    /// Evaluates `action` under this snapshot for the given `initiator`.
    #[must_use]
    pub fn evaluate(&self, initiator: InitiatorKind, action: &PolicyAction) -> PolicyEvaluation {
        match action {
            PolicyAction::ReadOnly { target } => {
                let effective_target = strip_file_uri_to_path(target);
                let target_str = effective_target.as_deref().unwrap_or(target.as_str());
                if self.has_absolute_excluded_folders() && looks_like_relative_fs_path(target_str) {
                    return PolicyEvaluation::new(
                        PolicyOutcome::Deny,
                        "relative read path cannot be verified against absolute excluded folders",
                    );
                }
                if !target_str.is_empty() && self.is_excluded(Path::new(target_str)) {
                    return PolicyEvaluation::new(
                        PolicyOutcome::Deny,
                        "read target is inside an excluded folder",
                    );
                }
                PolicyEvaluation::new(PolicyOutcome::Allow, "read-only action allowed")
            }
            PolicyAction::ExternalRead { tool_name, .. } => PolicyEvaluation::new(
                PolicyOutcome::Allow,
                format!("read-only external tool `{tool_name}` allowed"),
            ),
            PolicyAction::WorkspaceWrite { path } => self.evaluate_workspace_write(initiator, path),
            PolicyAction::ShellCommand { command, cwd } => {
                self.evaluate_shell_command(initiator, cwd, command)
            }
            PolicyAction::ExternalIrreversible {
                category,
                tool_name,
                destructive_hint,
                ..
            } => self.evaluate_external_irreversible(
                initiator,
                *category,
                tool_name,
                *destructive_hint,
            ),
        }
    }

    /// Converts an evaluated action into a sanitized [`NewBotAuditEvent`] ready for persistence in
    /// `bot_audit_events`.
    #[must_use]
    pub fn to_audit_event(
        &self,
        run_id: Option<RunId>,
        initiator: InitiatorKind,
        initiator_ref: Option<String>,
        action: &PolicyAction,
        eval: &PolicyEvaluation,
    ) -> NewBotAuditEvent {
        let (tool_name, raw_target) = match action {
            PolicyAction::ReadOnly { target } => ("read_only".to_owned(), target.clone()),
            PolicyAction::WorkspaceWrite { path } => (
                "workspace_write".to_owned(),
                path.to_string_lossy().into_owned(),
            ),
            PolicyAction::ShellCommand { command, cwd } => (
                "shell_command".to_owned(),
                format!("cwd={}: {command}", cwd.to_string_lossy()),
            ),
            PolicyAction::ExternalIrreversible {
                tool_name, target, ..
            } => (
                scrub_non_empty_tool_name(tool_name, "external_irreversible"),
                target.clone(),
            ),
            PolicyAction::ExternalRead { tool_name, target } => (
                scrub_non_empty_tool_name(tool_name, "external_read"),
                target.clone(),
            ),
        };

        NewBotAuditEvent {
            bot_id: self.bot_id.clone(),
            run_id,
            initiator_kind: initiator,
            initiator_ref: initiator_ref
                .as_deref()
                .and_then(|s| scrub_audit_text(s, MAX_AUDIT_TARGET_SUMMARY_CHARS)),
            tool_name,
            target_summary: scrub_audit_text(&raw_target, MAX_AUDIT_TARGET_SUMMARY_CHARS),
            decision: eval.outcome.audit_decision().to_owned(),
            reason: scrub_audit_text(&eval.reason, MAX_AUDIT_REASON_CHARS),
            created_at: None,
        }
    }

    /// Returns `true` when `path` falls inside any configured `excluded_folders` entry.
    #[must_use]
    pub fn is_path_excluded(&self, path: &Path) -> bool {
        self.is_excluded(path)
    }

    fn evaluate_workspace_write(&self, initiator: InitiatorKind, path: &Path) -> PolicyEvaluation {
        if let Some(deny) = self.check_path_safety(path, "workspace write path") {
            return deny;
        }
        if self.is_excluded(path) {
            return PolicyEvaluation::new(
                PolicyOutcome::Deny,
                "目标路径命中 Bot 排除目录，已拒绝写入",
            );
        }

        if (self.restrict_to_allowed_roots
            || matches!(self.permission_level, BotPermissionLevel::Workspace))
            && !self.is_allowed_root(path)
        {
            return PolicyEvaluation::new(
                PolicyOutcome::Deny,
                "当前工作区权限或接力上限拒绝向允许根目录之外写入文件",
            );
        }

        match self.permission_level {
            BotPermissionLevel::Workspace => PolicyEvaluation::new(
                PolicyOutcome::Allow,
                "workspace write inside allowed workspace roots",
            ),
            BotPermissionLevel::Ask => {
                if self.is_allowed_root(path) {
                    PolicyEvaluation::new(
                        PolicyOutcome::Allow,
                        "workspace write inside allowed workspace roots",
                    )
                } else {
                    self.gate_for_initiator(
                        initiator,
                        "workspace write outside allowed roots requires approval",
                    )
                }
            }
            BotPermissionLevel::Full => PolicyEvaluation::new(
                PolicyOutcome::Allow,
                "full permission level allows workspace write outside excluded folders",
            ),
        }
    }

    fn evaluate_shell_command(
        &self,
        initiator: InitiatorKind,
        cwd: &Path,
        command: &str,
    ) -> PolicyEvaluation {
        if let Some(deny) = self.check_path_safety(cwd, "shell working directory") {
            return deny;
        }
        if self.is_excluded(cwd) {
            return PolicyEvaluation::new(
                PolicyOutcome::Deny,
                "Shell 工作目录命中 Bot 排除目录，已拒绝执行",
            );
        }
        // P0-3: Also inspect shell command arguments and redirection targets against
        // `excluded_folders` so commands spawned inside an allowed `cwd` cannot reach into
        // excluded paths (e.g. `cat /Users/me/.ssh/id_rsa`, `rm -rf ../secrets`, `> ~/.env`).
        if !self.excluded_folders.is_empty() {
            match self.command_references_excluded_folder(cwd, command) {
                Ok(Some(hit)) => {
                    return PolicyEvaluation::new(
                        PolicyOutcome::Deny,
                        format!(
                            "Shell 命令引用了 Bot 排除目录 `{}`，已拒绝执行",
                            hit.display()
                        ),
                    );
                }
                Ok(None) => {}
                Err(msg) => {
                    return PolicyEvaluation::new(PolicyOutcome::Deny, msg);
                }
            }
        }

        if self.restrict_to_allowed_roots
            || matches!(self.permission_level, BotPermissionLevel::Workspace)
        {
            if !self.is_allowed_root(cwd) {
                return PolicyEvaluation::new(
                    PolicyOutcome::Deny,
                    "当前工作区权限或接力上限拒绝在允许根目录之外执行 Shell 命令",
                );
            }
            // R8-P1-1: Also enforce `allowed_roots` on shell `cd`/`-C` directory switches,
            // output redirections (`>`/`>>`), and explicit path arguments so Workspace / capped
            // Handoff runs cannot silently escape `allowed_roots` from an allowed `cwd`.
            match self.command_escapes_allowed_roots(cwd, command) {
                Ok(Some(escaped)) => {
                    return PolicyEvaluation::new(
                        PolicyOutcome::Deny,
                        format!(
                            "当前工作区权限或接力上限拒绝在允许根目录之外操作路径 `{}`",
                            escaped.display()
                        ),
                    );
                }
                Ok(None) => {}
                Err(msg) => {
                    return PolicyEvaluation::new(PolicyOutcome::Deny, msg);
                }
            }
        }

        match self.permission_level {
            BotPermissionLevel::Workspace => {
                if initiator == InitiatorKind::Channel {
                    return self.map_unattended(
                        "channel-initiated shell command in workspace mode governed by unattended policy",
                    );
                }
                PolicyEvaluation::new(
                    PolicyOutcome::Allow,
                    "shell command allowed inside workspace roots",
                )
            }
            BotPermissionLevel::Ask => {
                self.gate_for_initiator(initiator, "ask permission level gates shell commands")
            }
            BotPermissionLevel::Full => {
                if initiator == InitiatorKind::Channel
                    && self.external_action_policy != BotExternalActionPolicy::Auto
                {
                    return self.map_unattended(
                        "channel-initiated shell command in full mode gated unless external_action_policy=auto",
                    );
                }
                PolicyEvaluation::new(
                    PolicyOutcome::Allow,
                    "full permission level allows shell command outside excluded folders",
                )
            }
        }
    }

    fn check_path_safety(&self, path: &Path, label: &'static str) -> Option<PolicyEvaluation> {
        if path.as_os_str().is_empty() {
            return Some(PolicyEvaluation::new(
                PolicyOutcome::Deny,
                format!("{label} must not be empty"),
            ));
        }
        if !is_absolute_or_rooted(path) && self.has_absolute_excluded_folders() {
            return Some(PolicyEvaluation::new(
                PolicyOutcome::Deny,
                format!("relative {label} cannot be verified against absolute excluded folders"),
            ));
        }
        if resolve_path_for_containment(path).is_none() {
            return Some(PolicyEvaluation::new(
                PolicyOutcome::Deny,
                format!("{label} could not be resolved safely (symlink loop or hop limit)"),
            ));
        }
        None
    }

    fn has_absolute_excluded_folders(&self) -> bool {
        self.excluded_folders
            .iter()
            .any(|folder| is_absolute_or_rooted(folder))
    }

    fn collect_shell_active_dirs(
        cwd: &Path,
        command: &str,
        include_empty_unknown: bool,
    ) -> Result<Vec<PathBuf>, &'static str> {
        let home_dir = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let resolve_candidate = |raw_token: &str,
                                 base: &Path,
                                 allow_tilde: bool,
                                 is_dir_switch: bool|
         -> Result<PathBuf, &'static str> {
            let stripped = strip_file_uri_to_path(raw_token);
            let effective = stripped.as_deref().unwrap_or(raw_token);
            if allow_tilde
                && let Some(expanded) =
                    expand_tilde_prefix_with_cwd(effective, Some(base), is_dir_switch)?
            {
                Ok(expanded)
            } else {
                let p = PathBuf::from(effective);
                Ok(if is_absolute_or_rooted(&p) {
                    p
                } else {
                    base.join(p)
                })
            }
        };

        // Track `cd <dir>`, `pushd <dir>`, and `-C <dir>` / `-C<dir>` / bundled `-cC <dir>`
        // (`tar`/`git`/`make`/`env`) transitions across compound shell commands (skipping POSIX
        // flags like `-L`, `-P`, `-e`, `-@`, `--` and honoring `\n` separators), and fail closed
        // on real shell-level `cd -` (while ignoring literal `"cd -"` prose inside non-eval quotes).
        let mut active_dirs: Vec<PathBuf> = vec![cwd.to_path_buf()];
        let mut current_dir = cwd.to_path_buf();
        let top_tokens = tokenize_shell_words(command, 0, true);
        let tokens = flatten_shell_tokens(&top_tokens, 0)?;
        let mut idx = 0usize;
        while idx < tokens.len() {
            let tok = tokens[idx].text.as_str();
            let is_shell_level = !tokens[idx].from_quoted_resplit || tokens[idx].in_shell_eval;
            if (tok == "cd" || tok == "pushd") && is_shell_level && tokens[idx].is_command_head {
                let mut arg_idx = idx + 1;
                let mut end_of_opts = false;
                while let Some(arg) = tokens.get(arg_idx).map(|t| t.text.as_str()) {
                    if matches!(arg, ";" | "&&" | "||" | "|" | "&" | "\n" | "(" | ")" | "\0") {
                        break;
                    }
                    if !end_of_opts && arg == "--" {
                        end_of_opts = true;
                        arg_idx += 1;
                        continue;
                    }
                    if !end_of_opts
                        && arg.starts_with('-')
                        && arg.len() > 1
                        && arg[1..]
                            .chars()
                            .all(|c| matches!(c, 'L' | 'P' | 'e' | '@' | 'n'))
                    {
                        arg_idx += 1;
                        continue;
                    }
                    break;
                }
                let target_tok = tokens.get(arg_idx);
                match target_tok.map(|t| t.text.as_str()) {
                    None | Some(";") | Some("&&") | Some("||") | Some("|") | Some("&")
                    | Some("\n") | Some("(") | Some(")") | Some("\0") => {
                        if let Some(ref h) = home_dir {
                            current_dir = h.clone();
                            active_dirs.push(current_dir.clone());
                        }
                    }
                    Some("-") => {
                        return Err("无法安全解析 `cd -` 历史工作目录，拒绝在受限策略下放行");
                    }
                    Some(arg) => {
                        let allow_tilde = target_tok.is_some_and(|t| t.has_unquoted_tilde_at(0));
                        let brace_variants = if target_tok.is_some_and(|t| t.has_unquoted_brace) {
                            expand_shell_braces(arg)?
                        } else {
                            vec![arg.to_owned()]
                        };
                        for bv in brace_variants {
                            let bv_allow_tilde = allow_tilde
                                || (target_tok.is_some_and(|t| t.has_unquoted_brace)
                                    && bv.starts_with('~'));
                            for expanded in expand_home_vars_all_mode(
                                &bv,
                                home_dir.as_deref(),
                                Some(&current_dir),
                                include_empty_unknown,
                            )? {
                                let next_dir = resolve_candidate(
                                    &expanded,
                                    &current_dir,
                                    bv_allow_tilde,
                                    true,
                                )?;
                                current_dir = next_dir.clone();
                                active_dirs.push(next_dir);
                            }
                        }
                    }
                }
            } else if (matches!(tok, "-C" | "--directory" | "--chdir")
                || is_bundled_short_c_flag(tok))
                && let Some(dir_tok) = tokens.get(idx + 1)
                && !matches!(
                    dir_tok.text.as_str(),
                    ";" | "&&" | "||" | "|" | "&" | "\n" | "(" | ")" | "\0"
                )
            {
                let allow_tilde = dir_tok.has_unquoted_tilde_at(0);
                let brace_variants = if dir_tok.has_unquoted_brace {
                    expand_shell_braces(&dir_tok.text)?
                } else {
                    vec![dir_tok.text.clone()]
                };
                for bv in brace_variants {
                    let bv_allow_tilde =
                        allow_tilde || (dir_tok.has_unquoted_brace && bv.starts_with('~'));
                    for expanded in expand_home_vars_all_mode(
                        &bv,
                        home_dir.as_deref(),
                        Some(&current_dir),
                        include_empty_unknown,
                    )? {
                        let next_dir =
                            resolve_candidate(&expanded, &current_dir, bv_allow_tilde, true)?;
                        active_dirs.push(next_dir);
                    }
                }
            } else if let Some((prefix_len, attached_dir)) = tok
                .strip_prefix("--directory=")
                .map(|s| ("--directory=".len(), s))
                .or_else(|| tok.strip_prefix("--chdir=").map(|s| ("--chdir=".len(), s)))
                && !attached_dir.is_empty()
            {
                let allow_tilde = tokens[idx].has_unquoted_tilde_at(prefix_len)
                    && !(attached_dir.starts_with('"') && attached_dir.ends_with('"'))
                    && !(attached_dir.starts_with('\'') && attached_dir.ends_with('\''));
                let trimmed = attached_dir.trim_matches(['\'', '"']);
                if !trimmed.is_empty() {
                    let brace_variants = if tokens[idx].has_unquoted_brace && trimmed.contains('{')
                    {
                        expand_shell_braces(trimmed)?
                    } else {
                        vec![trimmed.to_owned()]
                    };
                    for bv in brace_variants {
                        let bv_allow_tilde =
                            allow_tilde || (tokens[idx].has_unquoted_brace && bv.starts_with('~'));
                        for expanded in expand_home_vars_all_mode(
                            &bv,
                            home_dir.as_deref(),
                            Some(&current_dir),
                            include_empty_unknown,
                        )? {
                            let next_dir =
                                resolve_candidate(&expanded, &current_dir, bv_allow_tilde, true)?;
                            active_dirs.push(next_dir);
                        }
                    }
                }
            } else if let Some(attached_dir) = tok.strip_prefix("-C")
                && !attached_dir.is_empty()
            {
                let allow_tilde = tokens[idx].has_unquoted_tilde_at(2);
                let brace_variants = if tokens[idx].has_unquoted_brace && attached_dir.contains('{')
                {
                    expand_shell_braces(attached_dir)?
                } else {
                    vec![attached_dir.to_owned()]
                };
                for bv in brace_variants {
                    let bv_allow_tilde =
                        allow_tilde || (tokens[idx].has_unquoted_brace && bv.starts_with('~'));
                    for expanded in expand_home_vars_all_mode(
                        &bv,
                        home_dir.as_deref(),
                        Some(&current_dir),
                        include_empty_unknown,
                    )? {
                        let next_dir =
                            resolve_candidate(&expanded, &current_dir, bv_allow_tilde, true)?;
                        active_dirs.push(next_dir);
                    }
                }
            }
            idx += 1;
        }
        Ok(active_dirs)
    }

    fn command_references_excluded_folder(
        &self,
        cwd: &Path,
        command: &str,
    ) -> Result<Option<PathBuf>, &'static str> {
        let active_dirs = Self::collect_shell_active_dirs(cwd, command, true)?;
        for dir in &active_dirs {
            if self.is_excluded(dir) {
                return Ok(Some(dir.clone()));
            }
        }
        for cand in extract_shell_path_candidates_detailed(command, Some(cwd), true)? {
            let allow_tilde = cand.allow_tilde && (!cand.from_quoted_resplit || cand.in_shell_eval);
            for base in &active_dirs {
                let candidate = if allow_tilde
                    && let Some(expanded) =
                        expand_tilde_prefix_with_cwd(&cand.text, Some(base), false)?
                {
                    expanded
                } else {
                    let p = PathBuf::from(&cand.text);
                    if is_absolute_or_rooted(&p) {
                        p
                    } else {
                        base.join(p)
                    }
                };
                if self.is_excluded(&candidate) {
                    return Ok(Some(candidate));
                }
            }
        }
        Ok(None)
    }

    fn command_escapes_allowed_roots(
        &self,
        cwd: &Path,
        command: &str,
    ) -> Result<Option<PathBuf>, &'static str> {
        let home_dir = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let tokens = tokenize_shell_words(command, 0, true);
        self.command_escapes_allowed_roots_tokens(
            &[cwd.to_path_buf()],
            &tokens,
            0,
            home_dir.as_deref(),
        )
    }

    fn command_escapes_allowed_roots_tokens(
        &self,
        initial_dirs: &[PathBuf],
        tokens: &[ShellToken],
        depth: u8,
        home_dir: Option<&Path>,
    ) -> Result<Option<PathBuf>, &'static str> {
        const MAX_POSSIBLE_DIRS: usize = 16;
        let merge_unique_dirs =
            |dst: &mut Vec<PathBuf>, src: &[PathBuf]| -> Result<(), &'static str> {
                for p in src {
                    if !dst.contains(p) {
                        if dst.len() >= MAX_POSSIBLE_DIRS {
                            return Err("命令包含过多动态目录分支，拒绝在受限策略下放行");
                        }
                        dst.push(p.clone());
                    }
                }
                Ok(())
            };
        let resolve_dir_candidate =
            |raw: &str, base: &Path, allow_tilde: bool| -> Result<PathBuf, &'static str> {
                let effective_owned = strip_file_uri_to_path(raw);
                let effective = effective_owned.as_deref().unwrap_or(raw);
                if allow_tilde
                    && let Some(expanded) =
                        expand_tilde_prefix_with_cwd(effective, Some(base), true)?
                {
                    Ok(expanded)
                } else {
                    let p = PathBuf::from(effective);
                    Ok(if is_absolute_or_rooted(&p) {
                        p
                    } else {
                        base.join(p)
                    })
                }
            };

        let mut possible_dirs: Vec<PathBuf> = initial_dirs.to_vec();
        let mut and_or_entry_dirs: Vec<PathBuf> = initial_dirs.to_vec();
        let mut stmt_entry_dirs: Vec<PathBuf> = initial_dirs.to_vec();
        let mut pushd_stack: Vec<Vec<PathBuf>> = Vec::new();
        let mut stmt_entry_pushd_stack: Vec<Vec<PathBuf>> = Vec::new();
        #[allow(clippy::type_complexity)]
        let mut subshell_stack: Vec<(
            Vec<PathBuf>,
            Vec<PathBuf>,
            Vec<PathBuf>,
            Vec<Vec<PathBuf>>,
            Vec<Vec<PathBuf>>,
        )> = Vec::new();
        let mut stmt_dir_overrides: Vec<PathBuf> = Vec::new();
        let mut stmt_cmd_base: Option<String> = None;
        let mut stmt_positional_idx: usize = 0;
        let mut prev_flag: Option<String> = None;
        let mut has_explicit_pattern_flag = false;
        let mut idx = 0usize;

        while idx < tokens.len() {
            let tok = &tokens[idx];
            let text = tok.text.as_str();

            if text == "(" {
                subshell_stack.push((
                    possible_dirs.clone(),
                    and_or_entry_dirs.clone(),
                    stmt_entry_dirs.clone(),
                    pushd_stack.clone(),
                    stmt_entry_pushd_stack.clone(),
                ));
                and_or_entry_dirs = possible_dirs.clone();
                stmt_entry_dirs = possible_dirs.clone();
                stmt_entry_pushd_stack = pushd_stack.clone();
                stmt_dir_overrides.clear();
                stmt_cmd_base = None;
                stmt_positional_idx = 0;
                prev_flag = None;
                has_explicit_pattern_flag = false;
                idx += 1;
                continue;
            }
            if text == ")" {
                if let Some((prev_pos, prev_ao, prev_stmt, prev_pushd, prev_stmt_pushd)) =
                    subshell_stack.pop()
                {
                    possible_dirs = prev_pos;
                    and_or_entry_dirs = prev_ao;
                    stmt_entry_dirs = prev_stmt;
                    pushd_stack = prev_pushd;
                    stmt_entry_pushd_stack = prev_stmt_pushd;
                }
                stmt_dir_overrides.clear();
                stmt_cmd_base = None;
                stmt_positional_idx = 0;
                prev_flag = None;
                has_explicit_pattern_flag = false;
                idx += 1;
                continue;
            }
            if matches!(text, ";" | "&&" | "||" | "|" | "&" | "\n") {
                match text {
                    "&&" => {
                        // LHS succeeded: keep post-command `possible_dirs`, while recording them
                        // into `and_or_entry_dirs` in case a later `&&` fails before a `||`.
                        merge_unique_dirs(&mut and_or_entry_dirs, &possible_dirs)?;
                        stmt_entry_dirs = possible_dirs.clone();
                        stmt_entry_pushd_stack = pushd_stack.clone();
                    }
                    "||" => {
                        // LHS may have failed (e.g. `cd nonexistent || cat ../../../etc/passwd`):
                        // conservatively union pre-and-or directories into `possible_dirs`.
                        merge_unique_dirs(&mut possible_dirs, &and_or_entry_dirs)?;
                        stmt_entry_dirs = possible_dirs.clone();
                        stmt_entry_pushd_stack = pushd_stack.clone();
                    }
                    ";" | "\n" => {
                        // Previous statement's `cd` may have failed without aborting the list:
                        // union pre-list directories into `possible_dirs`.
                        merge_unique_dirs(&mut possible_dirs, &and_or_entry_dirs)?;
                        and_or_entry_dirs = possible_dirs.clone();
                        stmt_entry_dirs = possible_dirs.clone();
                        stmt_entry_pushd_stack = pushd_stack.clone();
                    }
                    "|" | "&" => {
                        // Pipeline stages and background jobs run in subshells: revert any `cd`
                        // or `pushd`/`popd` performed in the preceding stage.
                        possible_dirs = stmt_entry_dirs.clone();
                        pushd_stack = stmt_entry_pushd_stack.clone();
                    }
                    _ => {}
                }
                stmt_dir_overrides.clear();
                stmt_cmd_base = None;
                stmt_positional_idx = 0;
                prev_flag = None;
                has_explicit_pattern_flag = false;
                idx += 1;
                continue;
            }

            // Skip prose inside non-eval quoted strings (e.g. `git commit -m "fix /api/v1"`).
            if tok.from_quoted_resplit && !tok.in_shell_eval {
                idx += 1;
                continue;
            }

            // R10-P0-1: Always evaluate inline child eval chunks (`sh -c '...'`, `$(...)`,
            // `` `...` ``, `eval '...'`, `env -S '...'`, etc.) RIGHT AT THIS TOKEN'S POSITION
            // against the exact active directories here (never against a later `cd` or leaked
            // subshell directory).
            if !tok.child_chunks.is_empty() {
                let mut chunk_bases = possible_dirs.clone();
                merge_unique_dirs(&mut chunk_bases, &stmt_dir_overrides)?;
                for (chunk_str, chunk_is_eval) in &tok.child_chunks {
                    if !*chunk_is_eval {
                        continue;
                    }
                    if depth >= 3 {
                        return Err("嵌套子命令层级过深，拒绝在受限策略下放行");
                    }
                    let child_tokens = tokenize_shell_words(chunk_str, depth + 1, true);
                    if let Some(escaped) = self.command_escapes_allowed_roots_tokens(
                        &chunk_bases,
                        &child_tokens,
                        depth + 1,
                        home_dir,
                    )? {
                        return Ok(Some(escaped));
                    }
                }
            }

            let is_shell_level = !tok.from_quoted_resplit || tok.in_shell_eval;
            let is_redirect_target = tok.after_output_redirect || tok.after_input_redirect;

            if text == "popd" && is_shell_level && tok.is_command_head {
                let mut arg_idx = idx + 1;
                while let Some(arg) = tokens.get(arg_idx).map(|t| t.text.as_str()) {
                    if matches!(arg, ";" | "&&" | "||" | "|" | "&" | "\n" | "(" | ")" | "\0") {
                        break;
                    }
                    if arg == "-n" || arg == "--" {
                        arg_idx += 1;
                        continue;
                    }
                    return Err("无法安全解析带偏移参数的 `popd`，拒绝在受限策略下放行");
                }
                let Some(popped) = pushd_stack.pop() else {
                    return Err("无法安全解析空目录栈上的 `popd`，拒绝在受限策略下放行");
                };
                for dir in &popped {
                    if !self.is_allowed_root(dir) {
                        return Ok(Some(dir.clone()));
                    }
                }
                possible_dirs = popped;
                idx = arg_idx;
                continue;
            }

            if (text == "cd" || text == "pushd") && is_shell_level && tok.is_command_head {
                let is_pushd = text == "pushd";
                let mut arg_idx = idx + 1;
                let mut end_of_opts = false;
                while let Some(arg) = tokens.get(arg_idx).map(|t| t.text.as_str()) {
                    if matches!(arg, ";" | "&&" | "||" | "|" | "&" | "\n" | "(" | ")" | "\0") {
                        break;
                    }
                    if !end_of_opts && arg == "--" {
                        end_of_opts = true;
                        arg_idx += 1;
                        continue;
                    }
                    if !end_of_opts
                        && arg.starts_with('-')
                        && arg.len() > 1
                        && arg[1..]
                            .chars()
                            .all(|c| matches!(c, 'L' | 'P' | 'e' | '@' | 'n'))
                    {
                        arg_idx += 1;
                        continue;
                    }
                    break;
                }
                let target_tok = tokens.get(arg_idx);
                match target_tok.map(|t| t.text.as_str()) {
                    None | Some(";") | Some("&&") | Some("||") | Some("|") | Some("&")
                    | Some("\n") | Some("(") | Some(")") | Some("\0") => {
                        if is_pushd {
                            let Some(top) = pushd_stack.pop() else {
                                return Err(
                                    "无法安全解析无参 `pushd` 目录交换，拒绝在受限策略下放行",
                                );
                            };
                            for dir in &top {
                                if !self.is_allowed_root(dir) {
                                    return Ok(Some(dir.clone()));
                                }
                            }
                            pushd_stack.push(possible_dirs);
                            possible_dirs = top;
                        } else if let Some(h) = home_dir {
                            if !self.is_allowed_root(h) {
                                return Ok(Some(h.to_path_buf()));
                            }
                            possible_dirs = vec![h.to_path_buf()];
                        }
                        idx = arg_idx;
                    }
                    Some("-") => {
                        return Err("无法安全解析 `cd -` 历史工作目录，拒绝在受限策略下放行");
                    }
                    Some(arg)
                        if is_pushd
                            && arg.len() >= 2
                            && matches!(arg.as_bytes()[0], b'+' | b'-')
                            && arg[1..].bytes().all(|b| b.is_ascii_digit()) =>
                    {
                        return Err("无法安全解析目录栈旋转 `pushd +/-N`，拒绝在受限策略下放行");
                    }
                    Some(arg) => {
                        // Also evaluate any `$(...)` / `` `...` `` embedded in the `cd` argument!
                        if let Some(tt) = target_tok
                            && !tt.child_chunks.is_empty()
                        {
                            for (chunk_str, chunk_is_eval) in &tt.child_chunks {
                                if !*chunk_is_eval {
                                    continue;
                                }
                                if depth >= 3 {
                                    return Err("嵌套子命令层级过深，拒绝在受限策略下放行");
                                }
                                let child_tokens = tokenize_shell_words(chunk_str, depth + 1, true);
                                if let Some(escaped) = self.command_escapes_allowed_roots_tokens(
                                    &possible_dirs,
                                    &child_tokens,
                                    depth + 1,
                                    home_dir,
                                )? {
                                    return Ok(Some(escaped));
                                }
                            }
                        }
                        let allow_tilde = target_tok.is_some_and(|t| t.has_unquoted_tilde_at(0));
                        let brace_variants = if target_tok.is_some_and(|t| t.has_unquoted_brace) {
                            expand_shell_braces(arg)?
                        } else {
                            vec![arg.to_owned()]
                        };
                        let mut next_dirs: Vec<PathBuf> = Vec::new();
                        for base in &possible_dirs {
                            for bv in &brace_variants {
                                let bv_allow_tilde = allow_tilde
                                    || (target_tok.is_some_and(|t| t.has_unquoted_brace)
                                        && bv.starts_with('~'));
                                for expanded in
                                    expand_home_vars_all_mode(bv, home_dir, Some(base), true)?
                                {
                                    let next_dir =
                                        resolve_dir_candidate(&expanded, base, bv_allow_tilde)?;
                                    if !self.is_allowed_root(&next_dir) {
                                        return Ok(Some(next_dir));
                                    }
                                    if !next_dirs.contains(&next_dir) {
                                        if next_dirs.len() >= MAX_POSSIBLE_DIRS {
                                            return Err(
                                                "命令包含过多动态目录分支，拒绝在受限策略下放行",
                                            );
                                        }
                                        next_dirs.push(next_dir);
                                    }
                                }
                            }
                        }
                        if !next_dirs.is_empty() {
                            if is_pushd {
                                pushd_stack.push(possible_dirs);
                            }
                            possible_dirs = next_dirs;
                        }
                        idx = arg_idx + 1;
                    }
                }
                continue;
            }

            if (matches!(text, "-C" | "--directory" | "--chdir") || is_bundled_short_c_flag(text))
                && !is_redirect_target
                && let Some(dir_tok) = tokens.get(idx + 1)
                && !matches!(
                    dir_tok.text.as_str(),
                    ";" | "&&" | "||" | "|" | "&" | "\n" | "(" | ")" | "\0"
                )
            {
                if !dir_tok.child_chunks.is_empty() {
                    for (chunk_str, chunk_is_eval) in &dir_tok.child_chunks {
                        if !*chunk_is_eval {
                            continue;
                        }
                        if depth >= 3 {
                            return Err("嵌套子命令层级过深，拒绝在受限策略下放行");
                        }
                        let child_tokens = tokenize_shell_words(chunk_str, depth + 1, true);
                        if let Some(escaped) = self.command_escapes_allowed_roots_tokens(
                            &possible_dirs,
                            &child_tokens,
                            depth + 1,
                            home_dir,
                        )? {
                            return Ok(Some(escaped));
                        }
                    }
                }
                let allow_tilde = dir_tok.has_unquoted_tilde_at(0);
                let brace_variants = if dir_tok.has_unquoted_brace {
                    expand_shell_braces(&dir_tok.text)?
                } else {
                    vec![dir_tok.text.clone()]
                };
                for base in &possible_dirs {
                    for bv in &brace_variants {
                        let bv_allow_tilde =
                            allow_tilde || (dir_tok.has_unquoted_brace && bv.starts_with('~'));
                        for expanded in expand_home_vars_all_mode(bv, home_dir, Some(base), true)? {
                            let next_dir = resolve_dir_candidate(&expanded, base, bv_allow_tilde)?;
                            if !self.is_allowed_root(&next_dir) {
                                return Ok(Some(next_dir));
                            }
                            merge_unique_dirs(&mut stmt_dir_overrides, &[next_dir])?;
                        }
                    }
                }
                prev_flag = None;
                idx += 2;
                continue;
            }

            if !is_redirect_target
                && tok.starts_with_unquoted_dash
                && let Some((prefix_len, attached_dir)) = text
                    .strip_prefix("--directory=")
                    .map(|s| ("--directory=".len(), s))
                    .or_else(|| text.strip_prefix("--chdir=").map(|s| ("--chdir=".len(), s)))
                && !attached_dir.is_empty()
            {
                let allow_tilde = tok.has_unquoted_tilde_at(prefix_len)
                    && !(attached_dir.starts_with('"') && attached_dir.ends_with('"'))
                    && !(attached_dir.starts_with('\'') && attached_dir.ends_with('\''));
                let trimmed = attached_dir.trim_matches(['\'', '"']);
                if !trimmed.is_empty() {
                    let brace_variants = if tok.has_unquoted_brace && trimmed.contains('{') {
                        expand_shell_braces(trimmed)?
                    } else {
                        vec![trimmed.to_owned()]
                    };
                    for base in &possible_dirs {
                        for bv in &brace_variants {
                            let bv_allow_tilde =
                                allow_tilde || (tok.has_unquoted_brace && bv.starts_with('~'));
                            for expanded in
                                expand_home_vars_all_mode(bv, home_dir, Some(base), true)?
                            {
                                let next_dir =
                                    resolve_dir_candidate(&expanded, base, bv_allow_tilde)?;
                                if !self.is_allowed_root(&next_dir) {
                                    return Ok(Some(next_dir));
                                }
                                merge_unique_dirs(&mut stmt_dir_overrides, &[next_dir])?;
                            }
                        }
                    }
                }
                prev_flag = None;
                idx += 1;
                continue;
            }

            if !is_redirect_target
                && tok.starts_with_unquoted_dash
                && let Some(attached_dir) = text.strip_prefix("-C")
                && !attached_dir.is_empty()
            {
                let allow_tilde = tok.has_unquoted_tilde_at(2);
                let brace_variants = if tok.has_unquoted_brace && attached_dir.contains('{') {
                    expand_shell_braces(attached_dir)?
                } else {
                    vec![attached_dir.to_owned()]
                };
                for base in &possible_dirs {
                    for bv in &brace_variants {
                        let bv_allow_tilde =
                            allow_tilde || (tok.has_unquoted_brace && bv.starts_with('~'));
                        for expanded in expand_home_vars_all_mode(bv, home_dir, Some(base), true)? {
                            let next_dir = resolve_dir_candidate(&expanded, base, bv_allow_tilde)?;
                            if !self.is_allowed_root(&next_dir) {
                                return Ok(Some(next_dir));
                            }
                            merge_unique_dirs(&mut stmt_dir_overrides, &[next_dir])?;
                        }
                    }
                }
                prev_flag = None;
                idx += 1;
                continue;
            }

            if tok.is_command_head {
                stmt_cmd_base = Some(text.rsplit('/').next().unwrap_or(text).to_owned());
                stmt_positional_idx = 0;
                prev_flag = None;
                has_explicit_pattern_flag = false;
            }

            let is_dash_tok = !tok.is_command_head
                && !is_redirect_target
                && tok.starts_with_unquoted_dash
                && text.len() >= 2;
            let is_attached_flag_eq = is_dash_tok && text.contains('=');
            let is_attached_short_flag = is_dash_tok
                && !is_attached_flag_eq
                && !text.starts_with("--")
                && is_attached_value_short_flag(stmt_cmd_base.as_deref(), text);
            let is_standalone_flag_tok =
                is_dash_tok && !is_attached_flag_eq && !is_attached_short_flag;

            if is_dash_tok && flag_supplies_pattern_or_script(stmt_cmd_base.as_deref(), text) {
                has_explicit_pattern_flag = true;
            }

            let cur_positional_idx = if !tok.is_command_head
                && !is_redirect_target
                && !is_dash_tok
                && !flag_consumes_value_for_arg(
                    stmt_cmd_base.as_deref(),
                    prev_flag.as_deref(),
                    text,
                ) {
                let p = stmt_positional_idx;
                stmt_positional_idx += 1;
                Some(p)
            } else {
                None
            };

            // R10-P1-1: Fail closed on `sed` / `awk` script arguments containing file I/O or
            // shell-execution primitives (`w`/`W`/`r`/`R`/`e`/`E`, `s///w`, `s///e`, `system`,
            // `getline`, `|`, `>`/`>>`), because they can execute arbitrary dynamic commands or
            // write files computed at runtime even without a literal outside path token.
            if !tok.is_command_head && !is_redirect_target {
                if stmt_cmd_base.as_deref() == Some("sed") {
                    let sed_script = if let Some(val) = text.strip_prefix("--expression=") {
                        Some(val)
                    } else if is_dash_tok
                        && let Some(Some(attached)) = extract_sed_bundled_e_flag(text)
                    {
                        Some(attached)
                    } else if prev_flag
                        .as_deref()
                        .is_some_and(is_sed_expression_prev_flag)
                        || (!has_explicit_pattern_flag && cur_positional_idx == Some(0))
                    {
                        Some(text)
                    } else {
                        None
                    };
                    if let Some(script) = sed_script
                        && is_dangerous_sed_script(script)
                    {
                        return Err("受限策略拒绝包含文件读写或命令执行指令的 `sed` 脚本");
                    }
                } else if matches!(
                    stmt_cmd_base.as_deref(),
                    Some("awk" | "gawk" | "nawk" | "mawk")
                ) {
                    let awk_script = if let Some(val) = text.strip_prefix("--source=") {
                        Some(val)
                    } else if is_attached_short_flag && text.starts_with("-e") {
                        Some(&text[2..])
                    } else if matches!(prev_flag.as_deref(), Some("-e" | "--source"))
                        || (!has_explicit_pattern_flag && cur_positional_idx == Some(0))
                    {
                        Some(text)
                    } else {
                        None
                    };
                    if let Some(script) = awk_script
                        && is_dangerous_awk_script(script)
                    {
                        return Err("受限策略拒绝包含外部执行或重定向指令的 `awk` 脚本");
                    }
                }
            }

            let skip_non_path_arg = !tok.is_command_head
                && !is_redirect_target
                && ((is_attached_flag_eq || is_attached_short_flag)
                    && is_benign_attached_flag_arg(stmt_cmd_base.as_deref(), text)
                    || (tok.was_quoted
                        && is_benign_non_path_quoted_arg(
                            stmt_cmd_base.as_deref(),
                            prev_flag.as_deref(),
                            cur_positional_idx,
                            has_explicit_pattern_flag,
                            text,
                        ))
                    || (matches!(stmt_cmd_base.as_deref(), Some("tr")) && !is_dash_tok));

            if !skip_non_path_arg {
                let mut effective_bases = possible_dirs.clone();
                merge_unique_dirs(&mut effective_bases, &stmt_dir_overrides)?;
                for effective_base in &effective_bases {
                    let cands =
                        extract_candidates_for_token(tok, home_dir, Some(effective_base), true)?;
                    for cand in cands {
                        let allow_tilde =
                            cand.allow_tilde && (!cand.from_quoted_resplit || cand.in_shell_eval);
                        let candidate = if allow_tilde
                            && let Some(expanded) = expand_tilde_prefix_with_cwd(
                                &cand.text,
                                Some(effective_base),
                                false,
                            )? {
                            expanded
                        } else {
                            let p = PathBuf::from(&cand.text);
                            if is_absolute_or_rooted(&p) {
                                p
                            } else {
                                effective_base.join(p)
                            }
                        };
                        if is_safe_device_sink(&candidate) {
                            continue;
                        }
                        if cand.is_command_head
                            && !cand.after_output_redirect
                            && is_system_executable_path(&candidate)
                        {
                            continue;
                        }
                        if !self.is_allowed_root(&candidate) {
                            return Ok(Some(candidate));
                        }
                    }
                }
            }

            if is_standalone_flag_tok {
                prev_flag = Some(text.to_owned());
            } else if !tok.is_command_head && !is_redirect_target {
                prev_flag = None;
            }
            idx += 1;
        }
        Ok(None)
    }

    fn evaluate_external_irreversible(
        &self,
        initiator: InitiatorKind,
        category: ExternalIrreversibleCategory,
        tool_name: &str,
        destructive_hint: bool,
    ) -> PolicyEvaluation {
        let hint_note = if destructive_hint {
            " (destructiveHint=true)"
        } else {
            ""
        };
        if self.external_action_policy == BotExternalActionPolicy::Auto {
            return PolicyEvaluation::new(
                PolicyOutcome::Allow,
                format!(
                    "external irreversible action `{tool_name}` [{}]{hint_note} allowed by external_action_policy=auto",
                    category.as_str()
                ),
            );
        }

        let context = format!(
            "external irreversible action `{tool_name}` [{}]{hint_note} gated by external_action_policy=ask",
            category.as_str()
        );
        self.gate_for_initiator(initiator, &context)
    }

    fn gate_for_initiator(
        &self,
        initiator: InitiatorKind,
        reason_prefix: &str,
    ) -> PolicyEvaluation {
        match initiator {
            InitiatorKind::Person => {
                PolicyEvaluation::new(PolicyOutcome::AskInteractive, reason_prefix)
            }
            InitiatorKind::Routine
            | InitiatorKind::Channel
            | InitiatorKind::Handoff
            | InitiatorKind::System => self.map_unattended(reason_prefix),
        }
    }

    fn map_unattended(&self, reason_prefix: &str) -> PolicyEvaluation {
        match self.effective_unattended_policy() {
            BotUnattendedPolicy::ParkNeedsYou => PolicyEvaluation::new(
                PolicyOutcome::ParkNeedsYou,
                format!("{reason_prefix}; unattended policy parks as needs-you"),
            ),
            BotUnattendedPolicy::FailClosed => PolicyEvaluation::new(
                PolicyOutcome::Deny,
                format!("{reason_prefix}; unattended policy fails closed"),
            ),
            BotUnattendedPolicy::Auto => PolicyEvaluation::new(
                PolicyOutcome::Allow,
                format!("{reason_prefix}; unattended policy auto-allows"),
            ),
        }
    }

    fn is_allowed_root(&self, candidate: &Path) -> bool {
        let Some(resolved_candidate) = resolve_path_for_containment(candidate) else {
            return false;
        };
        self.allowed_roots.iter().any(|root| {
            resolve_path_for_containment(root).is_some_and(|resolved_root| {
                resolved_path_is_under(&resolved_candidate, &resolved_root)
            })
        })
    }

    fn is_excluded(&self, candidate: &Path) -> bool {
        if self.excluded_folders.is_empty() {
            return false;
        }
        let Some(resolved_candidate) = resolve_path_for_containment(candidate) else {
            // Fail closed: cannot prove candidate lies outside excluded folders.
            return true;
        };
        self.excluded_folders.iter().any(|excluded| {
            let Some(resolved_excluded) = resolve_path_for_containment(excluded) else {
                // Fail closed if an excluded folder itself cannot be safely resolved.
                return true;
            };
            resolved_path_is_under(&resolved_candidate, &resolved_excluded)
        })
    }
}

/// Returns `true` iff `candidate` resolves inside (or equal to) `root`.
///
/// Performs lexical `.` / `..` normalization (without requiring `candidate` to exist on disk)
/// combined with component-by-component symlink/ancestor canonicalization for absolute paths so
/// traversal escapes (`..`), macOS `/tmp` -> `/private/tmp` aliases, Windows `\\?\` verbatim
/// prefixes, and dangling symlinks into excluded folders are handled accurately. Fails closed
/// (`false`) on empty paths, symlink loops, or exceeded symlink hop caps.
#[must_use]
pub fn is_path_under(candidate: &Path, root: &Path) -> bool {
    let Some(resolved_candidate) = resolve_path_for_containment(candidate) else {
        return false;
    };
    let Some(resolved_root) = resolve_path_for_containment(root) else {
        return false;
    };
    resolved_path_is_under(&resolved_candidate, &resolved_root)
}

fn resolved_path_is_under(resolved_candidate: &Path, resolved_root: &Path) -> bool {
    if leading_prefix(resolved_candidate) != leading_prefix(resolved_root) {
        return false;
    }
    if resolved_candidate.has_root() != resolved_root.has_root() {
        return false;
    }
    if resolved_root == Path::new(".") {
        return !matches!(
            resolved_candidate.components().next(),
            Some(Component::ParentDir)
        );
    }
    resolved_candidate
        .strip_prefix(resolved_root)
        .is_ok_and(|rest| !matches!(rest.components().next(), Some(Component::ParentDir)))
}

fn leading_prefix(path: &Path) -> Option<Prefix<'_>> {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => Some(prefix.kind()),
        _ => None,
    }
}

pub(crate) fn is_absolute_or_rooted(path: &Path) -> bool {
    path.is_absolute() || path.has_root()
}

fn looks_like_relative_fs_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_absolute_or_rooted(Path::new(trimmed)) {
        return false;
    }
    if trimmed.contains("://") {
        return false;
    }
    let bytes = trimmed.as_bytes();
    let has_windows_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if has_windows_drive {
        return true;
    }
    if let Some(colon_idx) = trimmed.find(':') {
        let first_sep = trimmed.find(['/', '\\']);
        if first_sep.is_none_or(|sep| colon_idx < sep) {
            return false;
        }
    }
    trimmed == "." || trimmed == ".." || trimmed.contains(['/', '\\'])
}

/// Classifies an external MCP/connector tool call into one of the 6 irreversible categories using
/// CopilotKit's first-verb rule (`docs/approvals.md`):
///
/// 1. `destructive_hint == true` always maps to [`ExternalIrreversibleCategory::ExternalDelete`].
/// 2. Namespace prefixes (`<ns>__` or a single non-verb `<ns>.`) are stripped and remaining
///    segments are tokenized into lowercase words (splitting on `_`, `-`, `.`, `/`, `:`,
///    whitespace, and camelCase boundaries).
/// 3. Tokens are scanned left-to-right to the **first recognized verb**:
///    - Read/safe/undo verbs (`get`, `list`, `read`, `fetch`, `search`, `unarchive`, `restore`,
///      etc.) short-circuit to `None` so names like `list_archived`, `unarchive`, or
///      `slack.get.post` never false-positive.
///    - Generic mutation verbs (`create`, `update`, `set`, `change`, `reset`, `put`, `add`,
///      `write`, etc.) classify compound irreversible operations by inspecting sibling target
///      nouns (e.g., `create_charge`, `put_bucket_policy`, `create_release`, `write_secret`,
///      `okta__password.reset`), while allowing ordinary content writes (`create_document`,
///      `edit_post`) and noun-only references (`okta__password_policy`).
///    - OpenAPI HTTP method prefixes like `POST_V1_...` (e.g. `STRIPE_POST_V1_PLANS_OVERVIEW`)
///      treat `post` before a version segment (`v1`, `v2`, ...) as an HTTP wrapper rather than
///      messaging `post`.
///    - Irreversible verbs map to their corresponding [`ExternalIrreversibleCategory`].
#[must_use]
pub fn classify_external_tool_verb(
    tool_name: &str,
    destructive_hint: bool,
) -> Option<ExternalIrreversibleCategory> {
    if destructive_hint {
        return Some(ExternalIrreversibleCategory::ExternalDelete);
    }

    let stripped = strip_tool_namespace(tool_name);
    let tokens = split_tool_tokens(stripped);
    if tokens.is_empty() {
        return None;
    }

    for (idx, token) in tokens.iter().enumerate() {
        let word = token.as_str();

        if is_safe_verb(word) {
            return None;
        }

        if is_generic_mutation_verb(word) {
            return classify_mutation_target_nouns(&tokens[..idx], &tokens[idx + 1..]);
        }

        if word == "post" {
            if tokens
                .get(idx + 1)
                .is_some_and(|next| is_api_version_token(next))
            {
                continue;
            }
            return Some(ExternalIrreversibleCategory::ExternalSendToOther);
        }

        if let Some(category) = match_irreversible_verb(word) {
            return Some(category);
        }
    }

    None
}

fn strip_tool_namespace(tool_name: &str) -> &str {
    let trimmed = tool_name.trim();
    if let Some((_, tail)) = trimmed.rsplit_once("__") {
        return tail;
    }
    if let Some((head, tail)) = trimmed.split_once(':') {
        let head_lower = head.to_ascii_lowercase();
        let head_is_verb = is_safe_verb(&head_lower)
            || is_generic_mutation_verb(&head_lower)
            || head_lower == "post"
            || match_irreversible_verb(&head_lower).is_some();
        if !head_is_verb && !tail.is_empty() {
            return tail;
        }
    }
    if let Some((head, tail)) = trimmed.split_once('.') {
        let head_lower = head.to_ascii_lowercase();
        let head_is_verb = is_safe_verb(&head_lower)
            || is_generic_mutation_verb(&head_lower)
            || head_lower == "post"
            || match_irreversible_verb(&head_lower).is_some();
        if !head_is_verb {
            return tail;
        }
    }
    trimmed
}

pub(super) fn has_file_uri_scheme(raw: &str) -> bool {
    raw.as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://"))
}

pub(super) fn strip_file_uri_to_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !has_file_uri_scheme(trimmed) {
        return None;
    }
    let after_scheme = &trimmed[7..];
    let path_part = if after_scheme.starts_with('/') {
        after_scheme
    } else {
        let slash = after_scheme.find('/')?;
        let authority = &after_scheme[..slash];
        if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
            return None;
        }
        &after_scheme[slash..]
    };
    let decoded = percent_decode_uri_path(path_part);
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        Some(decoded[1..].to_owned())
    } else {
        Some(decoded)
    }
}

fn percent_decode_uri_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_owned())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_bundled_short_c_flag(tok: &str) -> bool {
    tok.starts_with('-')
        && !tok.starts_with("--")
        && tok.len() >= 3
        && tok.ends_with('C')
        && tok[1..].bytes().all(|b| b.is_ascii_alphabetic())
}

fn is_safe_device_sink(path: &Path) -> bool {
    let Some(s) = path.to_str() else {
        return false;
    };
    matches!(
        s,
        "/dev/null" | "/dev/stdout" | "/dev/stderr" | "/dev/stdin" | "/dev/tty" | "/dev/zero"
    ) || s
        .strip_prefix("/dev/fd/")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        || s.eq_ignore_ascii_case("NUL")
}

const SYSTEM_EXEC_INVOCATION_ROOTS: &[&str] = &[
    "/bin",
    "/usr/bin",
    "/usr/local/bin",
    "/opt/homebrew/bin",
    "/sbin",
    "/usr/sbin",
];

const SYSTEM_EXEC_RESOLVED_ROOTS: &[&str] = &[
    "/bin",
    "/usr/bin",
    "/usr/local/bin",
    "/opt/homebrew/bin",
    "/sbin",
    "/usr/sbin",
    // OS distributions and package managers legitimately symlink system executables into
    // read-only lib/Cellar trees (e.g. Ubuntu 25.10+/26.04 `coreutils-from-uutils`
    // `/usr/bin/env` -> `/usr/lib/cargo/bin/coreutils/env`, Debian alternatives -> `/usr/lib/...`,
    // macOS Homebrew `/opt/homebrew/bin/*` -> `/opt/homebrew/Cellar/...`).
    "/usr/lib",
    "/usr/libexec",
    "/lib",
    "/usr/local/Cellar",
    "/opt/homebrew/Cellar",
];

fn is_system_executable_path(path: &Path) -> bool {
    if !is_absolute_or_rooted(path)
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return false;
    }
    let invoked_from_system_bin = SYSTEM_EXEC_INVOCATION_ROOTS.iter().any(|root| {
        let root_path = Path::new(root);
        path != root_path && path.starts_with(root_path)
    });
    if !invoked_from_system_bin {
        return false;
    }
    let Some(resolved) = resolve_path_for_containment(path) else {
        return false;
    };
    SYSTEM_EXEC_RESOLVED_ROOTS.iter().any(|root| {
        let root_path = Path::new(root);
        let canon_root =
            resolve_path_for_containment(root_path).unwrap_or_else(|| root_path.to_path_buf());
        resolved != canon_root && resolved.starts_with(&canon_root)
    })
}

fn is_shell_grammar_prefix(word: &str) -> bool {
    matches!(
        word,
        "{" | "}"
            | "!"
            | "if"
            | "then"
            | "elif"
            | "else"
            | "do"
            | "while"
            | "until"
            | "builtin"
            | "coproc"
    )
}

fn is_command_wrapper_head(head: &str) -> bool {
    let base = head.rsplit('/').next().unwrap_or(head);
    matches!(
        base,
        "env"
            | "command"
            | "exec"
            | "nohup"
            | "nice"
            | "time"
            | "timeout"
            | "sudo"
            | "xargs"
            | "doas"
            | "stdbuf"
            | "ionice"
            | "setsid"
            | "chrt"
            | "taskset"
    )
}

fn is_shell_eval_command_head(head: &str) -> bool {
    let base = head.rsplit('/').next().unwrap_or(head);
    matches!(
        base,
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "ash" | "eval" | "su"
    )
}

fn command_pipes_into_eval_or_exec(command: &str) -> bool {
    let mut parts = command.split('|');
    let _ = parts.next();
    for part in parts {
        // Skip empty parts from `||`.
        if part.is_empty() {
            continue;
        }
        for raw_word in part.split_whitespace() {
            let word = raw_word.trim_matches(['\'', '"', '(', ')']);
            if word.is_empty() || is_shell_grammar_prefix(word) || word.starts_with('-') {
                continue;
            }
            if word.contains('=') {
                continue;
            }
            let base = word.rsplit('/').next().unwrap_or(word);
            if is_shell_eval_command_head(base)
                || is_command_wrapper_head(base)
                || matches!(
                    base,
                    "python" | "python3" | "node" | "perl" | "ruby" | "php"
                )
            {
                return true;
            }
            break;
        }
    }
    false
}

fn is_sed_backup_suffix(arg: &str) -> bool {
    arg.is_empty()
        || (arg.starts_with('.')
            && arg.len() > 1
            && arg[1..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')))
}

/// Parses a short (possibly bundled) `sed` flag containing `-e` (e.g. `-e`, `-ne`, `-Ee'1e'`).
/// Returns `Some(None)` if `-e` expects the next token as the script, `Some(Some(attached))` if
/// the script is attached to the same token, or `None` if no `-e` flag appears before `-f`/`-i`.
fn extract_sed_bundled_e_flag(tok_text: &str) -> Option<Option<&str>> {
    if !tok_text.starts_with('-') || tok_text.starts_with("--") || tok_text.len() < 2 {
        return None;
    }
    let bytes = tok_text.as_bytes();
    for (idx, &b) in bytes.iter().enumerate().skip(1) {
        if b == b'e' {
            let rest = &tok_text[idx + 1..];
            return Some((!rest.is_empty()).then_some(rest));
        }
        if matches!(b, b'f' | b'i') {
            return None;
        }
        if !b.is_ascii_alphabetic() {
            return None;
        }
    }
    None
}

/// Parses a short (possibly bundled) `sed` flag containing `-f` before `-e`/`-i` (e.g. `-f`,
/// `-nf`, `-nf/etc/passwd`). Returns `Some(has_attached_value)`.
fn extract_sed_bundled_f_flag(tok_text: &str) -> Option<bool> {
    if !tok_text.starts_with('-') || tok_text.starts_with("--") || tok_text.len() < 2 {
        return None;
    }
    let bytes = tok_text.as_bytes();
    for (idx, &b) in bytes.iter().enumerate().skip(1) {
        if b == b'f' {
            return Some(idx + 1 < bytes.len());
        }
        if matches!(b, b'e' | b'i') {
            return None;
        }
        if !b.is_ascii_alphabetic() {
            return None;
        }
    }
    None
}

fn is_sed_expression_prev_flag(flag: &str) -> bool {
    matches!(flag, "-e" | "--expression") || matches!(extract_sed_bundled_e_flag(flag), Some(None))
}

fn flag_consumes_value_for_arg(cmd_base: Option<&str>, flag: Option<&str>, arg: &str) -> bool {
    let (Some(cmd), Some(f)) = (cmd_base, flag) else {
        return false;
    };
    if cmd == "sed" && f == "-i" {
        // BSD `sed -i ''` / `sed -i .bak` takes a backup suffix arg, whereas GNU `sed -i '1e' p`
        // treats the following token as the script. Only consume clear backup suffixes so GNU
        // scripts are never hidden from `is_dangerous_sed_script`.
        return is_sed_backup_suffix(arg);
    }
    flag_consumes_value(Some(cmd), Some(f))
}

fn flag_consumes_value(cmd_base: Option<&str>, flag: Option<&str>) -> bool {
    let (Some(cmd), Some(f)) = (cmd_base, flag) else {
        return false;
    };
    match cmd {
        "git" => matches!(
            f,
            "-m" | "--message" | "--grep" | "-S" | "-G" | "--format" | "--pretty" | "-F" | "-C"
        ),
        "rg" => {
            matches!(
                f,
                "-e" | "--regexp"
                    | "-f"
                    | "--file"
                    | "-g"
                    | "--glob"
                    | "-t"
                    | "-T"
                    | "-A"
                    | "-B"
                    | "-C"
                    | "-m"
            )
        }
        "grep" | "egrep" | "fgrep" => {
            matches!(
                f,
                "-e" | "--regexp" | "-f" | "--file" | "-A" | "-B" | "-C" | "-m"
            )
        }
        "sed" => {
            matches!(f, "-e" | "--expression" | "-f" | "--file")
                || matches!(extract_sed_bundled_e_flag(f), Some(None))
                || matches!(extract_sed_bundled_f_flag(f), Some(false))
        }
        "awk" | "gawk" | "nawk" | "mawk" => {
            matches!(
                f,
                "-F" | "--field-separator"
                    | "-v"
                    | "-f"
                    | "--file"
                    | "-e"
                    | "--source"
                    | "-E"
                    | "--exec"
            )
        }
        "cut" => matches!(f, "-d" | "--delimiter" | "-f" | "--fields" | "-c" | "-b"),
        _ => false,
    }
}

fn flag_supplies_pattern_or_script(cmd_base: Option<&str>, tok_text: &str) -> bool {
    let Some(cmd) = cmd_base else {
        return false;
    };
    let flag_name = tok_text.split('=').next().unwrap_or(tok_text);
    match cmd {
        "rg" | "grep" | "egrep" | "fgrep" => {
            matches!(flag_name, "-e" | "--regexp" | "-f" | "--file")
                || (tok_text.starts_with("-e") && tok_text.len() > 2)
                || (tok_text.starts_with("-f") && tok_text.len() > 2)
        }
        "sed" => {
            matches!(flag_name, "-e" | "--expression" | "-f" | "--file")
                || extract_sed_bundled_e_flag(tok_text).is_some()
                || extract_sed_bundled_f_flag(tok_text).is_some()
        }
        "awk" | "gawk" | "nawk" | "mawk" => {
            matches!(
                flag_name,
                "-f" | "--file" | "-e" | "--source" | "-E" | "--exec"
            ) || (tok_text.starts_with("-f") && tok_text.len() > 2)
                || (tok_text.starts_with("-e") && tok_text.len() > 2)
                || (tok_text.starts_with("-E") && tok_text.len() > 2)
        }
        _ => false,
    }
}

fn is_attached_value_short_flag(cmd_base: Option<&str>, tok_text: &str) -> bool {
    let Some(cmd) = cmd_base else {
        return false;
    };
    if tok_text.len() <= 2
        || !tok_text.starts_with('-')
        || tok_text.starts_with("--")
        || !tok_text.is_char_boundary(2)
    {
        return false;
    }
    let prefix = &tok_text[..2];
    match cmd {
        "awk" | "gawk" | "nawk" | "mawk" => matches!(prefix, "-F" | "-v" | "-f" | "-e" | "-E"),
        "cut" => matches!(prefix, "-d" | "-f" | "-c" | "-b"),
        "sed" => {
            matches!(prefix, "-e" | "-f" | "-i")
                || matches!(extract_sed_bundled_e_flag(tok_text), Some(Some(_)))
                || matches!(extract_sed_bundled_f_flag(tok_text), Some(true))
        }
        "rg" => matches!(prefix, "-e" | "-f" | "-g" | "-t" | "-T"),
        "grep" | "egrep" | "fgrep" => matches!(prefix, "-e" | "-f"),
        "git" => matches!(prefix, "-m" | "-S" | "-G" | "-C"),
        _ => false,
    }
}

fn is_benign_attached_flag_arg(cmd_base: Option<&str>, tok_text: &str) -> bool {
    let Some(cmd) = cmd_base else {
        return false;
    };
    if let Some((flag, val)) = tok_text.split_once('=') {
        return match cmd {
            "git" => matches!(flag, "--message" | "--grep" | "--format" | "--pretty"),
            "rg" => matches!(flag, "--regexp" | "--glob" | "-e" | "-g"),
            "grep" | "egrep" | "fgrep" => matches!(flag, "--regexp" | "-e"),
            "sed" => flag == "--expression" && !is_dangerous_sed_script(val),
            "awk" | "gawk" | "nawk" | "mawk" => {
                flag == "--field-separator" || (flag == "--source" && !is_dangerous_awk_script(val))
            }
            "cut" => flag == "--delimiter",
            _ => false,
        };
    }
    if tok_text.len() > 2
        && tok_text.starts_with('-')
        && !tok_text.starts_with("--")
        && tok_text.is_char_boundary(2)
    {
        let prefix = &tok_text[..2];
        let val = &tok_text[2..];
        return match cmd {
            "awk" | "gawk" | "nawk" | "mawk" => {
                prefix == "-F" || (prefix == "-e" && !is_dangerous_awk_script(val))
            }
            "cut" => prefix == "-d",
            "sed" => {
                matches!(
                    extract_sed_bundled_e_flag(tok_text),
                    Some(Some(script)) if !is_dangerous_sed_script(script)
                ) || prefix == "-i"
            }
            "rg" => matches!(prefix, "-e" | "-g"),
            "grep" | "egrep" | "fgrep" => prefix == "-e",
            "git" => matches!(prefix, "-m" | "-S" | "-G"),
            _ => false,
        };
    }
    false
}

/// Fail-closed `sed` script safety checker: rejects `w`/`W`/`r`/`R`/`e`/`E` commands, `s` commands
/// with `w`/`e` flags or unknown flags, unclosed delimiters/regexes, `>`, and unknown commands,
/// while allowing benign developer scripts like `sed -n '/^fn /p'`, `sed '1,10p'`, and
/// `sed 's|foo|/api/v1|g'`.
fn is_dangerous_sed_script(text: &str) -> bool {
    if text.contains('>') {
        return true;
    }
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut i = 0usize;

    let skip_delimited = |chars: &[char], start: usize, delim: char| -> Option<usize> {
        let mut k = start;
        let mut esc = false;
        while k < chars.len() {
            let c = chars[k];
            if esc {
                esc = false;
                k += 1;
                continue;
            }
            if c == '\\' {
                esc = true;
                k += 1;
                continue;
            }
            if c == delim {
                return Some(k + 1);
            }
            k += 1;
        }
        None
    };

    while i < len {
        // Skip whitespace and statement separators (`;`, `\n`, `{`, `}`).
        while i < len && (chars[i].is_whitespace() || matches!(chars[i], ';' | '{' | '}')) {
            i += 1;
        }
        if i >= len {
            break;
        }
        // Skip up to 2 addresses (numeric, `$`, `/regex/`, or `\c...c`) separated by `,` / `~` / `+`.
        for _ in 0..2 {
            while i < len && chars[i].is_whitespace() {
                i += 1;
            }
            if i >= len {
                break;
            }
            if chars[i].is_ascii_digit() || matches!(chars[i], '$' | '+' | '~') {
                while i < len && (chars[i].is_ascii_digit() || matches!(chars[i], '$' | '+' | '~'))
                {
                    i += 1;
                }
            } else if chars[i] == '/' {
                let Some(next_i) = skip_delimited(&chars, i + 1, '/') else {
                    return true;
                };
                i = next_i;
            } else if chars[i] == '\\' && i + 1 < len {
                let delim = chars[i + 1];
                let Some(next_i) = skip_delimited(&chars, i + 2, delim) else {
                    return true;
                };
                i = next_i;
            } else {
                break;
            }
            while i < len && chars[i].is_whitespace() {
                i += 1;
            }
            if i < len && chars[i] == ',' {
                i += 1;
            } else {
                break;
            }
        }
        while i < len && (chars[i].is_whitespace() || matches!(chars[i], '!' | '{' | '}')) {
            i += 1;
        }
        if i >= len {
            break;
        }
        if matches!(chars[i], ';' | '\n') {
            i += 1;
            continue;
        }
        let cmd = chars[i];
        i += 1;
        match cmd {
            'w' | 'W' | 'r' | 'R' | 'e' | 'E' => return true,
            's' | 'y' => {
                if i >= len {
                    return true;
                }
                let delim = chars[i];
                let Some(after_pat) = skip_delimited(&chars, i + 1, delim) else {
                    return true;
                };
                let Some(after_rep) = skip_delimited(&chars, after_pat, delim) else {
                    return true;
                };
                i = after_rep;
                while i < len && !matches!(chars[i], ';' | '\n' | '}') {
                    let fc = chars[i];
                    if cmd == 's' {
                        if !(fc.is_whitespace()
                            || fc.is_ascii_digit()
                            || matches!(fc, 'g' | 'p' | 'i' | 'I' | 'm' | 'M'))
                        {
                            // Reject `w`/`W`/`e`/`E` and any unrecognized `s` flag (fail-closed).
                            return true;
                        }
                    } else if !fc.is_whitespace() {
                        return true;
                    }
                    i += 1;
                }
            }
            'p' | 'P' | 'd' | 'D' | 'n' | 'N' | 'h' | 'H' | 'g' | 'G' | 'x' | 'q' | 'Q' | 'l'
            | '=' => {
                while i < len && !matches!(chars[i], ';' | '\n' | '}') {
                    if !chars[i].is_whitespace() && !chars[i].is_ascii_digit() {
                        return true;
                    }
                    i += 1;
                }
            }
            '#' | ':' | 'b' | 't' | 'T' => {
                while i < len && !matches!(chars[i], ';' | '\n' | '}') {
                    i += 1;
                }
            }
            _ => return true,
        }
    }
    false
}

/// Fail-closed `awk` script safety checker: rejects `system`, `getline`, `@load`, `@include`,
/// `>>`, `|&`, pipe `|` outside `/regex/` and `"string"`, and output redirection `>` inside print
/// statements or bare action bodies, while allowing common regex alternation (`/error|warn/`),
/// logical OR (`||`), and numeric comparisons (`NR > 1`, `if (NF > 1)`).
fn is_dangerous_awk_script(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut in_print_stmt = false;
    let mut expect_regex_ok = true;

    while i < len {
        let ch = chars[i];
        if ch.is_whitespace() {
            if ch == '\n' {
                in_print_stmt = false;
                expect_regex_ok = true;
            }
            i += 1;
            continue;
        }
        // String literal `"..."`
        if ch == '"' {
            i += 1;
            let mut esc = false;
            while i < len {
                if esc {
                    esc = false;
                } else if chars[i] == '\\' {
                    esc = true;
                } else if chars[i] == '"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            expect_regex_ok = false;
            continue;
        }
        // Regex literal `/.../` when in expression/pattern start position
        if ch == '/' && expect_regex_ok {
            i += 1;
            let mut esc = false;
            let mut in_class = false;
            while i < len {
                if esc {
                    esc = false;
                } else if chars[i] == '\\' {
                    esc = true;
                } else if chars[i] == '[' && !in_class {
                    in_class = true;
                } else if chars[i] == ']' && in_class {
                    in_class = false;
                } else if chars[i] == '/' && !in_class {
                    i += 1;
                    break;
                }
                i += 1;
            }
            expect_regex_ok = false;
            continue;
        }
        // Comment `# ...`
        if ch == '#' {
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // Directives `@load` / `@include`
        if ch == '@' {
            return true;
        }
        // Identifiers
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            let lower = ident.to_ascii_lowercase();
            if matches!(lower.as_str(), "system" | "getline" | "close") {
                return true;
            }
            if matches!(lower.as_str(), "print" | "printf") {
                in_print_stmt = true;
                expect_regex_ok = true;
            } else {
                expect_regex_ok = matches!(lower.as_str(), "in" | "return");
            }
            continue;
        }
        if ch == '|' {
            if chars.get(i + 1) == Some(&'|') {
                // Logical OR `||` is safe.
                i += 2;
                expect_regex_ok = true;
                continue;
            }
            // Single `|` or `|&` outside regex/string is a shell pipe/coprocess -> dangerous.
            return true;
        }
        if ch == '>' {
            if chars.get(i + 1) == Some(&'>') {
                // Append redirection `>>` -> dangerous.
                return true;
            }
            if chars.get(i + 1) == Some(&'=') {
                // Comparison `>=` is safe.
                i += 2;
                expect_regex_ok = true;
                continue;
            }
            if in_print_stmt || (brace_depth > 0 && paren_depth == 0) {
                return true;
            }
            i += 1;
            expect_regex_ok = true;
            continue;
        }
        if ch == '{' {
            brace_depth += 1;
            in_print_stmt = false;
            expect_regex_ok = true;
        } else if ch == '}' {
            brace_depth = brace_depth.saturating_sub(1);
            in_print_stmt = false;
            expect_regex_ok = true;
        } else if ch == '(' {
            paren_depth += 1;
            expect_regex_ok = true;
        } else if ch == ')' {
            paren_depth = paren_depth.saturating_sub(1);
            expect_regex_ok = false;
        } else if ch == ';' {
            in_print_stmt = false;
            expect_regex_ok = true;
        } else {
            expect_regex_ok = matches!(ch, '~' | '!' | ',' | '&' | '?' | ':' | '=' | '<');
        }
        i += 1;
    }
    false
}

fn is_benign_non_path_quoted_arg(
    cmd_base: Option<&str>,
    prev_flag: Option<&str>,
    positional_idx: Option<usize>,
    has_explicit_pattern_flag: bool,
    text: &str,
) -> bool {
    let Some(cmd) = cmd_base else {
        return false;
    };
    match cmd {
        "git" => matches!(
            prev_flag,
            Some("-m" | "--message" | "--grep" | "-S" | "-G" | "--format" | "--pretty")
        ),
        "rg" => {
            matches!(prev_flag, Some("-e" | "--regexp" | "-g" | "--glob"))
                || (!has_explicit_pattern_flag && positional_idx == Some(0))
        }
        "grep" | "egrep" | "fgrep" => {
            matches!(prev_flag, Some("-e" | "--regexp"))
                || (!has_explicit_pattern_flag && positional_idx == Some(0))
        }
        "sed" => {
            (prev_flag.is_some_and(is_sed_expression_prev_flag)
                || (!has_explicit_pattern_flag && positional_idx == Some(0)))
                && !is_dangerous_sed_script(text)
        }
        "awk" | "gawk" | "nawk" | "mawk" => {
            matches!(prev_flag, Some("-F" | "--field-separator"))
                || ((matches!(prev_flag, Some("-e" | "--source"))
                    || (!has_explicit_pattern_flag && positional_idx == Some(0)))
                    && !is_dangerous_awk_script(text))
        }
        "cut" => matches!(prev_flag, Some("-d" | "--delimiter")),
        "tr" => true,
        _ => false,
    }
}

fn is_pwd_subshell_inner(inner: &str) -> bool {
    let parts: Vec<&str> = inner.split_whitespace().collect();
    if parts.is_empty() {
        return false;
    }
    let head = parts[0].rsplit('/').next().unwrap_or(parts[0]);
    if head == "pwd"
        && parts[1..]
            .iter()
            .all(|p| matches!(*p, "-P" | "-L" | "--physical" | "--logical"))
    {
        return true;
    }
    parts.as_slice() == ["git", "rev-parse", "--show-toplevel"]
}

fn shell_glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn posix_strip_suffix(val: &str, pat: &str, longest: bool) -> String {
    let boundaries: Vec<usize> = val
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(val.len()))
        .collect();
    if longest {
        for &idx in &boundaries {
            if shell_glob_match(pat, &val[idx..]) {
                return val[..idx].to_owned();
            }
        }
    } else {
        for &idx in boundaries.iter().rev() {
            if shell_glob_match(pat, &val[idx..]) {
                return val[..idx].to_owned();
            }
        }
    }
    val.to_owned()
}

fn posix_strip_prefix(val: &str, pat: &str, longest: bool) -> String {
    let boundaries: Vec<usize> = val
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(val.len()))
        .collect();
    if longest {
        for &idx in boundaries.iter().rev() {
            if shell_glob_match(pat, &val[..idx]) {
                return val[idx..].to_owned();
            }
        }
    } else {
        for &idx in &boundaries {
            if shell_glob_match(pat, &val[..idx]) {
                return val[idx..].to_owned();
            }
        }
    }
    val.to_owned()
}

fn bash_substitute_param(val: &str, op_and_word: &str) -> Option<String> {
    let (global, rest) = if let Some(r) = op_and_word.strip_prefix("//") {
        (true, r)
    } else {
        let r = op_and_word.strip_prefix('/')?;
        (false, r)
    };
    let (pat, rep) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx + 1..]),
        None => (rest, ""),
    };
    if pat.is_empty() {
        return Some(val.to_owned());
    }
    if !pat.contains(['*', '?']) {
        return Some(if global {
            val.replace(pat, rep)
        } else {
            val.replacen(pat, rep, 1)
        });
    }
    // Simple glob substitution: find first/longest match for non-global.
    let boundaries: Vec<usize> = val
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(val.len()))
        .collect();
    for (si, &start) in boundaries.iter().enumerate() {
        for &end in boundaries[si..].iter().rev() {
            if end > start && shell_glob_match(pat, &val[start..end]) {
                return Some(format!("{}{rep}{}", &val[..start], &val[end..]));
            }
        }
    }
    Some(val.to_owned())
}

fn bash_substring_param(val: &str, op_and_word: &str) -> Option<String> {
    let rest = op_and_word.strip_prefix(':')?;
    let mut parts = rest.splitn(2, ':');
    let offset_str = parts.next()?.trim();
    let offset: isize = offset_str.parse().ok()?;
    let chars: Vec<char> = val.chars().collect();
    let len = chars.len() as isize;
    let start = if offset < 0 {
        (len + offset).clamp(0, len) as usize
    } else {
        offset.clamp(0, len) as usize
    };
    let end = if let Some(len_str) = parts.next() {
        let sub_len: isize = len_str.trim().parse().ok()?;
        if sub_len < 0 {
            (len + sub_len).clamp(start as isize, len) as usize
        } else {
            (start + sub_len as usize).min(chars.len())
        }
    } else {
        chars.len()
    };
    Some(chars[start..end].iter().collect())
}

fn find_matching_brace(s: &str, open_brace_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 1usize;
    let mut i = open_brace_idx + 1;
    while i < bytes.len() {
        if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{') {
            depth += 1;
            i += 2;
            continue;
        }
        if bytes[i] == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn replace_pwd_subshells(raw: &str, cwd: Option<&Path>) -> String {
    let Some(pwd) = cwd.and_then(Path::to_str) else {
        return raw.to_owned();
    };
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$'
            && bytes.get(i + 1) == Some(&b'(')
            && let Some(rel_close) = raw[i + 2..].find(')')
            && is_pwd_subshell_inner(&raw[i + 2..i + 2 + rel_close])
        {
            out.push_str(pwd);
            i += 2 + rel_close + 1;
            continue;
        }
        if bytes[i] == b'`'
            && let Some(rel_close) = raw[i + 1..].find('`')
            && is_pwd_subshell_inner(&raw[i + 1..i + 1 + rel_close])
        {
            out.push_str(pwd);
            i += 1 + rel_close + 1;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn expand_bare_vars(
    raw_val: &str,
    home_dir: Option<&Path>,
    cwd: Option<&Path>,
    include_empty_unknown: bool,
) -> Vec<String> {
    let mut out = String::with_capacity(raw_val.len());
    let mut out_empty_unknown = String::with_capacity(raw_val.len());
    let mut saw_unknown = false;
    let bytes = raw_val.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$'
            && let Some(&next_b) = bytes.get(i + 1)
        {
            if next_b.is_ascii_alphabetic() || next_b == b'_' {
                let mut end = i + 2;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }
                let name = &raw_val[i + 1..end];
                match name {
                    "HOME" => {
                        if let Some(h) = home_dir.and_then(Path::to_str) {
                            out.push_str(h);
                            out_empty_unknown.push_str(h);
                        } else {
                            out.push_str(&raw_val[i..end]);
                            out_empty_unknown.push_str(&raw_val[i..end]);
                        }
                    }
                    "PWD" => {
                        if let Some(p) = cwd.and_then(Path::to_str) {
                            out.push_str(p);
                            out_empty_unknown.push_str(p);
                        } else {
                            out.push_str(&raw_val[i..end]);
                            out_empty_unknown.push_str(&raw_val[i..end]);
                        }
                    }
                    _ => {
                        saw_unknown = true;
                        out.push_str(&raw_val[i..end]);
                        // Unknown shell variable may be unset/empty at runtime (`$EMPTY/Users/...`).
                    }
                }
                i = end;
                continue;
            }
            // R10-P1-3: Unset positional/special parameters (`$1`..`$9`, `$@`, `$*`, `$!`, etc.)
            // may expand to empty string at runtime (`cat $1/etc/passwd`, `cat $@/.ssh/id_rsa`).
            if matches!(
                next_b,
                b'0'..=b'9' | b'@' | b'*' | b'!' | b'?' | b'#' | b'$' | b'-'
            ) {
                saw_unknown = true;
                out.push_str(&raw_val[i..i + 2]);
                i += 2;
                continue;
            }
        }
        let ch = raw_val[i..].chars().next().unwrap();
        out.push(ch);
        out_empty_unknown.push(ch);
        i += ch.len_utf8();
    }

    let mut res = Vec::new();
    if !out.is_empty() {
        res.push(out);
    }
    if include_empty_unknown
        && saw_unknown
        && !out_empty_unknown.is_empty()
        && !res.contains(&out_empty_unknown)
    {
        res.push(out_empty_unknown);
    }
    res
}

/// Strips the first non-`pwd` command substitution (`$(...)` or `` `...` ``) from `raw` to model
/// empty command-substitution output regardless of what character follows (e.g.
/// `$(true)../outside`, `$(true)$HOME/.ssh/id_rsa`, `` `true`../outside ``).
fn strip_first_non_pwd_command_sub(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'(') {
            let mut j = i + 2;
            let mut depth = 1usize;
            while j < bytes.len() && depth > 0 {
                if bytes[j] == b'(' {
                    depth += 1;
                } else if bytes[j] == b')' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                j += 1;
            }
            if depth == 0 {
                let inner = &raw[i + 2..j];
                if !is_pwd_subshell_inner(inner) {
                    return Some(format!("{}{}", &raw[..i], &raw[j + 1..]));
                }
                i = j + 1;
                continue;
            }
        }
        if bytes[i] == b'`'
            && let Some(rel_end) = raw[i + 1..].find('`')
        {
            let close = i + 1 + rel_end;
            let inner = &raw[i + 1..close];
            if !is_pwd_subshell_inner(inner) {
                return Some(format!("{}{}", &raw[..i], &raw[close + 1..]));
            }
            i = close + 1;
            continue;
        }
        i += 1;
    }
    None
}

fn expand_shell_vars_recursive(
    raw_val: &str,
    home_dir: Option<&Path>,
    cwd: Option<&Path>,
    include_empty_unknown: bool,
    depth: u8,
    results: &mut Vec<String>,
) -> Result<(), &'static str> {
    const MAX_RESULTS: usize = 32;
    const MAX_DEPTH: u8 = 6;
    let normalized = replace_pwd_subshells(raw_val, cwd);
    let raw = normalized.as_str();

    // R10-P1-3: Model any non-`pwd` command substitution (`$(...)` or `` `...` ``) as potentially
    // expanding to `""` regardless of the following character (`$(true)../outside`,
    // `$(true)$HOME/.ssh/id_rsa`, `` `true`../outside ``).
    if include_empty_unknown && let Some(stripped) = strip_first_non_pwd_command_sub(raw) {
        if depth >= MAX_DEPTH {
            return Err("命令包含过深的嵌套命令替换，拒绝在受限策略下放行");
        }
        if !stripped.is_empty() {
            expand_shell_vars_recursive(
                &stripped,
                home_dir,
                cwd,
                include_empty_unknown,
                depth + 1,
                results,
            )?;
        }
    }

    if let Some(open_idx) = raw.find("${")
        && let Some(close_idx) = find_matching_brace(raw, open_idx + 1)
    {
        if depth >= MAX_DEPTH {
            return Err("命令包含过深的嵌套变量展开，拒绝在受限策略下放行");
        }
        let prefix = &raw[..open_idx];
        let body = &raw[open_idx + 2..close_idx];
        let suffix = &raw[close_idx + 1..];

        let var_end = body
            .bytes()
            .position(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
            .unwrap_or(body.len());
        let var_name = &body[..var_end];
        let op_and_word = &body[var_end..];

        let base_val = match var_name {
            "HOME" => home_dir.and_then(Path::to_str),
            "PWD" => cwd.and_then(Path::to_str),
            _ => None,
        };

        let mut next_inputs: Vec<String> = Vec::new();
        let mut overflow = false;
        let mut push_next = |s: String| {
            if !s.is_empty() && !next_inputs.contains(&s) {
                if next_inputs.len() >= MAX_RESULTS {
                    overflow = true;
                } else {
                    next_inputs.push(s);
                }
            }
        };

        if op_and_word.is_empty() {
            if let Some(v) = base_val {
                push_next(format!("{prefix}{v}{suffix}"));
            } else if include_empty_unknown {
                push_next(format!("{prefix}{suffix}"));
            }
        } else if let Some(word) = op_and_word
            .strip_prefix(":+")
            .or_else(|| op_and_word.strip_prefix('+'))
        {
            let mut word_expanded = Vec::new();
            expand_shell_vars_recursive(
                word,
                home_dir,
                cwd,
                include_empty_unknown,
                depth + 1,
                &mut word_expanded,
            )?;
            for w in word_expanded {
                push_next(format!("{prefix}{w}{suffix}"));
                if !prefix.is_empty() || !suffix.is_empty() {
                    push_next(w);
                }
            }
            if include_empty_unknown && base_val.is_none() {
                push_next(format!("{prefix}{suffix}"));
            }
        } else if let Some(word) = op_and_word
            .strip_prefix(":-")
            .or_else(|| op_and_word.strip_prefix(":="))
            .or_else(|| op_and_word.strip_prefix(":?"))
            .or_else(|| op_and_word.strip_prefix('-'))
            .or_else(|| op_and_word.strip_prefix('='))
            .or_else(|| op_and_word.strip_prefix('?'))
        {
            if let Some(v) = base_val {
                push_next(format!("{prefix}{v}{suffix}"));
            }
            let mut word_expanded = Vec::new();
            expand_shell_vars_recursive(
                word,
                home_dir,
                cwd,
                include_empty_unknown,
                depth + 1,
                &mut word_expanded,
            )?;
            for w in word_expanded {
                push_next(format!("{prefix}{w}{suffix}"));
                if !prefix.is_empty() || !suffix.is_empty() {
                    push_next(w);
                }
            }
        } else if let Some(pat) = op_and_word.strip_prefix("%%") {
            if let Some(v) = base_val {
                let stripped = posix_strip_suffix(v, pat, true);
                push_next(format!("{prefix}{stripped}{suffix}"));
                push_next(format!("{prefix}{v}{suffix}"));
            } else if include_empty_unknown {
                push_next(format!("{prefix}{suffix}"));
            }
        } else if let Some(pat) = op_and_word.strip_prefix('%') {
            if let Some(v) = base_val {
                let stripped = posix_strip_suffix(v, pat, false);
                push_next(format!("{prefix}{stripped}{suffix}"));
                push_next(format!("{prefix}{v}{suffix}"));
            } else if include_empty_unknown {
                push_next(format!("{prefix}{suffix}"));
            }
        } else if let Some(pat) = op_and_word.strip_prefix("##") {
            if let Some(v) = base_val {
                let stripped = posix_strip_prefix(v, pat, true);
                push_next(format!("{prefix}{stripped}{suffix}"));
                push_next(format!("{prefix}{v}{suffix}"));
            } else if include_empty_unknown {
                push_next(format!("{prefix}{suffix}"));
            }
        } else if let Some(pat) = op_and_word.strip_prefix('#') {
            if let Some(v) = base_val {
                let stripped = posix_strip_prefix(v, pat, false);
                push_next(format!("{prefix}{stripped}{suffix}"));
                push_next(format!("{prefix}{v}{suffix}"));
            } else if include_empty_unknown {
                push_next(format!("{prefix}{suffix}"));
            }
        } else if op_and_word.starts_with('/') {
            if let Some(v) = base_val {
                if let Some(sub) = bash_substitute_param(v, op_and_word) {
                    push_next(format!("{prefix}{sub}{suffix}"));
                }
                push_next(format!("{prefix}{v}{suffix}"));
            } else if include_empty_unknown {
                push_next(format!("{prefix}{suffix}"));
            }
        } else if op_and_word.starts_with(':') {
            if let Some(v) = base_val {
                if let Some(sub) = bash_substring_param(v, op_and_word) {
                    push_next(format!("{prefix}{sub}{suffix}"));
                }
                push_next(format!("{prefix}{v}{suffix}"));
            } else if include_empty_unknown {
                push_next(format!("{prefix}{suffix}"));
            }
        } else {
            // R9-P1-4: Any unhandled `${...}` operator (e.g. `${!X}`, `${X^^}`, `${#X}`) must
            // still expand known base values or model empty unknown expansion rather than
            // dropping subsequent `${HOME}` expansions in `suffix`.
            if let Some(v) = base_val {
                push_next(format!("{prefix}{v}{suffix}"));
            }
            if include_empty_unknown || base_val.is_none() {
                push_next(format!("{prefix}{suffix}"));
            }
        }

        drop(push_next);
        if overflow {
            return Err("命令包含过于复杂的变量展开，拒绝在受限策略下放行");
        }

        // Even when `!include_empty_unknown` and `base_val` is None, expand any remaining `${...}`
        // in `suffix` (e.g. `${X}${HOME}/.ssh/id_rsa`) so unknown prefix vars never mask `${HOME}`.
        if next_inputs.is_empty() && (suffix.contains("${") || suffix.contains('$')) {
            let mut suffix_expanded = Vec::new();
            expand_shell_vars_recursive(
                suffix,
                home_dir,
                cwd,
                include_empty_unknown,
                depth + 1,
                &mut suffix_expanded,
            )?;
            for exp_s in suffix_expanded {
                let s1 = format!("{prefix}${{{body}}}{exp_s}");
                if !s1.is_empty() && !next_inputs.contains(&s1) {
                    if next_inputs.len() >= MAX_RESULTS {
                        return Err("命令包含过于复杂的变量展开，拒绝在受限策略下放行");
                    }
                    next_inputs.push(s1);
                }
                if prefix.is_empty() && !exp_s.is_empty() && !next_inputs.contains(&exp_s) {
                    if next_inputs.len() >= MAX_RESULTS {
                        return Err("命令包含过于复杂的变量展开，拒绝在受限策略下放行");
                    }
                    next_inputs.push(exp_s);
                }
            }
        }

        if !next_inputs.is_empty() {
            for candidate in next_inputs {
                expand_shell_vars_recursive(
                    &candidate,
                    home_dir,
                    cwd,
                    include_empty_unknown,
                    depth + 1,
                    results,
                )?;
            }
            return Ok(());
        }
    }

    for candidate in expand_bare_vars(raw, home_dir, cwd, include_empty_unknown) {
        if !candidate.is_empty() && !results.contains(&candidate) {
            if results.len() >= MAX_RESULTS {
                return Err("命令包含过于复杂的变量展开，拒绝在受限策略下放行");
            }
            results.push(candidate);
        }
    }
    Ok(())
}

/// Expands `$HOME` / `$PWD`, `$(pwd)` / `` `pwd` ``, and POSIX/Bash `${VAR...}` parameter
/// expansions (including multiple/nested `${...}`, `${PWD%/*}`, `${PWD/a/b}`, `${HOME:0}`,
/// `${HOME:+word}`, `${UNSET:-word}`, and optional unknown-var/command-sub empty expansion) into
/// concrete candidate paths, failing closed when expansion caps are exceeded.
fn expand_home_vars_all_mode(
    raw_val: &str,
    home_dir: Option<&Path>,
    cwd: Option<&Path>,
    include_empty_unknown: bool,
) -> Result<Vec<String>, &'static str> {
    let mut results = Vec::new();
    expand_shell_vars_recursive(
        raw_val,
        home_dir,
        cwd,
        include_empty_unknown,
        0,
        &mut results,
    )?;
    Ok(results)
}

#[derive(Clone)]
struct ShellToken {
    text: String,
    has_unquoted_backtick: bool,
    has_unquoted_brace: bool,
    was_quoted: bool,
    starts_with_unquoted_dash: bool,
    unquoted_tilde_offsets: Vec<usize>,
    from_quoted_resplit: bool,
    in_shell_eval: bool,
    is_command_head: bool,
    after_output_redirect: bool,
    after_input_redirect: bool,
    child_chunks: Vec<(String, bool)>,
}

impl ShellToken {
    fn has_unquoted_tilde_at(&self, byte_offset: usize) -> bool {
        self.unquoted_tilde_offsets.contains(&byte_offset)
    }

    fn separator(text: String, from_quoted_resplit: bool, in_shell_eval: bool) -> Self {
        Self {
            text,
            has_unquoted_backtick: false,
            has_unquoted_brace: false,
            was_quoted: false,
            starts_with_unquoted_dash: false,
            unquoted_tilde_offsets: Vec::new(),
            from_quoted_resplit,
            in_shell_eval,
            is_command_head: false,
            after_output_redirect: false,
            after_input_redirect: false,
            child_chunks: Vec::new(),
        }
    }
}

struct ShellPathCandidate {
    text: String,
    allow_tilde: bool,
    from_quoted_resplit: bool,
    in_shell_eval: bool,
    is_command_head: bool,
    after_output_redirect: bool,
}

fn decode_ansi_c_escape(chars: &[char], backslash_idx: usize) -> (char, usize) {
    let Some(&next) = chars.get(backslash_idx + 1) else {
        return ('\\', backslash_idx + 1);
    };
    match next {
        'a' => ('\x07', backslash_idx + 2),
        'b' => ('\x08', backslash_idx + 2),
        'e' | 'E' => ('\x1b', backslash_idx + 2),
        'f' => ('\x0c', backslash_idx + 2),
        'n' => ('\n', backslash_idx + 2),
        'r' => ('\r', backslash_idx + 2),
        't' => ('\t', backslash_idx + 2),
        'v' => ('\x0b', backslash_idx + 2),
        '\\' => ('\\', backslash_idx + 2),
        '\'' => ('\'', backslash_idx + 2),
        '"' => ('"', backslash_idx + 2),
        'x' | 'u' | 'U' => {
            let max_digits = match next {
                'x' => 2,
                'u' => 4,
                _ => 8,
            };
            let mut val: u32 = 0;
            let mut count = 0usize;
            while count < max_digits
                && let Some(&dch) = chars.get(backslash_idx + 2 + count)
                && let Some(d) = dch.to_digit(16)
            {
                val = (val << 4) | d;
                count += 1;
            }
            if count > 0
                && let Some(decoded) = char::from_u32(val)
            {
                (decoded, backslash_idx + 2 + count)
            } else {
                (next, backslash_idx + 2)
            }
        }
        '0'..='7' => {
            let mut val: u32 = 0;
            let mut count = 0usize;
            while count < 3
                && let Some(&dch) = chars.get(backslash_idx + 1 + count)
                && let Some(d) = dch.to_digit(8)
            {
                val = (val << 3) | d;
                count += 1;
            }
            if let Some(decoded) = char::from_u32(val & 0xFF) {
                (decoded, backslash_idx + 1 + count)
            } else {
                (next, backslash_idx + 2)
            }
        }
        _ => (next, backslash_idx + 2),
    }
}

fn expand_shell_braces_inner(
    raw: &str,
    depth: u8,
    out: &mut Vec<String>,
) -> Result<(), &'static str> {
    const MAX_BRACES: usize = 32;
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let mut found: Option<(usize, usize, Vec<&str>)> = None;
    while i < bytes.len() {
        if bytes[i] == b'{' && !(i > 0 && bytes[i - 1] == b'$') {
            let mut j = i + 1;
            let mut brace_depth = 1usize;
            let mut commas = Vec::new();
            while j < bytes.len() && brace_depth > 0 {
                if bytes[j] == b'{' {
                    brace_depth += 1;
                } else if bytes[j] == b'}' {
                    brace_depth -= 1;
                    if brace_depth == 0 {
                        break;
                    }
                } else if bytes[j] == b',' && brace_depth == 1 {
                    commas.push(j);
                }
                j += 1;
            }
            if brace_depth == 0 && !commas.is_empty() {
                let mut items = Vec::with_capacity(commas.len() + 1);
                let mut start = i + 1;
                for cpos in commas {
                    items.push(&raw[start..cpos]);
                    start = cpos + 1;
                }
                items.push(&raw[start..j]);
                found = Some((i, j, items));
                break;
            }
        }
        i += 1;
    }
    if let Some((open, close, items)) = found {
        if depth >= 3 {
            return Err("命令包含过深的嵌套大括号展开，拒绝在受限策略下放行");
        }
        let prefix = &raw[..open];
        let suffix = &raw[close + 1..];
        for item in items {
            if out.len() >= MAX_BRACES {
                return Err("命令包含过多的大括号展开分支，拒绝在受限策略下放行");
            }
            let combined = format!("{prefix}{item}{suffix}");
            expand_shell_braces_inner(&combined, depth + 1, out)?;
        }
    } else if !raw.is_empty() && !out.contains(&raw.to_owned()) {
        if out.len() >= MAX_BRACES {
            return Err("命令包含过多的大括号展开分支，拒绝在受限策略下放行");
        }
        out.push(raw.to_owned());
    }
    Ok(())
}

fn expand_shell_braces(raw: &str) -> Result<Vec<String>, &'static str> {
    let mut out = Vec::new();
    expand_shell_braces_inner(raw, 0, &mut out)?;
    if out.is_empty() && !raw.is_empty() {
        out.push(raw.to_owned());
    }
    Ok(out)
}

fn looks_like_windows_backslash_path(current: &str) -> bool {
    let bytes = current.as_bytes();
    (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || current.contains(":\\")
        || current.starts_with("\\\\")
}

/// Flattens top-level `ShellToken`s and their inline `child_chunks` up to depth 3 for
/// over-approximating `excluded_folders` scans, failing closed if eval chunks exceed depth 3.
fn flatten_shell_tokens(tokens: &[ShellToken], depth: u8) -> Result<Vec<ShellToken>, &'static str> {
    let mut out = Vec::with_capacity(tokens.len());
    for tok in tokens {
        out.push(tok.clone());
        for (chunk, chunk_is_eval) in &tok.child_chunks {
            if depth < 3 {
                let child = tokenize_shell_words(chunk, depth + 1, *chunk_is_eval);
                out.extend(flatten_shell_tokens(&child, depth + 1)?);
            } else if *chunk_is_eval && quoted_chunk_needs_resplit(chunk) {
                return Err("嵌套子命令层级过深，拒绝在受限策略下放行");
            }
        }
    }
    Ok(out)
}

/// Returns `true` when `flag` consumes the following argument token for the specific wrapper
/// command `wrapper_base`. Keeping this per-wrapper prevents boolean flags such as `time -p`,
/// `command -p`, or `xargs -p/-t/-r` from swallowing the wrapped command head (`cd`, `sed`, `awk`).
fn wrapper_flag_consumes_value(wrapper_base: Option<&str>, flag: &str) -> bool {
    match wrapper_base {
        Some("env") => matches!(
            flag,
            "-u" | "--unset"
                | "-C"
                | "--chdir"
                | "--block-signal"
                | "--default-signal"
                | "--ignore-signal"
        ),
        Some("command" | "nohup" | "setsid" | "chrt") => false,
        Some("time") => matches!(flag, "-f" | "--format" | "-o" | "--output"),
        Some("exec") => flag == "-a",
        Some("nice") => matches!(flag, "-n" | "--adjustment"),
        Some("timeout") => matches!(flag, "-k" | "--kill-after" | "-s" | "--signal"),
        Some("sudo") => matches!(
            flag,
            "-u" | "--user"
                | "-g"
                | "--group"
                | "-C"
                | "--close-from"
                | "-D"
                | "--chdir"
                | "-R"
                | "--chroot"
                | "-h"
                | "--host"
                | "-p"
                | "--prompt"
                | "-r"
                | "--role"
                | "-t"
                | "--type"
                | "-T"
                | "--command-timeout"
                | "-U"
                | "--other-user"
        ),
        Some("doas") => matches!(flag, "-u" | "-C"),
        Some("xargs") => matches!(
            flag,
            "-I" | "--replace"
                | "-L"
                | "--max-lines"
                | "-n"
                | "--max-args"
                | "-P"
                | "--max-procs"
                | "-d"
                | "--delimiter"
                | "-a"
                | "--arg-file"
                | "-E"
                | "-s"
                | "--max-chars"
        ),
        Some("stdbuf") => matches!(
            flag,
            "-i" | "--input" | "-o" | "--output" | "-e" | "--error"
        ),
        Some("ionice") => {
            matches!(
                flag,
                "-c" | "--class" | "-n" | "--classdata" | "-p" | "-P" | "-u"
            )
        }
        Some("taskset") => matches!(flag, "-c" | "--cpu-list"),
        _ => false,
    }
}

/// Tokenizes a shell command into words + compound separators (`;`, `&&`, `||`, `|`, `\n`),
/// preserving quote provenance, ANSI-C `$'...'` / locale `$"..."` quoting, `$(...)` and backtick
/// command substitutions, POSIX exec wrappers, shell grammar keywords, input/output redirection
/// targets, Windows drive/UNC backslashes, and inline `child_chunks` (fail-closed by default).
fn tokenize_shell_words(command: &str, depth: u8, in_shell_eval: bool) -> Vec<ShellToken> {
    let pipes_into_eval = depth == 0 && command_pipes_into_eval_or_exec(command);
    let mut raw_tokens = Vec::new();
    let mut current = String::new();
    let mut current_child_chunks: Vec<(String, bool)> = Vec::new();
    let mut in_single = false;
    let mut in_ansi_c_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut current_was_quoted = false;
    let mut current_starts_with_unquoted_dash = false;
    let mut current_has_unquoted_backtick = false;
    let mut current_has_unquoted_brace = false;
    let mut current_unquoted_tilde_offsets: Vec<usize> = Vec::new();
    let mut at_stmt_start = true;
    let mut stmt_cmd_head: Option<String> = None;
    let mut in_wrapper_prefix = false;
    let mut wrapper_cmd_base: Option<String> = None;
    let mut wrapper_skip_next_arg = false;
    let mut wrapper_expect_duration = false;
    let mut wrapper_split_string = false;
    let mut stmt_positional_idx: usize = 0;
    let mut prev_flag: Option<String> = None;
    let mut has_explicit_pattern_flag = false;
    let mut next_after_output_redirect = false;
    let mut current_after_output_redirect = false;
    let mut next_after_input_redirect = false;
    let mut current_after_input_redirect = false;

    let chars: Vec<char> = command.chars().collect();
    let mut i = 0usize;
    #[allow(clippy::too_many_arguments)]
    let flush_current = |current: &mut String,
                         current_child_chunks: &mut Vec<(String, bool)>,
                         current_was_quoted: &mut bool,
                         current_starts_with_unquoted_dash: &mut bool,
                         current_has_unquoted_backtick: &mut bool,
                         current_has_unquoted_brace: &mut bool,
                         current_unquoted_tilde_offsets: &mut Vec<usize>,
                         at_stmt_start: &mut bool,
                         stmt_cmd_head: &mut Option<String>,
                         in_wrapper_prefix: &mut bool,
                         wrapper_cmd_base: &mut Option<String>,
                         wrapper_skip_next_arg: &mut bool,
                         wrapper_expect_duration: &mut bool,
                         wrapper_split_string: &mut bool,
                         stmt_positional_idx: &mut usize,
                         prev_flag: &mut Option<String>,
                         has_explicit_pattern_flag: &mut bool,
                         current_after_output_redirect: &mut bool,
                         current_after_input_redirect: &mut bool,
                         raw_tokens: &mut Vec<ShellToken>| {
        if current.is_empty() && !*current_was_quoted {
            *current_starts_with_unquoted_dash = false;
            *current_has_unquoted_backtick = false;
            *current_has_unquoted_brace = false;
            current_unquoted_tilde_offsets.clear();
            *current_after_output_redirect = false;
            *current_after_input_redirect = false;
            return;
        }
        let text = std::mem::take(current);
        let is_redirect = *current_after_output_redirect || *current_after_input_redirect;
        let is_env_assign = (*at_stmt_start || *in_wrapper_prefix)
            && !is_redirect
            && !*current_was_quoted
            && split_assignment_outside_braces(&text).is_some_and(|(lhs, _)| {
                !lhs.is_empty()
                    && (lhs.as_bytes()[0].is_ascii_alphabetic() || lhs.as_bytes()[0] == b'_')
                    && lhs.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            });

        let mut is_cmd_head = false;
        let mut forced_eval_arg = false;
        let mut is_grammar_prefix = false;
        if is_redirect || is_env_assign {
            // Keep statement-head tracking intact across env assignments and redirects.
        } else if *in_wrapper_prefix {
            if *wrapper_split_string {
                *wrapper_split_string = false;
                forced_eval_arg = true;
            } else if *wrapper_skip_next_arg {
                *wrapper_skip_next_arg = false;
            } else if text == "--" {
                *in_wrapper_prefix = false;
                *wrapper_cmd_base = None;
                *wrapper_expect_duration = false;
                *at_stmt_start = true;
            } else if *current_starts_with_unquoted_dash && text.starts_with('-') {
                if wrapper_cmd_base.as_deref() == Some("env")
                    && (text == "-S" || text == "--split-string")
                {
                    *wrapper_split_string = true;
                } else if wrapper_cmd_base.as_deref() == Some("env")
                    && let Some(split_val) = text
                        .strip_prefix("--split-string=")
                        .or_else(|| text.strip_prefix("-S"))
                    && !split_val.is_empty()
                {
                    current_child_chunks.push((split_val.to_owned(), true));
                } else if !text.contains('=')
                    && wrapper_flag_consumes_value(wrapper_cmd_base.as_deref(), text.as_str())
                {
                    *wrapper_skip_next_arg = true;
                }
            } else if *wrapper_expect_duration {
                *wrapper_expect_duration = false;
            } else if !*current_was_quoted && is_shell_grammar_prefix(&text) {
                is_grammar_prefix = true;
            } else if is_command_wrapper_head(&text) {
                is_cmd_head = true;
                let base = text.rsplit('/').next().unwrap_or(&text);
                *wrapper_cmd_base = Some(base.to_owned());
                *wrapper_expect_duration = base == "timeout";
            } else {
                is_cmd_head = true;
                *stmt_cmd_head = Some(text.clone());
                *at_stmt_start = false;
                *in_wrapper_prefix = false;
                *wrapper_cmd_base = None;
                *wrapper_expect_duration = false;
                *stmt_positional_idx = 0;
                *prev_flag = None;
                *has_explicit_pattern_flag = false;
            }
        } else if *at_stmt_start {
            if !*current_was_quoted && is_shell_grammar_prefix(&text) {
                is_grammar_prefix = true;
            } else if is_command_wrapper_head(&text) {
                is_cmd_head = true;
                *in_wrapper_prefix = true;
                let base = text.rsplit('/').next().unwrap_or(&text);
                *wrapper_cmd_base = Some(base.to_owned());
                *wrapper_expect_duration = base == "timeout";
            } else {
                is_cmd_head = true;
                *stmt_cmd_head = Some(text.clone());
                *at_stmt_start = false;
                *stmt_positional_idx = 0;
                *prev_flag = None;
                *has_explicit_pattern_flag = false;
            }
        } else if !*current_was_quoted
            && stmt_cmd_head
                .as_deref()
                .map(|h| h.rsplit('/').next().unwrap_or(h))
                == Some("find")
            && matches!(text.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
        {
            // `find . -exec <cmd> ... \;` starts a nested command head.
            *at_stmt_start = true;
            *stmt_cmd_head = None;
            *in_wrapper_prefix = false;
            *wrapper_cmd_base = None;
            *stmt_positional_idx = 0;
            *prev_flag = None;
            *has_explicit_pattern_flag = false;
        }

        let cmd_base = stmt_cmd_head
            .as_deref()
            .map(|h| h.rsplit('/').next().unwrap_or(h));
        let is_dash_tok = !is_cmd_head
            && !is_redirect
            && !is_env_assign
            && !is_grammar_prefix
            && !*in_wrapper_prefix
            && *current_starts_with_unquoted_dash
            && text.len() >= 2;
        let is_attached_flag_eq = is_dash_tok && text.contains('=');
        let is_attached_short_flag = is_dash_tok
            && !is_attached_flag_eq
            && !text.starts_with("--")
            && is_attached_value_short_flag(cmd_base, &text);
        let is_standalone_flag_tok = is_dash_tok && !is_attached_flag_eq && !is_attached_short_flag;

        if is_dash_tok && flag_supplies_pattern_or_script(cmd_base, &text) {
            *has_explicit_pattern_flag = true;
        }

        let cur_positional_idx = if !is_cmd_head
            && !is_redirect
            && !is_env_assign
            && !is_grammar_prefix
            && !*in_wrapper_prefix
            && !is_dash_tok
            && !flag_consumes_value_for_arg(cmd_base, prev_flag.as_deref(), &text)
        {
            let p = *stmt_positional_idx;
            *stmt_positional_idx += 1;
            Some(p)
        } else {
            None
        };

        // R10-P1-2: Fail-closed `chunk_is_eval`! Every resplit quoted chunk defaults to
        // `in_shell_eval` (`true`) UNLESS at depth 0 it is explicitly verified as a benign
        // non-path / non-eval argument (e.g. `git -m`, `rg` pattern, safe `sed`/`awk` script,
        // `cut -d`, `tr`, or `echo`/`printf` without an eval pipe target).
        if (*current_was_quoted || forced_eval_arg) && quoted_chunk_needs_resplit(&text) {
            let is_explicitly_benign_non_eval = depth == 0
                && in_shell_eval
                && !forced_eval_arg
                && !is_redirect
                && !is_cmd_head
                && !*in_wrapper_prefix
                && ((is_attached_flag_eq || is_attached_short_flag)
                    && is_benign_attached_flag_arg(cmd_base, &text)
                    || is_benign_non_path_quoted_arg(
                        cmd_base,
                        prev_flag.as_deref(),
                        cur_positional_idx,
                        *has_explicit_pattern_flag,
                        &text,
                    )
                    || (matches!(cmd_base, Some("echo" | "printf")) && !pipes_into_eval));
            let chunk_is_eval = in_shell_eval && !is_explicitly_benign_non_eval;
            current_child_chunks.push((text.clone(), chunk_is_eval));
        }

        if is_standalone_flag_tok {
            *prev_flag = Some(text.clone());
        } else if !is_cmd_head && !is_redirect && !is_env_assign && !is_grammar_prefix {
            *prev_flag = None;
        }

        raw_tokens.push(ShellToken {
            text,
            has_unquoted_backtick: *current_has_unquoted_backtick,
            has_unquoted_brace: *current_has_unquoted_brace,
            was_quoted: *current_was_quoted,
            starts_with_unquoted_dash: *current_starts_with_unquoted_dash,
            unquoted_tilde_offsets: std::mem::take(current_unquoted_tilde_offsets),
            from_quoted_resplit: depth > 0,
            in_shell_eval,
            is_command_head: is_cmd_head,
            after_output_redirect: *current_after_output_redirect,
            after_input_redirect: *current_after_input_redirect,
            child_chunks: std::mem::take(current_child_chunks),
        });
        *current_was_quoted = false;
        *current_starts_with_unquoted_dash = false;
        *current_has_unquoted_backtick = false;
        *current_has_unquoted_brace = false;
        *current_after_output_redirect = false;
        *current_after_input_redirect = false;
    };

    while i < chars.len() {
        let ch = chars[i];
        if escape {
            current.push(ch);
            escape = false;
            i += 1;
            continue;
        }
        if ch == '\\' && in_ansi_c_single {
            let (decoded, next_i) = decode_ansi_c_escape(&chars, i);
            current.push(decoded);
            i = next_i;
            continue;
        }
        if ch == '\\' && !in_single {
            if looks_like_windows_backslash_path(&current)
                || (current.is_empty() && chars.get(i + 1) == Some(&'\\'))
            {
                current.push('\\');
                i += 1;
                continue;
            }
            escape = true;
            i += 1;
            continue;
        }
        // R8-P1-2: Handle ANSI-C `$'...'` and locale `$"..."` quoting without leaving a stray `$`.
        if !in_single && !in_double && ch == '$' && matches!(chars.get(i + 1), Some('\'' | '"')) {
            if current.is_empty() {
                if next_after_output_redirect {
                    current_after_output_redirect = true;
                    next_after_output_redirect = false;
                }
                if next_after_input_redirect {
                    current_after_input_redirect = true;
                    next_after_input_redirect = false;
                }
            }
            if chars[i + 1] == '\'' {
                in_single = true;
                in_ansi_c_single = true;
            } else {
                in_double = true;
            }
            current_was_quoted = true;
            i += 2;
            continue;
        }
        // R8-P1-2 / R9-P1-3 / R10-P0-1: Keep `$(...)` intact inside enclosing tokens while
        // attaching inner subshell bodies inline to `current_child_chunks` with `chunk_is_eval = true`.
        if !in_single && ch == '$' && chars.get(i + 1) == Some(&'(') {
            if current.is_empty() {
                if next_after_output_redirect {
                    current_after_output_redirect = true;
                    next_after_output_redirect = false;
                }
                if next_after_input_redirect {
                    current_after_input_redirect = true;
                    next_after_input_redirect = false;
                }
            }
            let mut j = i + 2;
            let mut paren_depth = 1usize;
            let mut sub_single = false;
            let mut sub_double = false;
            let mut sub_escape = false;
            let mut inner = String::new();
            while j < chars.len() && paren_depth > 0 {
                let c = chars[j];
                if sub_escape {
                    inner.push(c);
                    sub_escape = false;
                    j += 1;
                    continue;
                }
                if c == '\\' && !sub_single {
                    inner.push(c);
                    sub_escape = true;
                    j += 1;
                    continue;
                }
                if c == '\'' && !sub_double {
                    sub_single = !sub_single;
                    inner.push(c);
                    j += 1;
                    continue;
                }
                if c == '"' && !sub_single {
                    sub_double = !sub_double;
                    inner.push(c);
                    j += 1;
                    continue;
                }
                if !sub_single && !sub_double {
                    if c == '(' {
                        paren_depth += 1;
                    } else if c == ')' {
                        paren_depth -= 1;
                        if paren_depth == 0 {
                            j += 1;
                            break;
                        }
                    }
                }
                inner.push(c);
                j += 1;
            }
            if paren_depth == 0 {
                let inner_is_pwd = is_pwd_subshell_inner(&inner);
                current.push_str("$(");
                current.push_str(&inner);
                current.push(')');
                if !inner.trim().is_empty() {
                    current_child_chunks.push((inner, true));
                }
                if matches!(chars.get(j), Some('/' | '\\')) {
                    let mut k = j + 1;
                    let mut suffix = String::new();
                    let mut s_single = false;
                    let mut s_double = false;
                    let mut s_escape = false;
                    while k < chars.len() {
                        let c = chars[k];
                        if s_escape {
                            suffix.push(c);
                            s_escape = false;
                            k += 1;
                            continue;
                        }
                        if c == '\\' && !s_single {
                            s_escape = true;
                            k += 1;
                            continue;
                        }
                        if in_double && c == '"' {
                            break;
                        }
                        if !in_double {
                            if c == '\'' && !s_double {
                                s_single = !s_single;
                                k += 1;
                                continue;
                            }
                            if c == '"' && !s_single {
                                s_double = !s_double;
                                k += 1;
                                continue;
                            }
                            if !s_single
                                && !s_double
                                && (c.is_whitespace()
                                    || matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>'))
                            {
                                break;
                            }
                        }
                        suffix.push(c);
                        k += 1;
                    }
                    if !suffix.is_empty() {
                        if !inner_is_pwd {
                            raw_tokens.push(ShellToken {
                                text: format!("/{suffix}"),
                                has_unquoted_backtick: false,
                                has_unquoted_brace: false,
                                was_quoted: false,
                                starts_with_unquoted_dash: false,
                                unquoted_tilde_offsets: Vec::new(),
                                from_quoted_resplit: depth > 0,
                                in_shell_eval: true,
                                is_command_head: false,
                                after_output_redirect: current_after_output_redirect,
                                after_input_redirect: current_after_input_redirect,
                                child_chunks: Vec::new(),
                            });
                        }
                        raw_tokens.push(ShellToken {
                            text: suffix,
                            has_unquoted_backtick: false,
                            has_unquoted_brace: false,
                            was_quoted: false,
                            starts_with_unquoted_dash: false,
                            unquoted_tilde_offsets: Vec::new(),
                            from_quoted_resplit: depth > 0,
                            in_shell_eval: true,
                            is_command_head: false,
                            after_output_redirect: current_after_output_redirect,
                            after_input_redirect: current_after_input_redirect,
                            child_chunks: Vec::new(),
                        });
                    }
                }
                i = j;
                continue;
            }
        }
        // R9-P1-2 / R9-P1-3 / R10-P0-1: Scan unescaped backtick command substitutions `` `...` ``
        // outside single quotes and attach their inner body inline with `chunk_is_eval = true`.
        if !in_single && ch == '`' {
            if current.is_empty() {
                if next_after_output_redirect {
                    current_after_output_redirect = true;
                    next_after_output_redirect = false;
                }
                if next_after_input_redirect {
                    current_after_input_redirect = true;
                    next_after_input_redirect = false;
                }
            }
            let mut j = i + 1;
            let mut bt_escape = false;
            let mut inner = String::new();
            let mut closed = false;
            while j < chars.len() {
                let c = chars[j];
                if bt_escape {
                    inner.push(c);
                    bt_escape = false;
                    j += 1;
                    continue;
                }
                if c == '\\' {
                    if matches!(chars.get(j + 1), Some('`' | '\\' | '$')) {
                        bt_escape = true;
                        j += 1;
                        continue;
                    }
                    inner.push(c);
                    j += 1;
                    continue;
                }
                if c == '`' {
                    closed = true;
                    j += 1;
                    break;
                }
                inner.push(c);
                j += 1;
            }
            if closed {
                let inner_is_pwd = is_pwd_subshell_inner(&inner);
                current_has_unquoted_backtick = true;
                current.push('`');
                current.push_str(&inner);
                current.push('`');
                if !inner.trim().is_empty() {
                    current_child_chunks.push((inner, true));
                }
                if matches!(chars.get(j), Some('/' | '\\')) {
                    let mut k = j + 1;
                    let mut suffix = String::new();
                    let mut s_single = false;
                    let mut s_double = false;
                    let mut s_escape = false;
                    while k < chars.len() {
                        let c = chars[k];
                        if s_escape {
                            suffix.push(c);
                            s_escape = false;
                            k += 1;
                            continue;
                        }
                        if c == '\\' && !s_single {
                            s_escape = true;
                            k += 1;
                            continue;
                        }
                        if in_double && c == '"' {
                            break;
                        }
                        if !in_double {
                            if c == '\'' && !s_double {
                                s_single = !s_single;
                                k += 1;
                                continue;
                            }
                            if c == '"' && !s_single {
                                s_double = !s_double;
                                k += 1;
                                continue;
                            }
                            if !s_single
                                && !s_double
                                && (c.is_whitespace()
                                    || matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>'))
                            {
                                break;
                            }
                        }
                        suffix.push(c);
                        k += 1;
                    }
                    if !suffix.is_empty() && !inner_is_pwd {
                        raw_tokens.push(ShellToken {
                            text: format!("/{suffix}"),
                            has_unquoted_backtick: false,
                            has_unquoted_brace: false,
                            was_quoted: false,
                            starts_with_unquoted_dash: false,
                            unquoted_tilde_offsets: Vec::new(),
                            from_quoted_resplit: depth > 0,
                            in_shell_eval: true,
                            is_command_head: false,
                            after_output_redirect: current_after_output_redirect,
                            after_input_redirect: current_after_input_redirect,
                            child_chunks: Vec::new(),
                        });
                    }
                }
                i = j;
                continue;
            }
        }
        if ch == '\'' && !in_double {
            if current.is_empty() {
                if next_after_output_redirect {
                    current_after_output_redirect = true;
                    next_after_output_redirect = false;
                }
                if next_after_input_redirect {
                    current_after_input_redirect = true;
                    next_after_input_redirect = false;
                }
            }
            in_single = !in_single;
            if !in_single {
                in_ansi_c_single = false;
            }
            current_was_quoted = true;
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            if current.is_empty() {
                if next_after_output_redirect {
                    current_after_output_redirect = true;
                    next_after_output_redirect = false;
                }
                if next_after_input_redirect {
                    current_after_input_redirect = true;
                    next_after_input_redirect = false;
                }
            }
            in_double = !in_double;
            current_was_quoted = true;
            i += 1;
            continue;
        }
        if !in_single
            && !in_double
            && (ch.is_whitespace() || matches!(ch, ';' | '|' | '&' | '(' | ')' | '<' | '>'))
        {
            // Swallow numeric fd prefix (`2>`, `1>>`, `0<`) right before `>` / `<` so it doesn't
            // pollute command head detection.
            let is_fd_prefix = matches!(ch, '>' | '<')
                && !current.is_empty()
                && !current_was_quoted
                && current.bytes().all(|b| b.is_ascii_digit());
            if is_fd_prefix {
                current.clear();
            } else {
                flush_current(
                    &mut current,
                    &mut current_child_chunks,
                    &mut current_was_quoted,
                    &mut current_starts_with_unquoted_dash,
                    &mut current_has_unquoted_backtick,
                    &mut current_has_unquoted_brace,
                    &mut current_unquoted_tilde_offsets,
                    &mut at_stmt_start,
                    &mut stmt_cmd_head,
                    &mut in_wrapper_prefix,
                    &mut wrapper_cmd_base,
                    &mut wrapper_skip_next_arg,
                    &mut wrapper_expect_duration,
                    &mut wrapper_split_string,
                    &mut stmt_positional_idx,
                    &mut prev_flag,
                    &mut has_explicit_pattern_flag,
                    &mut current_after_output_redirect,
                    &mut current_after_input_redirect,
                    &mut raw_tokens,
                );
            }

            if ch == '&' && chars.get(i + 1) == Some(&'>') {
                // `&>` or `&>>` output redirection
                i += 2;
                if chars.get(i) == Some(&'>') {
                    i += 1;
                }
                next_after_output_redirect = true;
                continue;
            }
            if ch == '>' {
                if chars.get(i + 1) == Some(&'&') {
                    // fd duplication like `2>&1` (not a file path redirect)
                    i += 2;
                    continue;
                }
                if matches!(chars.get(i + 1), Some('>' | '|')) {
                    i += 2;
                } else {
                    i += 1;
                }
                next_after_output_redirect = true;
                continue;
            }
            // R10-P1-1: Track input redirection (`<`, `<>`) targets so `< '/etc/passwd'` is never
            // counted as positional arg 0 or exempted by `is_benign_non_path_quoted_arg`.
            if ch == '<' {
                if chars.get(i + 1) == Some(&'&') {
                    i += 2;
                    continue;
                }
                if chars.get(i + 1) == Some(&'>') {
                    i += 2;
                    next_after_output_redirect = true;
                    continue;
                }
                if chars.get(i + 1) == Some(&'<') {
                    // Here-doc `<<` / `<<-` or here-string `<<<`.
                    i += 2;
                    if matches!(chars.get(i), Some('<' | '-')) {
                        i += 1;
                    }
                    continue;
                }
                i += 1;
                next_after_input_redirect = true;
                continue;
            }

            // If `)` immediately precedes a path separator (fallback for non-`$()` parens), emit
            // the suffix stripped of its leading slash and inline quotes.
            if ch == ')' && matches!(chars.get(i + 1), Some('/' | '\\')) {
                let mut j = i + 2;
                let mut suffix = String::new();
                let mut s_single = false;
                let mut s_double = false;
                let mut s_escape = false;
                while j < chars.len() {
                    let c = chars[j];
                    if s_escape {
                        suffix.push(c);
                        s_escape = false;
                        j += 1;
                        continue;
                    }
                    if c == '\\' && !s_single {
                        s_escape = true;
                        j += 1;
                        continue;
                    }
                    if c == '\'' && !s_double {
                        s_single = !s_single;
                        j += 1;
                        continue;
                    }
                    if c == '"' && !s_single {
                        s_double = !s_double;
                        j += 1;
                        continue;
                    }
                    if !s_single
                        && !s_double
                        && (c.is_whitespace()
                            || matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>'))
                    {
                        break;
                    }
                    suffix.push(c);
                    j += 1;
                }
                if !suffix.is_empty() {
                    raw_tokens.push(ShellToken {
                        text: suffix,
                        has_unquoted_backtick: false,
                        has_unquoted_brace: false,
                        was_quoted: false,
                        starts_with_unquoted_dash: false,
                        unquoted_tilde_offsets: Vec::new(),
                        from_quoted_resplit: depth > 0,
                        in_shell_eval,
                        is_command_head: false,
                        after_output_redirect: false,
                        after_input_redirect: false,
                        child_chunks: Vec::new(),
                    });
                }
            }
            if matches!(ch, ';' | '|' | '&') {
                at_stmt_start = true;
                stmt_cmd_head = None;
                in_wrapper_prefix = false;
                wrapper_cmd_base = None;
                wrapper_skip_next_arg = false;
                wrapper_expect_duration = false;
                wrapper_split_string = false;
                stmt_positional_idx = 0;
                prev_flag = None;
                has_explicit_pattern_flag = false;
                next_after_output_redirect = false;
                next_after_input_redirect = false;
                if (ch == '&' || ch == '|') && chars.get(i + 1) == Some(&ch) {
                    raw_tokens.push(ShellToken::separator(
                        format!("{ch}{ch}"),
                        depth > 0,
                        in_shell_eval,
                    ));
                    i += 2;
                    continue;
                }
                raw_tokens.push(ShellToken::separator(
                    ch.to_string(),
                    depth > 0,
                    in_shell_eval,
                ));
            } else if ch == '\n' {
                at_stmt_start = true;
                stmt_cmd_head = None;
                in_wrapper_prefix = false;
                wrapper_cmd_base = None;
                wrapper_skip_next_arg = false;
                wrapper_expect_duration = false;
                wrapper_split_string = false;
                stmt_positional_idx = 0;
                prev_flag = None;
                has_explicit_pattern_flag = false;
                next_after_output_redirect = false;
                next_after_input_redirect = false;
                raw_tokens.push(ShellToken::separator(
                    "\n".to_owned(),
                    depth > 0,
                    in_shell_eval,
                ));
            } else if ch == '(' || ch == ')' {
                if ch == '(' {
                    at_stmt_start = true;
                    stmt_cmd_head = None;
                    in_wrapper_prefix = false;
                    wrapper_cmd_base = None;
                    wrapper_skip_next_arg = false;
                    wrapper_expect_duration = false;
                    wrapper_split_string = false;
                    stmt_positional_idx = 0;
                    prev_flag = None;
                    has_explicit_pattern_flag = false;
                }
                raw_tokens.push(ShellToken::separator(
                    ch.to_string(),
                    depth > 0,
                    in_shell_eval,
                ));
            }
            i += 1;
            continue;
        }
        if current.is_empty() {
            if next_after_output_redirect {
                current_after_output_redirect = true;
                next_after_output_redirect = false;
            }
            if next_after_input_redirect {
                current_after_input_redirect = true;
                next_after_input_redirect = false;
            }
            if ch == '-' && !in_single && !in_double {
                current_starts_with_unquoted_dash = true;
            }
        }
        if ch == '`' && !in_single {
            current_has_unquoted_backtick = true;
        }
        if ch == '{' && !in_single && !in_double && !current.ends_with('$') {
            current_has_unquoted_brace = true;
        }
        if ch == '~' && !in_single && !in_double {
            current_unquoted_tilde_offsets.push(current.len());
        }
        current.push(ch);
        i += 1;
    }
    flush_current(
        &mut current,
        &mut current_child_chunks,
        &mut current_was_quoted,
        &mut current_starts_with_unquoted_dash,
        &mut current_has_unquoted_backtick,
        &mut current_has_unquoted_brace,
        &mut current_unquoted_tilde_offsets,
        &mut at_stmt_start,
        &mut stmt_cmd_head,
        &mut in_wrapper_prefix,
        &mut wrapper_cmd_base,
        &mut wrapper_skip_next_arg,
        &mut wrapper_expect_duration,
        &mut wrapper_split_string,
        &mut stmt_positional_idx,
        &mut prev_flag,
        &mut has_explicit_pattern_flag,
        &mut current_after_output_redirect,
        &mut current_after_input_redirect,
        &mut raw_tokens,
    );

    raw_tokens
}

fn quoted_chunk_needs_resplit(chunk: &str) -> bool {
    chunk.chars().any(|c| {
        c.is_whitespace()
            || matches!(
                c,
                ';' | '|' | '&' | '<' | '>' | '(' | ')' | '\'' | '"' | ',' | '=' | '`'
            )
    })
}

/// Extracts candidate filesystem path tokens from a shell command string (handling single/double
/// quotes, ANSI-C `$'...'`, nested `sh -c '...'` scripts, shell separators `|;&`, redirections
/// `<`/`>`/`>>`, Windows drive/UNC backslashes, `file://` URIs, CJK bare directory names, and
/// `--flag=path` arguments).
#[cfg(test)]
pub(crate) fn extract_shell_path_candidates(command: &str) -> Vec<String> {
    extract_shell_path_candidates_detailed(command, None, true)
        .unwrap_or_default()
        .into_iter()
        .map(|c| c.text)
        .collect()
}

fn extract_candidates_for_token(
    tok: &ShellToken,
    home_dir: Option<&Path>,
    cwd: Option<&Path>,
    include_empty_unknown: bool,
) -> Result<Vec<ShellPathCandidate>, &'static str> {
    let mut paths = Vec::new();
    if matches!(
        tok.text.as_str(),
        ";" | "&&" | "||" | "|" | "&" | "\n" | "(" | ")" | "\0"
    ) {
        return Ok(paths);
    }
    // Handle backtick command substitution path suffix like `` `pwd`/../.ssh/id_rsa ``,
    // double-quoted `` "`pwd`/.ssh/id_rsa" ``, and mixed-quote `` `pwd`/'secrets/api.env' ``
    // (POSIX executes any backtick outside single quotes).
    if tok.has_unquoted_backtick
        && let Some(bt_idx) = tok.text.rfind('`')
        && bt_idx + 1 < tok.text.len()
        && matches!(tok.text.as_bytes().get(bt_idx + 1), Some(b'/' | b'\\'))
    {
        let suffix = &tok.text[bt_idx + 2..];
        if !suffix.is_empty() {
            paths.push(ShellPathCandidate {
                text: suffix.to_owned(),
                allow_tilde: false,
                from_quoted_resplit: tok.from_quoted_resplit,
                in_shell_eval: tok.in_shell_eval,
                is_command_head: tok.is_command_head,
                after_output_redirect: tok.after_output_redirect,
            });
        }
    }
    // R10-P1-3: Preserve backticks when `tok.has_unquoted_backtick` so command-substitution
    // pairs like `` `true`../outside `` stay intact for `strip_first_non_pwd_command_sub`.
    let cleaned_start = tok
        .text
        .find(|c: char| !matches!(c, ',' | ':') && (tok.has_unquoted_backtick || c != '`'))
        .unwrap_or(tok.text.len());
    let cleaned = if tok.has_unquoted_backtick {
        tok.text[cleaned_start..].trim_end_matches([',', ':'])
    } else {
        tok.text[cleaned_start..].trim_end_matches([',', ':', '`'])
    };
    if cleaned.is_empty() {
        return Ok(paths);
    }
    // Split variable/flag assignments (`F=~/.ssh/id_rsa`, `PYTHONPATH=~/.ssh:.`,
    // `--file=${HOME:=/tmp}/.ssh/id_rsa`) on the first `=` outside `${...}`, only when `lhs`
    // is a valid shell identifier or CLI flag (skipping multi-word prose like
    // `git commit -m "fix route=/api/v1"` and Perl regex `$_=~foo`).
    let mut raw_pieces: Vec<(&str, bool)> = Vec::new();
    if let Some((lhs, rhs)) = split_assignment_outside_braces(cleaned) {
        let rhs_base_offset = cleaned_start + lhs.len() + 1;
        let rhs_trim_lead = rhs
            .find(|c: char| !matches!(c, '\'' | '"'))
            .unwrap_or(rhs.len());
        let trimmed_rhs = rhs[rhs_trim_lead..].trim_end_matches(['\'', '"']);
        let trimmed_base_offset = rhs_base_offset + rhs_trim_lead;
        let rhs_wrapped_quotes = rhs.len() >= 2
            && ((rhs.starts_with('"') && rhs.ends_with('"'))
                || (rhs.starts_with('\'') && rhs.ends_with('\'')));
        if trimmed_rhs.contains(':')
            && !trimmed_rhs.starts_with("http://")
            && !trimmed_rhs.starts_with("https://")
            && !has_file_uri_scheme(trimmed_rhs)
        {
            let mut start = 0usize;
            let bytes = trimmed_rhs.as_bytes();
            let mut i = 0usize;
            let mut brace_depth = 0usize;
            while i < bytes.len() {
                if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{') {
                    brace_depth += 1;
                    i += 2;
                    continue;
                }
                if bytes[i] == b'}' && brace_depth > 0 {
                    brace_depth -= 1;
                    i += 1;
                    continue;
                }
                if bytes[i] == b':' && brace_depth == 0 {
                    let is_win_drive = i == start + 1
                        && bytes[start].is_ascii_alphabetic()
                        && matches!(bytes.get(i + 1), Some(b'\\' | b'/'));
                    if !is_win_drive {
                        let piece = &trimmed_rhs[start..i];
                        let allow_tilde = !rhs_wrapped_quotes
                            && tok.has_unquoted_tilde_at(trimmed_base_offset + start);
                        raw_pieces.push((piece, allow_tilde));
                        start = i + 1;
                    }
                }
                i += 1;
            }
            let piece = &trimmed_rhs[start..];
            let allow_tilde =
                !rhs_wrapped_quotes && tok.has_unquoted_tilde_at(trimmed_base_offset + start);
            raw_pieces.push((piece, allow_tilde));
        } else {
            let allow_tilde = !rhs_wrapped_quotes && tok.has_unquoted_tilde_at(trimmed_base_offset);
            raw_pieces.push((trimmed_rhs, allow_tilde));
        }
    } else if cleaned.len() > 2 && cleaned.starts_with('-') {
        let attached = extract_attached_flag_paths(cleaned);
        if attached.is_empty() {
            raw_pieces.push((cleaned, tok.has_unquoted_tilde_at(cleaned_start)));
        } else {
            for slice in attached {
                let rel_offset = slice.as_ptr() as usize - cleaned.as_ptr() as usize;
                raw_pieces.push((slice, tok.has_unquoted_tilde_at(cleaned_start + rel_offset)));
            }
        }
    } else {
        raw_pieces.push((cleaned, tok.has_unquoted_tilde_at(cleaned_start)));
    }

    for (raw_val, allow_tilde) in raw_pieces {
        let raw_val = raw_val.trim_matches(['\'', '"']);
        if raw_val.is_empty()
            || raw_val.starts_with('-')
            || raw_val.starts_with("http://")
            || raw_val.starts_with("https://")
        {
            continue;
        }
        let brace_variants = if tok.has_unquoted_brace && raw_val.contains('{') {
            expand_shell_braces(raw_val)?
        } else {
            vec![raw_val.to_owned()]
        };
        for variant in brace_variants {
            let variant_allow_tilde =
                allow_tilde || (tok.has_unquoted_brace && variant.starts_with('~'));
            for expanded in
                expand_home_vars_all_mode(&variant, home_dir, cwd, include_empty_unknown)?
            {
                let effective = strip_file_uri_to_path(&expanded).unwrap_or(expanded);
                // Include explicit path-like tokens AND non-flag bare path segments (including
                // Unicode/CJK folder names like `rm -rf 机密` or `cd secrets`) so relative bare
                // directory names matching `excluded_folders` are caught.
                let looks_bare_segment = effective.chars().all(|c| {
                    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '\\' | '~')
                });
                if effective.contains('/')
                    || effective.contains('\\')
                    || effective.starts_with('~')
                    || effective.starts_with('.')
                    || effective.eq_ignore_ascii_case(".env")
                    || effective.starts_with(".env.")
                    || looks_bare_segment
                {
                    paths.push(ShellPathCandidate {
                        text: effective,
                        allow_tilde: variant_allow_tilde,
                        from_quoted_resplit: tok.from_quoted_resplit,
                        in_shell_eval: tok.in_shell_eval,
                        is_command_head: tok.is_command_head,
                        after_output_redirect: tok.after_output_redirect,
                    });
                }
            }
        }
    }
    Ok(paths)
}

fn extract_shell_path_candidates_detailed(
    command: &str,
    cwd: Option<&Path>,
    include_empty_unknown: bool,
) -> Result<Vec<ShellPathCandidate>, &'static str> {
    let top_tokens = tokenize_shell_words(command, 0, true);
    let raw_tokens = flatten_shell_tokens(&top_tokens, 0)?;
    let home_dir = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let mut paths = Vec::new();
    for tok in &raw_tokens {
        paths.extend(extract_candidates_for_token(
            tok,
            home_dir.as_deref(),
            cwd,
            include_empty_unknown,
        )?);
    }
    Ok(paths)
}

fn split_assignment_outside_braces(token: &str) -> Option<(&str, &str)> {
    let bytes = token.as_bytes();
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{') {
            brace_depth += 1;
            i += 2;
            continue;
        }
        if bytes[i] == b'}' && brace_depth > 0 {
            brace_depth -= 1;
            i += 1;
            continue;
        }
        if bytes[i] == b'=' && brace_depth == 0 {
            let lhs = &token[..i];
            let rhs = &token[i + 1..];
            let valid_var = !lhs.is_empty()
                && (lhs.as_bytes()[0].is_ascii_alphabetic() || lhs.as_bytes()[0] == b'_')
                && lhs.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            let valid_flag =
                lhs.starts_with('-') && lhs.len() >= 2 && !lhs.chars().any(char::is_whitespace);
            if valid_var || valid_flag {
                return Some((lhs, rhs));
            }
            return None;
        }
        i += 1;
    }
    None
}

fn extract_attached_flag_paths<'a>(token: &'a str) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    let mut push_unique = |slice: &'a str| {
        if !slice.is_empty() && !out.contains(&slice) {
            out.push(slice);
        }
    };
    let scan_start = token[1..]
        .chars()
        .next()
        .map_or(token.len(), |ch| 1 + ch.len_utf8());
    if scan_start >= token.len() {
        return out;
    }
    let bytes = token.as_bytes();
    // 1. Explicit path/variable/drive markers attached to any short/long flag
    //    (e.g. `-xf/Users/dev/.ssh/archive.tar`, `-I~/.ssh`, `-fC:\Users\dev\.ssh`).
    let mut best_marker: Option<usize> = None;
    let mut consider = |pos: usize| {
        if pos >= scan_start {
            best_marker = Some(match best_marker {
                Some(prev) => prev.min(pos),
                None => pos,
            });
        }
    };
    let tail = &token[scan_start..];
    for marker in ["/", "\\", "~", "$HOME", "${HOME", "$PWD", "${PWD"] {
        if let Some(offset) = tail.find(marker) {
            consider(scan_start + offset);
        }
    }
    if let Some(offset) = tail.find("./").or_else(|| tail.find("../")) {
        consider(scan_start + offset);
    }
    for i in scan_start..bytes.len().saturating_sub(2) {
        if bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && matches!(bytes[i + 2], b'\\' | b'/')
        {
            consider(i);
            break;
        }
    }
    if let Some(pos) = best_marker {
        push_unique(&token[pos..]);
    }
    // 2. Short-flag attached relative paths (`-f.ssh/id_rsa`, `-c./run.sh`, `-xf.ssh/id_rsa`):
    //    emit suffixes after 1-2 short-flag letters whenever a path separator appears later,
    //    without displacing explicit absolute markers like `-xf/Users/dev/.ssh/archive.tar`.
    if !token.starts_with("--") && bytes.len() > 2 && bytes[1].is_ascii_alphabetic() {
        if token[2..].contains(['/', '\\']) {
            push_unique(&token[2..]);
        }
        if bytes.len() > 3 && bytes[2].is_ascii_alphabetic() && token[3..].contains(['/', '\\']) {
            push_unique(&token[3..]);
        }
    }
    out
}

fn classify_mutation_target_nouns(
    before: &[String],
    after: &[String],
) -> Option<ExternalIrreversibleCategory> {
    let any_noun = |predicate: fn(&str) -> bool| {
        before.iter().any(|t| predicate(t.as_str())) || after.iter().any(|t| predicate(t.as_str()))
    };
    let has_access_key = |slice: &[String]| {
        slice
            .windows(2)
            .any(|w| w[0] == "access" && matches!(w[1].as_str(), "key" | "keys"))
    };

    if any_noun(|w| {
        matches!(
            w,
            "charge"
                | "charges"
                | "payment"
                | "payments"
                | "payout"
                | "payouts"
                | "refund"
                | "refunds"
                | "transfer"
                | "transfers"
        )
    }) {
        return Some(ExternalIrreversibleCategory::Payment);
    }

    if any_noun(|w| {
        matches!(
            w,
            "password"
                | "passwords"
                | "credential"
                | "credentials"
                | "secret"
                | "secrets"
                | "token"
                | "tokens"
                | "mfa"
                | "2fa"
                | "ssh"
        )
    }) || has_access_key(before)
        || has_access_key(after)
    {
        return Some(ExternalIrreversibleCategory::SecurityOrCredentialChange);
    }

    if any_noun(|w| {
        matches!(
            w,
            "release" | "releases" | "deployment" | "deployments" | "deploy"
        )
    }) {
        return Some(ExternalIrreversibleCategory::PublicPublish);
    }

    if any_noun(|w| {
        matches!(
            w,
            "permission"
                | "permissions"
                | "share"
                | "sharing"
                | "acl"
                | "acls"
                | "policy"
                | "policies"
                | "collaborator"
                | "collaborators"
                | "role"
                | "roles"
                | "membership"
                | "memberships"
        )
    }) {
        return Some(ExternalIrreversibleCategory::PermissionOrShareChange);
    }

    None
}

fn split_tool_tokens(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();

    for (idx, &ch) in chars.iter().enumerate() {
        if !ch.is_ascii_alphanumeric() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }

        if !current.is_empty() && ch.is_ascii_uppercase() {
            let prev = chars[idx - 1];
            let next = chars.get(idx + 1).copied();
            let boundary = prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next.is_some_and(|n| n.is_ascii_lowercase()));
            if boundary {
                tokens.push(std::mem::take(&mut current));
            }
        }

        current.push(ch.to_ascii_lowercase());
    }

    if !current.is_empty() {
        tokens.push(current);
    }

    tokens
}

fn is_api_version_token(token: &str) -> bool {
    let bytes = token.as_bytes();
    bytes.len() >= 2 && bytes[0] == b'v' && bytes[1..].iter().all(u8::is_ascii_digit)
}

fn is_safe_verb(word: &str) -> bool {
    matches!(
        word,
        "get"
            | "list"
            | "read"
            | "fetch"
            | "search"
            | "find"
            | "query"
            | "lookup"
            | "describe"
            | "inspect"
            | "show"
            | "view"
            | "check"
            | "count"
            | "preview"
            | "stat"
            | "head"
            | "browse"
            | "watch"
            | "poll"
            | "discover"
            | "unarchive"
            | "restore"
            | "undelete"
            | "recover"
            | "draft"
            | "validate"
            | "verify"
            | "simulate"
            | "estimate"
    )
}

fn is_generic_mutation_verb(word: &str) -> bool {
    matches!(
        word,
        "create"
            | "update"
            | "set"
            | "change"
            | "reset"
            | "modify"
            | "edit"
            | "patch"
            | "put"
            | "add"
            | "upsert"
            | "save"
            | "write"
    )
}

fn match_irreversible_verb(word: &str) -> Option<ExternalIrreversibleCategory> {
    match word {
        "pay" | "charge" | "purchase" => Some(ExternalIrreversibleCategory::Payment),
        "delete" | "remove" | "destroy" | "archive" | "drop" => {
            Some(ExternalIrreversibleCategory::ExternalDelete)
        }
        "send" | "email" | "broadcast" => Some(ExternalIrreversibleCategory::ExternalSendToOther),
        "publish" | "deploy" | "release" => Some(ExternalIrreversibleCategory::PublicPublish),
        "share" | "grant" | "revoke" => Some(ExternalIrreversibleCategory::PermissionOrShareChange),
        "rotate" => Some(ExternalIrreversibleCategory::SecurityOrCredentialChange),
        _ => None,
    }
}

fn resolve_path_for_containment(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    resolve_path_for_containment_inner(path, 0)
}

fn resolve_path_for_containment_inner(path: &Path, depth: usize) -> Option<PathBuf> {
    if depth > MAX_SYMLINK_HOPS {
        return None;
    }

    let mut resolved = PathBuf::new();
    let mut has_root = false;
    let mut normal_depth: usize = 0;

    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                resolved.push(prefix.as_os_str());
            }
            Component::RootDir => {
                resolved.push(component.as_os_str());
                has_root = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if normal_depth > 0 {
                    let _ = resolved.pop();
                    normal_depth -= 1;
                } else if !has_root {
                    resolved.push(component.as_os_str());
                }
            }
            Component::Normal(part) => {
                resolved.push(part);
                normal_depth += 1;

                if has_root {
                    match fs::canonicalize(&resolved) {
                        Ok(canon) => {
                            resolved = strip_windows_verbatim_prefix(canon);
                            has_root = resolved.has_root();
                            normal_depth = count_normal_components(&resolved);
                        }
                        Err(_canon_err) => match fs::symlink_metadata(&resolved) {
                            Ok(meta) if meta.file_type().is_symlink() => {
                                if depth >= MAX_SYMLINK_HOPS {
                                    return None;
                                }
                                let link_target = fs::read_link(&resolved).ok()?;
                                let next_path = if is_absolute_or_rooted(&link_target) {
                                    link_target
                                } else if let Some(parent) = resolved.parent() {
                                    parent.join(link_target)
                                } else {
                                    link_target
                                };
                                resolved =
                                    resolve_path_for_containment_inner(&next_path, depth + 1)?;
                                has_root = resolved.has_root();
                                normal_depth = count_normal_components(&resolved);
                            }
                            Ok(_) => {
                                // Path exists and is not a symlink, yet canonicalization failed
                                // (e.g. ELOOP in an ancestor or permission error): fail closed.
                                return None;
                            }
                            Err(meta_err)
                                if matches!(
                                    meta_err.kind(),
                                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                                ) || is_windows_invalid_filename_error(&meta_err) =>
                            {
                                // Non-existent trailing path component (or Windows invalid-char
                                // shell token such as awk `/a|b/`): keep lexical normalization.
                            }
                            Err(_) => {
                                // Fail closed on ELOOP, permission errors, or unreadable segments.
                                return None;
                            }
                        },
                    }
                }
            }
        }
    }

    if resolved.as_os_str().is_empty() {
        Some(PathBuf::from("."))
    } else {
        Some(resolved)
    }
}

fn is_windows_invalid_filename_error(err: &io::Error) -> bool {
    #[cfg(windows)]
    {
        // ERROR_INVALID_NAME (123) / ERROR_BAD_PATHNAME (161): characters such as `|`, `<`, `>`,
        // `?`, `*` cannot exist as real files or symlinks on Windows filesystems.
        matches!(err.raw_os_error(), Some(123 | 161))
    }
    #[cfg(not(windows))]
    {
        let _ = err;
        false
    }
}

fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    if let Some(stripped) = path.to_str().and_then(strip_verbatim_disk_prefix_str) {
        PathBuf::from(stripped)
    } else {
        path
    }
}

fn strip_verbatim_disk_prefix_str(raw: &str) -> Option<String> {
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        return Some(format!(r"\\{rest}"));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return Some(rest.to_owned());
        }
    }
    None
}

fn count_normal_components(path: &Path) -> usize {
    path.components()
        .filter(|component| matches!(component, Component::Normal(_)))
        .count()
}

fn scrub_non_empty_tool_name(raw: &str, fallback: &str) -> String {
    scrub_audit_text(raw, MAX_AUDIT_TOOL_NAME_CHARS).unwrap_or_else(|| fallback.to_owned())
}

fn scrub_audit_text(raw: &str, max_chars: usize) -> Option<String> {
    if max_chars == 0 {
        return None;
    }

    let (collapsed, hit_scan_cap) = collapse_single_line_bounded(
        raw,
        MAX_AUDIT_RAW_SCAN_CHARS,
        MAX_AUDIT_COLLAPSED_SCAN_CHARS,
    );
    if collapsed.is_empty() {
        return None;
    }

    let redacted = redact_inline_secrets(&collapsed);
    truncate_chars(&redacted, max_chars, hit_scan_cap)
}

fn collapse_single_line_bounded(
    raw: &str,
    max_raw_chars: usize,
    max_collapsed_chars: usize,
) -> (String, bool) {
    let mut out = String::new();
    let mut emitted = 0usize;
    let mut pending_space = false;
    let mut hit_cap = false;

    for (seen, ch) in raw.chars().enumerate() {
        if seen >= max_raw_chars {
            hit_cap = true;
            break;
        }
        if ch.is_control() || ch.is_whitespace() {
            if emitted > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if emitted >= max_collapsed_chars {
                hit_cap = true;
                break;
            }
            out.push(' ');
            emitted += 1;
            pending_space = false;
        }
        if emitted >= max_collapsed_chars {
            hit_cap = true;
            break;
        }
        out.push(ch);
        emitted += 1;
    }

    (out, hit_cap)
}

fn truncate_chars(text: &str, max_chars: usize, force_ellipsis: bool) -> Option<String> {
    if text.is_empty() || max_chars == 0 {
        return None;
    }
    let count = text.chars().take(max_chars + 1).count();
    if count <= max_chars && !force_ellipsis {
        return Some(text.to_owned());
    }
    if max_chars == 1 {
        return Some("…".to_owned());
    }
    let mut truncated: String = text.chars().take(max_chars - 1).collect();
    truncated.push('…');
    Some(truncated)
}

pub(crate) fn redact_inline_secrets(input: &str) -> String {
    let pass1 = redact_url_credentials(input);
    let pass1b = redact_telegram_bot_url_tokens(&pass1);
    let pass2 = redact_auth_schemes(&pass1b);
    let pass3 = redact_sensitive_kv_pairs(&pass2);
    redact_known_secret_prefixes(&pass3)
}

fn redact_telegram_bot_url_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 4 <= bytes.len()
            && bytes[i] == b'/'
            && bytes[i + 1..i + 4].eq_ignore_ascii_case(b"bot")
        {
            let mut p = i + 4;
            let digits_start = p;
            while p < bytes.len() && bytes[p].is_ascii_digit() {
                p += 1;
            }
            if p > digits_start && p < bytes.len() && bytes[p] == b':' {
                let secret_start = p + 1;
                let mut secret_end = secret_start;
                while secret_end < bytes.len()
                    && (bytes[secret_end].is_ascii_alphanumeric()
                        || bytes[secret_end] == b'_'
                        || bytes[secret_end] == b'-')
                {
                    secret_end += 1;
                }
                if secret_end - secret_start >= 8 {
                    out.push_str("/bot[REDACTED]");
                    i = secret_end;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_url_credentials(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;

    while let Some(rel) = input[cursor..].find("://") {
        let after_scheme = cursor + rel + 3;
        out.push_str(&input[cursor..after_scheme]);

        let rest = &input[after_scheme..];
        let auth_len = rest
            .char_indices()
            .find(|&(_, ch)| matches!(ch, '/' | '?' | '#' | ' ' | '"' | '\''))
            .map_or(rest.len(), |(idx, _)| idx);
        let authority = &rest[..auth_len];

        if let Some(at_pos) = authority.rfind('@') {
            out.push_str("[REDACTED]");
            out.push_str(&authority[at_pos..]);
        } else {
            out.push_str(authority);
        }

        cursor = after_scheme + auth_len;
    }

    out.push_str(&input[cursor..]);
    out
}

fn redact_auth_schemes(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        let at_boundary = i == 0 || !is_ident_byte(bytes[i - 1]);
        if at_boundary && let Some(scheme_len) = match_auth_scheme(&bytes[i..]) {
            let after_scheme = i + scheme_len;
            if after_scheme < bytes.len() && bytes[after_scheme] == b' ' {
                let mut val_start = after_scheme;
                while val_start < bytes.len() && bytes[val_start] == b' ' {
                    val_start += 1;
                }
                if val_start < bytes.len()
                    && !input[val_start..].starts_with("[REDACTED]")
                    && !is_value_delimiter(bytes[val_start])
                {
                    let val_end = scan_unquoted_value_end(bytes, val_start);
                    let scheme = &input[i..after_scheme];
                    let val_slice = &input[val_start..val_end];
                    // For `Bot <token>` (Discord), only redact token-like payloads (>= 16 ASCII
                    // token chars containing a separator/digit) so natural prose ("Bot Alpha") is
                    // never corrupted.
                    let should_redact = if scheme.eq_ignore_ascii_case("bot") {
                        val_slice.len() >= 16
                            && val_slice.bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
                            })
                            && val_slice.bytes().any(|b| b.is_ascii_digit() || b == b'.')
                    } else {
                        true
                    };
                    if should_redact {
                        out.push_str(scheme);
                        out.push_str(" [REDACTED]");
                        i = val_end;
                        continue;
                    }
                }
            }
        }

        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn match_auth_scheme(slice: &[u8]) -> Option<usize> {
    if slice.len() >= 6 && slice[..6].eq_ignore_ascii_case(b"bearer") {
        Some(6)
    } else if slice.len() >= 5 && slice[..5].eq_ignore_ascii_case(b"basic") {
        Some(5)
    } else if slice.len() >= 3 && slice[..3].eq_ignore_ascii_case(b"bot") {
        Some(3)
    } else {
        None
    }
}

fn redact_sensitive_kv_pairs(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if is_ident_start_byte(bytes[i]) && (i == 0 || !is_ident_byte(bytes[i - 1])) {
            let mut key_end = i + 1;
            while key_end < bytes.len() && is_ident_byte(bytes[key_end]) {
                key_end += 1;
            }
            let key = &input[i..key_end];

            if is_sensitive_key_name(key) {
                let mut p = key_end;
                // Allow optional closing quote on JSON keys (`"api_key": "..."`).
                if p < bytes.len() && matches!(bytes[p], b'"' | b'\'') {
                    p += 1;
                }
                while p < bytes.len() && bytes[p] == b' ' {
                    p += 1;
                }
                if p < bytes.len() && matches!(bytes[p], b'=' | b':') {
                    p += 1;
                    while p < bytes.len() && bytes[p] == b' ' {
                        p += 1;
                    }
                    if p < bytes.len() {
                        let rest = &input[p..];
                        if starts_with_redacted_auth_scheme(rest) {
                            out.push_str(&input[i..p]);
                            i = p;
                            continue;
                        }
                        let val_end = if matches!(bytes[p], b'"' | b'\'') {
                            scan_quoted_value_end(bytes, p)
                        } else {
                            scan_kv_unquoted_value_end(bytes, p)
                        };
                        if val_end > p {
                            out.push_str(key);
                            out.push_str("=[REDACTED]");
                            i = val_end;
                            continue;
                        }
                    }
                }
            }

            out.push_str(key);
            i = key_end;
            continue;
        }

        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn starts_with_redacted_auth_scheme(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    if let Some(scheme_len) = match_auth_scheme(bytes) {
        rest[scheme_len..].starts_with(" [REDACTED]")
    } else {
        false
    }
}

pub(crate) fn is_sensitive_key_name(key: &str) -> bool {
    let normalized: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    if matches!(
        normalized.as_str(),
        "token"
            | "accesstoken"
            | "refreshtoken"
            | "apikey"
            | "password"
            | "passwd"
            | "secret"
            | "clientsecret"
            | "authorization"
            | "cookie"
            | "ticket"
            | "privatekey"
            | "credential"
            | "credentials"
    ) {
        return true;
    }

    const SUFFIXES: &[&str] = &[
        "token",
        "apikey",
        "password",
        "passwd",
        "secret",
        "privatekey",
        "authorization",
        "cookie",
        "credential",
    ];
    SUFFIXES.iter().any(|suffix| normalized.ends_with(suffix))
}

fn redact_known_secret_prefixes(input: &str) -> String {
    const PREFIXES: &[&str] = &[
        "sk-",
        "sk_live_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "xapp-",
        "AKIA",
        "AIza",
    ];
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        let at_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if at_boundary && input[i..].starts_with("-----BEGIN ") {
            out.push_str("[REDACTED]");
            if let Some(end_rel) = input[i..].find("-----END ") {
                let after = i + end_rel + 9;
                let tail = input[after..].find("-----").map(|p| after + p + 5);
                i = tail.unwrap_or(bytes.len());
            } else {
                i = bytes.len();
            }
            continue;
        }
        if at_boundary && input[i..].starts_with("eyJ") {
            let mut end = i;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric()
                    || matches!(bytes[end], b'.' | b'-' | b'_' | b'='))
            {
                end += 1;
            }
            let candidate = &input[i..end];
            if candidate.len() >= 24 && candidate.matches('.').count() == 2 {
                out.push_str("[REDACTED]");
                i = end;
                continue;
            }
        }
        if at_boundary && let Some(&pfx) = PREFIXES.iter().find(|&&pfx| input[i..].starts_with(pfx))
        {
            let body_start = i + pfx.len();
            let mut end = body_start;
            while end < bytes.len() && is_secret_token_byte(bytes[end]) {
                end += 1;
            }
            if end.saturating_sub(body_start) >= 3 {
                out.push_str("[REDACTED]");
                i = end;
                continue;
            }
        }

        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

const fn is_ident_start_byte(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

const fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

const fn is_value_delimiter(b: u8) -> bool {
    matches!(b, b' ' | b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}')
}

const fn is_secret_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/')
}

fn scan_unquoted_value_end(bytes: &[u8], start: usize) -> usize {
    let mut end = start;
    while end < bytes.len() && !is_value_delimiter(bytes[end]) {
        end += 1;
    }
    end
}

fn scan_kv_unquoted_value_end(bytes: &[u8], start: usize) -> usize {
    let mut end = start;
    while end < bytes.len() && !is_value_delimiter(bytes[end]) && !matches!(bytes[end], b'&' | b'#')
    {
        end += 1;
    }
    end
}

fn scan_quoted_value_end(bytes: &[u8], quote_pos: usize) -> usize {
    let quote = bytes[quote_pos];
    let mut i = quote_pos + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pigcode_protocol::{BotAvatarConfig, BotCodeWorktreeMode, BotMemoryMode, BotNotifyPolicy};
    use serde_json::json;
    #[cfg(unix)]
    use tempfile::tempdir;

    fn sample_policy(
        permission_level: BotPermissionLevel,
        external_action_policy: BotExternalActionPolicy,
        unattended_policy: BotUnattendedPolicy,
    ) -> BotPolicySnapshot {
        BotPolicySnapshot {
            bot_id: BotId("bot_test".into()),
            permission_level,
            external_action_policy,
            unattended_policy,
            unattended_override: None,
            restrict_to_allowed_roots: matches!(permission_level, BotPermissionLevel::Workspace),
            allowed_roots: vec![PathBuf::from("/bot-home"), PathBuf::from("/repo")],
            excluded_folders: vec![PathBuf::from("/repo/secrets")],
        }
    }

    fn sample_bot_record() -> BotRecord {
        BotRecord {
            id: BotId("bot_1".into()),
            slug: "ops".into(),
            name: "Ops Bot".into(),
            title: String::new(),
            description: String::new(),
            avatar: BotAvatarConfig::default(),
            default_agent_id: "claude".into(),
            default_instance_id: None,
            default_model_id: None,
            default_effort: None,
            backup_models: Vec::new(),
            home_project_id: None,
            home_thread_id: None,
            linked_project_ids: Vec::new(),
            excluded_folders: vec![" /repo/secrets ".into(), "   ".into()],
            permission_level: BotPermissionLevel::Workspace,
            external_action_policy: BotExternalActionPolicy::Ask,
            unattended_policy: BotUnattendedPolicy::ParkNeedsYou,
            code_task_worktree_mode: BotCodeWorktreeMode::Auto,
            max_concurrent_tasks: 4,
            memory_mode: BotMemoryMode::Auto,
            tool_grants: json!({}),
            notify_policy: BotNotifyPolicy::default(),
            paused: false,
            created_at: "2026-12-05T00:00:00Z".into(),
            updated_at: "2026-12-05T00:00:00Z".into(),
            archived_at: None,
            needs_you_count: 0,
            active_task_count: 0,
            main_unread: false,
            side_unread_dot: false,
            last_preview: None,
        }
    }

    #[test]
    fn reviewable_approval_payload_boundaries() {
        assert!(is_reviewable_approval_payload(""));
        assert!(is_reviewable_approval_payload(&"a".repeat(2_000)));
        assert!(!is_reviewable_approval_payload(&"a".repeat(2_001)));

        // Multi-byte UTF-8 characters are counted by Unicode scalar value, not bytes
        assert!(is_reviewable_approval_payload(&"汉".repeat(2_000)));
        assert!(!is_reviewable_approval_payload(&"汉".repeat(2_001)));

        let exactly_24_lines = "line\n".repeat(24);
        assert_eq!(exactly_24_lines.lines().count(), 24);
        assert!(is_reviewable_approval_payload(&exactly_24_lines));

        let lines_25 = "line\n".repeat(25);
        assert_eq!(lines_25.lines().count(), 25);
        assert!(!is_reviewable_approval_payload(&lines_25));
    }

    #[test]
    fn widens_bot_permission_matrix() {
        use BotPermissionLevel::{Ask, Full, Workspace};

        assert!(!widens_bot_permission(Workspace, Workspace));
        assert!(widens_bot_permission(Workspace, Ask));
        assert!(widens_bot_permission(Workspace, Full));

        assert!(!widens_bot_permission(Ask, Workspace));
        assert!(!widens_bot_permission(Ask, Ask));
        assert!(widens_bot_permission(Ask, Full));

        assert!(!widens_bot_permission(Full, Workspace));
        assert!(!widens_bot_permission(Full, Ask));
        assert!(!widens_bot_permission(Full, Full));
    }

    #[test]
    fn from_bot_record_and_effective_unattended_override() {
        let bot = sample_bot_record();
        let snap = BotPolicySnapshot::from_bot_record(
            &bot,
            vec![PathBuf::from("/repo")],
            Some(BotUnattendedPolicy::FailClosed),
        );
        assert_eq!(snap.bot_id, bot.id);
        assert_eq!(snap.excluded_folders, vec![PathBuf::from("/repo/secrets")]);
        assert_eq!(
            snap.effective_unattended_policy(),
            BotUnattendedPolicy::FailClosed
        );

        let default_snap =
            BotPolicySnapshot::from_bot_record(&bot, vec![PathBuf::from("/repo")], None);
        assert_eq!(
            default_snap.effective_unattended_policy(),
            BotUnattendedPolicy::ParkNeedsYou
        );
    }

    #[test]
    fn workspace_write_policy_matrix_and_excluded_folder_override() {
        let inside = PolicyAction::WorkspaceWrite {
            path: PathBuf::from("/repo/src/main.rs"),
        };
        let outside = PolicyAction::WorkspaceWrite {
            path: PathBuf::from("/etc/hosts"),
        };
        let escaped = PolicyAction::WorkspaceWrite {
            path: PathBuf::from("/repo/src/../../etc/passwd"),
        };
        let excluded = PolicyAction::WorkspaceWrite {
            path: PathBuf::from("/repo/secrets/api.env"),
        };
        let excluded_traversal = PolicyAction::WorkspaceWrite {
            path: PathBuf::from("/repo/src/../secrets/api.env"),
        };
        let prefix_spoof = PolicyAction::WorkspaceWrite {
            path: PathBuf::from("/repo-other/file.rs"),
        };

        // 1. Workspace mode
        let ws = sample_policy(
            BotPermissionLevel::Workspace,
            BotExternalActionPolicy::Ask,
            BotUnattendedPolicy::ParkNeedsYou,
        );
        assert_eq!(
            ws.evaluate(InitiatorKind::Person, &inside).outcome,
            PolicyOutcome::Allow
        );
        assert_eq!(
            ws.evaluate(InitiatorKind::Routine, &inside).outcome,
            PolicyOutcome::Allow
        );
        assert_eq!(
            ws.evaluate(InitiatorKind::Person, &outside).outcome,
            PolicyOutcome::Deny
        );
        assert_eq!(
            ws.evaluate(InitiatorKind::Person, &escaped).outcome,
            PolicyOutcome::Deny
        );
        assert_eq!(
            ws.evaluate(InitiatorKind::Person, &prefix_spoof).outcome,
            PolicyOutcome::Deny
        );
        assert_eq!(
            ws.evaluate(InitiatorKind::Person, &excluded).outcome,
            PolicyOutcome::Deny
        );
        assert_eq!(
            ws.evaluate(InitiatorKind::Person, &excluded_traversal)
                .outcome,
            PolicyOutcome::Deny
        );

        // 2. Ask mode: inside allowed roots -> Allow; outside -> Person AskInteractive, unattended mapped
        for (unattended, expected_unattended) in [
            (
                BotUnattendedPolicy::ParkNeedsYou,
                PolicyOutcome::ParkNeedsYou,
            ),
            (BotUnattendedPolicy::FailClosed, PolicyOutcome::Deny),
            (BotUnattendedPolicy::Auto, PolicyOutcome::Allow),
        ] {
            let ask = sample_policy(
                BotPermissionLevel::Ask,
                BotExternalActionPolicy::Ask,
                unattended,
            );
            assert_eq!(
                ask.evaluate(InitiatorKind::Person, &inside).outcome,
                PolicyOutcome::Allow
            );
            assert_eq!(
                ask.evaluate(InitiatorKind::Person, &outside).outcome,
                PolicyOutcome::AskInteractive
            );
            for init in [
                InitiatorKind::Routine,
                InitiatorKind::Channel,
                InitiatorKind::Handoff,
                InitiatorKind::System,
            ] {
                assert_eq!(ask.evaluate(init, &outside).outcome, expected_unattended);
            }
            assert_eq!(
                ask.evaluate(InitiatorKind::Person, &excluded).outcome,
                PolicyOutcome::Deny
            );
        }

        // 3. Full mode: allows outside allowed_roots, STILL denies excluded_folders!
        let full = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        assert_eq!(
            full.evaluate(InitiatorKind::Person, &outside).outcome,
            PolicyOutcome::Allow
        );
        assert_eq!(
            full.evaluate(InitiatorKind::Routine, &escaped).outcome,
            PolicyOutcome::Allow
        );
        assert_eq!(
            full.evaluate(InitiatorKind::Person, &excluded).outcome,
            PolicyOutcome::Deny
        );
        assert_eq!(
            full.evaluate(InitiatorKind::Routine, &excluded_traversal)
                .outcome,
            PolicyOutcome::Deny
        );
    }

    #[test]
    fn shell_command_policy_matrix_across_levels_and_initiators() {
        let cmd_in = PolicyAction::ShellCommand {
            command: "cargo test".into(),
            cwd: PathBuf::from("/repo"),
        };
        let cmd_out = PolicyAction::ShellCommand {
            command: "ls".into(),
            cwd: PathBuf::from("/var/log"),
        };
        let cmd_excluded = PolicyAction::ShellCommand {
            command: "cat .env".into(),
            cwd: PathBuf::from("/repo/secrets"),
        };

        // Workspace mode
        let ws = sample_policy(
            BotPermissionLevel::Workspace,
            BotExternalActionPolicy::Ask,
            BotUnattendedPolicy::ParkNeedsYou,
        );
        assert_eq!(
            ws.evaluate(InitiatorKind::Person, &cmd_in).outcome,
            PolicyOutcome::Allow
        );
        assert_eq!(
            ws.evaluate(InitiatorKind::Routine, &cmd_in).outcome,
            PolicyOutcome::Allow
        );
        assert_eq!(
            ws.evaluate(InitiatorKind::Handoff, &cmd_in).outcome,
            PolicyOutcome::Allow
        );
        assert_eq!(
            ws.evaluate(InitiatorKind::System, &cmd_in).outcome,
            PolicyOutcome::Allow
        );
        assert_eq!(
            ws.evaluate(InitiatorKind::Channel, &cmd_in).outcome,
            PolicyOutcome::ParkNeedsYou
        );
        assert_eq!(
            ws.evaluate(InitiatorKind::Person, &cmd_out).outcome,
            PolicyOutcome::Deny
        );
        assert_eq!(
            ws.evaluate(InitiatorKind::Person, &cmd_excluded).outcome,
            PolicyOutcome::Deny
        );

        // Ask mode
        let mut ask = sample_policy(
            BotPermissionLevel::Ask,
            BotExternalActionPolicy::Ask,
            BotUnattendedPolicy::ParkNeedsYou,
        );
        assert_eq!(
            ask.evaluate(InitiatorKind::Person, &cmd_in).outcome,
            PolicyOutcome::AskInteractive
        );
        assert_eq!(
            ask.evaluate(InitiatorKind::Routine, &cmd_in).outcome,
            PolicyOutcome::ParkNeedsYou
        );
        ask.unattended_override = Some(BotUnattendedPolicy::FailClosed);
        assert_eq!(
            ask.evaluate(InitiatorKind::Routine, &cmd_in).outcome,
            PolicyOutcome::Deny
        );
        assert_eq!(
            ask.evaluate(InitiatorKind::Person, &cmd_excluded).outcome,
            PolicyOutcome::Deny
        );

        // Full mode: Person/Routine allowed, Channel gated unless external_action_policy == Auto
        let full_ask_ext = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Ask,
            BotUnattendedPolicy::FailClosed,
        );
        assert_eq!(
            full_ask_ext
                .evaluate(InitiatorKind::Person, &cmd_out)
                .outcome,
            PolicyOutcome::Allow
        );
        assert_eq!(
            full_ask_ext
                .evaluate(InitiatorKind::Routine, &cmd_out)
                .outcome,
            PolicyOutcome::Allow
        );
        assert_eq!(
            full_ask_ext
                .evaluate(InitiatorKind::Channel, &cmd_out)
                .outcome,
            PolicyOutcome::Deny
        );
        assert_eq!(
            full_ask_ext
                .evaluate(InitiatorKind::Person, &cmd_excluded)
                .outcome,
            PolicyOutcome::Deny
        );

        let full_auto_ext = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::FailClosed,
        );
        assert_eq!(
            full_auto_ext
                .evaluate(InitiatorKind::Channel, &cmd_out)
                .outcome,
            PolicyOutcome::Allow
        );
        assert_eq!(
            full_auto_ext
                .evaluate(InitiatorKind::Channel, &cmd_excluded)
                .outcome,
            PolicyOutcome::Deny
        );
    }

    #[test]
    fn external_irreversible_breaks_through_full_mode_and_honors_unattended_override() {
        let send_action = PolicyAction::ExternalIrreversible {
            category: ExternalIrreversibleCategory::ExternalSendToOther,
            tool_name: "gmail__send_email".into(),
            target: "team@example.com".into(),
            destructive_hint: false,
        };
        let delete_action = PolicyAction::ExternalIrreversible {
            category: ExternalIrreversibleCategory::ExternalDelete,
            tool_name: "github__delete_repo".into(),
            target: "org/prod".into(),
            destructive_hint: true,
        };
        let read_ext = PolicyAction::ExternalRead {
            tool_name: "gmail__list_messages".into(),
            target: "inbox".into(),
        };

        // Even at permission_level == Full, external_action_policy == Ask gates every initiator
        let mut full_ask = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Ask,
            BotUnattendedPolicy::ParkNeedsYou,
        );
        assert_eq!(
            full_ask
                .evaluate(InitiatorKind::Person, &send_action)
                .outcome,
            PolicyOutcome::AskInteractive
        );
        assert_eq!(
            full_ask
                .evaluate(InitiatorKind::Routine, &send_action)
                .outcome,
            PolicyOutcome::ParkNeedsYou
        );
        assert_eq!(
            full_ask
                .evaluate(InitiatorKind::Channel, &delete_action)
                .outcome,
            PolicyOutcome::ParkNeedsYou
        );
        assert_eq!(
            full_ask
                .evaluate(InitiatorKind::Handoff, &delete_action)
                .outcome,
            PolicyOutcome::ParkNeedsYou
        );
        assert_eq!(
            full_ask
                .evaluate(InitiatorKind::System, &delete_action)
                .outcome,
            PolicyOutcome::ParkNeedsYou
        );
        assert_eq!(
            full_ask.evaluate(InitiatorKind::Routine, &read_ext).outcome,
            PolicyOutcome::Allow
        );

        // Per-routine unattended_override switches Routine from ParkNeedsYou -> FailClosed / Auto
        full_ask.unattended_override = Some(BotUnattendedPolicy::FailClosed);
        assert_eq!(
            full_ask
                .evaluate(InitiatorKind::Routine, &send_action)
                .outcome,
            PolicyOutcome::Deny
        );
        full_ask.unattended_override = Some(BotUnattendedPolicy::Auto);
        assert_eq!(
            full_ask
                .evaluate(InitiatorKind::Routine, &send_action)
                .outcome,
            PolicyOutcome::Allow
        );

        // external_action_policy == Auto allows ExternalIrreversible across all initiators
        let full_auto = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::FailClosed,
        );
        for init in [
            InitiatorKind::Person,
            InitiatorKind::Routine,
            InitiatorKind::Channel,
            InitiatorKind::Handoff,
            InitiatorKind::System,
        ] {
            assert_eq!(
                full_auto.evaluate(init, &send_action).outcome,
                PolicyOutcome::Allow
            );
            assert_eq!(
                full_auto.evaluate(init, &delete_action).outcome,
                PolicyOutcome::Allow
            );
        }

        // ReadOnly respects excluded_folders while allowing normal targets
        let ro_ok = PolicyAction::ReadOnly {
            target: "/repo/README.md".into(),
        };
        let ro_excluded = PolicyAction::ReadOnly {
            target: "/repo/secrets/token.txt".into(),
        };
        assert_eq!(
            full_auto.evaluate(InitiatorKind::Person, &ro_ok).outcome,
            PolicyOutcome::Allow
        );
        assert_eq!(
            full_auto
                .evaluate(InitiatorKind::Person, &ro_excluded)
                .outcome,
            PolicyOutcome::Deny
        );
    }

    #[test]
    fn path_containment_handles_traversals_and_real_symlinks() {
        assert!(is_path_under(Path::new("/repo/a/b"), Path::new("/repo")));
        assert!(is_path_under(Path::new("/repo"), Path::new("/repo")));
        assert!(!is_path_under(Path::new("/repo-2/a"), Path::new("/repo")));
        assert!(!is_path_under(
            Path::new("/repo/a/../../etc/passwd"),
            Path::new("/repo")
        ));
        assert!(is_path_under(
            Path::new("/repo/a/../secrets/key.env"),
            Path::new("/repo/secrets")
        ));
        assert!(!is_path_under(Path::new("relative/a"), Path::new("/repo")));
        assert!(!is_path_under(Path::new(""), Path::new("/repo")));
        assert!(!is_path_under(Path::new("/repo"), Path::new("")));

        // Relative path containment and `..` / `.` edge cases
        assert!(!is_path_under(Path::new("../.."), Path::new("..")));
        assert!(!is_path_under(
            Path::new("../../etc/passwd"),
            Path::new("..")
        ));
        assert!(!is_path_under(
            Path::new("../a/../../outside"),
            Path::new("..")
        ));
        assert!(is_path_under(Path::new("../a/b"), Path::new("..")));
        assert!(is_path_under(Path::new(".."), Path::new("..")));
        assert!(is_path_under(Path::new("a/b"), Path::new(".")));
        assert!(is_path_under(Path::new("./a/b"), Path::new(".")));
        assert!(is_path_under(Path::new("."), Path::new(".")));
        assert!(!is_path_under(Path::new(".."), Path::new(".")));
        assert!(!is_path_under(Path::new("a/../../b"), Path::new(".")));
        assert!(is_path_under(Path::new("a/.."), Path::new(".")));
        assert!(!is_path_under(Path::new("/repo/a"), Path::new(".")));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let tmp = tempdir().expect("tempdir");
            let repo = tmp.path().join("repo");
            let secrets = repo.join("secrets");
            let outside = tmp.path().join("outside");
            fs::create_dir_all(&secrets).expect("create secrets");
            fs::create_dir_all(&outside).expect("create outside");

            // Symlink inside repo escaping to outside
            let escape_link = repo.join("escape");
            symlink(&outside, &escape_link).expect("create escape symlink");
            assert!(!is_path_under(&escape_link.join("new_file.txt"), &repo));

            // Dangling symlink pointing to non-existent file inside excluded secrets folder
            let dangling_secret = repo.join("sneaky.env");
            symlink(secrets.join("future.env"), &dangling_secret).expect("create dangling link");
            assert!(is_path_under(&dangling_secret, &secrets));

            // Symlink loop inside allowed repo MUST fail closed across containment and policy checks
            let loop_a = repo.join("loop_a");
            let loop_b = repo.join("loop_b");
            symlink(&loop_b, &loop_a).expect("create loop_a -> loop_b");
            symlink(&loop_a, &loop_b).expect("create loop_b -> loop_a");
            assert!(!is_path_under(&loop_a, &repo));
            assert!(!is_path_under(&loop_a.join("child.txt"), &repo));

            let loop_policy = BotPolicySnapshot {
                bot_id: BotId("bot_loop".into()),
                permission_level: BotPermissionLevel::Full,
                external_action_policy: BotExternalActionPolicy::Auto,
                unattended_policy: BotUnattendedPolicy::Auto,
                unattended_override: None,
                restrict_to_allowed_roots: false,
                allowed_roots: vec![repo.clone()],
                excluded_folders: vec![secrets.clone()],
            };
            assert!(!loop_policy.is_allowed_root(&loop_a));
            assert!(loop_policy.is_excluded(&loop_a));
            assert_eq!(
                loop_policy
                    .evaluate(
                        InitiatorKind::Person,
                        &PolicyAction::WorkspaceWrite {
                            path: loop_a.clone(),
                        },
                    )
                    .outcome,
                PolicyOutcome::Deny
            );
            assert_eq!(
                loop_policy
                    .evaluate(
                        InitiatorKind::Person,
                        &PolicyAction::ShellCommand {
                            command: "ls".into(),
                            cwd: loop_a.clone(),
                        },
                    )
                    .outcome,
                PolicyOutcome::Deny
            );
            assert_eq!(
                loop_policy
                    .evaluate(
                        InitiatorKind::Person,
                        &PolicyAction::ReadOnly {
                            target: loop_a.to_string_lossy().into_owned(),
                        },
                    )
                    .outcome,
                PolicyOutcome::Deny
            );
        }

        // Windows verbatim prefix normalization helper
        assert_eq!(
            strip_verbatim_disk_prefix_str(r"\\?\C:\Users\dev\repo").as_deref(),
            Some(r"C:\Users\dev\repo")
        );
        assert_eq!(
            strip_verbatim_disk_prefix_str(r"\\?\UNC\server\share\repo").as_deref(),
            Some(r"\\server\share\repo")
        );
        assert_eq!(strip_verbatim_disk_prefix_str(r"C:\Users\dev\repo"), None);
    }

    #[test]
    fn empty_and_relative_paths_fail_closed_against_absolute_excluded_folders() {
        let full = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );

        // Empty path / cwd denied even in Full mode
        assert_eq!(
            full.evaluate(
                InitiatorKind::Person,
                &PolicyAction::WorkspaceWrite {
                    path: PathBuf::new(),
                },
            )
            .outcome,
            PolicyOutcome::Deny
        );
        assert_eq!(
            full.evaluate(
                InitiatorKind::Person,
                &PolicyAction::ShellCommand {
                    command: "ls".into(),
                    cwd: PathBuf::new(),
                },
            )
            .outcome,
            PolicyOutcome::Deny
        );

        // Relative paths cannot be proven outside absolute excluded_folders (`/repo/secrets`)
        assert_eq!(
            full.evaluate(
                InitiatorKind::Person,
                &PolicyAction::WorkspaceWrite {
                    path: PathBuf::from("secrets/api.env"),
                },
            )
            .outcome,
            PolicyOutcome::Deny
        );
        assert_eq!(
            full.evaluate(
                InitiatorKind::Person,
                &PolicyAction::ShellCommand {
                    command: "cat api.env".into(),
                    cwd: PathBuf::from("secrets"),
                },
            )
            .outcome,
            PolicyOutcome::Deny
        );
        assert_eq!(
            full.evaluate(
                InitiatorKind::Person,
                &PolicyAction::ReadOnly {
                    target: "secrets/api.env".into(),
                },
            )
            .outcome,
            PolicyOutcome::Deny
        );
        assert_eq!(
            full.evaluate(
                InitiatorKind::Person,
                &PolicyAction::ReadOnly {
                    target: "./secrets/api.env".into(),
                },
            )
            .outcome,
            PolicyOutcome::Deny
        );

        // Opaque keys & URIs remain allowed in ReadOnly
        for opaque in ["memory:global", "git:status", "https://example.com/docs"] {
            assert_eq!(
                full.evaluate(
                    InitiatorKind::Person,
                    &PolicyAction::ReadOnly {
                        target: opaque.into(),
                    },
                )
                .outcome,
                PolicyOutcome::Allow,
                "expected opaque read-only target `{opaque}` to be allowed"
            );
        }
    }

    #[test]
    fn classify_external_tool_verb_follows_first_verb_rule() {
        use ExternalIrreversibleCategory::*;

        // destructive_hint always yields ExternalDelete
        assert_eq!(
            classify_external_tool_verb("custom_noop_tool", true),
            Some(ExternalDelete)
        );

        // Required regression cases
        assert_eq!(
            classify_external_tool_verb("HUBSPOT_ARCHIVE_CONTACT", false),
            Some(ExternalDelete)
        );
        assert_eq!(classify_external_tool_verb("unarchive", false), None);
        assert_eq!(
            classify_external_tool_verb("HUBSPOT_UNARCHIVE_CONTACT", false),
            None
        );
        assert_eq!(
            classify_external_tool_verb("STRIPE_POST_V1_PLANS_OVERVIEW", false),
            None
        );
        assert_eq!(classify_external_tool_verb("list_archived", false), None);

        // Payment
        assert_eq!(
            classify_external_tool_verb("stripe__pay_invoice", false),
            Some(Payment)
        );
        assert_eq!(
            classify_external_tool_verb("stripe.charge_customer", false),
            Some(Payment)
        );
        assert_eq!(
            classify_external_tool_verb("billing__purchaseCredits", false),
            Some(Payment)
        );

        // ExternalDelete
        assert_eq!(
            classify_external_tool_verb("github__delete_branch", false),
            Some(ExternalDelete)
        );
        assert_eq!(
            classify_external_tool_verb("s3.remove_object", false),
            Some(ExternalDelete)
        );
        assert_eq!(
            classify_external_tool_verb("tf__destroy_cluster", false),
            Some(ExternalDelete)
        );
        assert_eq!(
            classify_external_tool_verb("db__drop_table", false),
            Some(ExternalDelete)
        );

        // ExternalSendToOther
        assert_eq!(
            classify_external_tool_verb("gmail__send_email", false),
            Some(ExternalSendToOther)
        );
        assert_eq!(
            classify_external_tool_verb("crm.email_customer", false),
            Some(ExternalSendToOther)
        );
        assert_eq!(
            classify_external_tool_verb("slack__post_message", false),
            Some(ExternalSendToOther)
        );
        assert_eq!(
            classify_external_tool_verb("SLACK_POST_MESSAGE", false),
            Some(ExternalSendToOther)
        );
        assert_eq!(
            classify_external_tool_verb("discord__broadcast_update", false),
            Some(ExternalSendToOther)
        );

        // PublicPublish
        assert_eq!(
            classify_external_tool_verb("npm__publish_package", false),
            Some(PublicPublish)
        );
        assert_eq!(
            classify_external_tool_verb("vercel.deploy_prod", false),
            Some(PublicPublish)
        );
        assert_eq!(
            classify_external_tool_verb("github__release_tag", false),
            Some(PublicPublish)
        );

        // PermissionOrShareChange
        assert_eq!(
            classify_external_tool_verb("gdrive__share_file", false),
            Some(PermissionOrShareChange)
        );
        assert_eq!(
            classify_external_tool_verb("iam__grant_role", false),
            Some(PermissionOrShareChange)
        );
        assert_eq!(
            classify_external_tool_verb("iam.revoke_session", false),
            Some(PermissionOrShareChange)
        );

        // SecurityOrCredentialChange
        assert_eq!(
            classify_external_tool_verb("vault__rotate_secret", false),
            Some(SecurityOrCredentialChange)
        );
        assert_eq!(
            classify_external_tool_verb("okta__reset_password", false),
            Some(SecurityOrCredentialChange)
        );
        assert_eq!(
            classify_external_tool_verb("aws__update_credential", false),
            Some(SecurityOrCredentialChange)
        );

        // Dotted multi-segment MCP names (must preserve verb after `__` or single leading `<ns>.`)
        assert_eq!(
            classify_external_tool_verb("okta__password.reset", false),
            Some(SecurityOrCredentialChange)
        );
        assert_eq!(
            classify_external_tool_verb("github__delete.branch", false),
            Some(ExternalDelete)
        );
        assert_eq!(
            classify_external_tool_verb("iam.revoke.session", false),
            Some(PermissionOrShareChange)
        );
        assert_eq!(
            classify_external_tool_verb("slack.post.message", false),
            Some(ExternalSendToOther)
        );
        assert_eq!(
            classify_external_tool_verb("stripe.charge.customer", false),
            Some(Payment)
        );
        assert_eq!(
            classify_external_tool_verb("slack.chat.postMessage", false),
            Some(ExternalSendToOther)
        );
        assert_eq!(
            classify_external_tool_verb("batch_delete_items", false),
            Some(ExternalDelete)
        );

        // Compound irreversible MCP tools under generic mutation verbs
        assert_eq!(
            classify_external_tool_verb("stripe__create_charge", false),
            Some(Payment)
        );
        assert_eq!(
            classify_external_tool_verb("gdrive__create_permission", false),
            Some(PermissionOrShareChange)
        );
        assert_eq!(
            classify_external_tool_verb("s3__put_bucket_policy", false),
            Some(PermissionOrShareChange)
        );
        assert_eq!(
            classify_external_tool_verb("github__add_collaborator", false),
            Some(PermissionOrShareChange)
        );
        assert_eq!(
            classify_external_tool_verb("github__create_release", false),
            Some(PublicPublish)
        );
        assert_eq!(
            classify_external_tool_verb("vercel__create_deployment", false),
            Some(PublicPublish)
        );
        assert_eq!(
            classify_external_tool_verb("aws__create_access_key", false),
            Some(SecurityOrCredentialChange)
        );
        assert_eq!(
            classify_external_tool_verb("vault__write_secret", false),
            Some(SecurityOrCredentialChange)
        );
        assert_eq!(
            classify_external_tool_verb("okta__reset_mfa", false),
            Some(SecurityOrCredentialChange)
        );

        // Safe reads, dotted reads, ordinary content writes, and noun-only refs -> None
        for safe_tool in [
            "gmail__list_emails",
            "gmail__get_email",
            "gmail__draft_email",
            "github__get_deleted_comments",
            "iam__list_credentials",
            "okta__check_password_policy",
            "cms__create_blog_post",
            "cms__update_blog_post",
            "docs__create_document",
            "blog__edit_post",
            "fs__write_file",
            "notes__update_note",
            "okta__password_policy",
            "slack.get.post",
            "hubspot.list.archive",
            "iam.get.password",
            "SLACK_GET_POST",
            "HUBSPOT_GET_ARCHIVE",
            "HUBSPOT_LIST_ARCHIVED_CONTACTS",
            "",
        ] {
            assert_eq!(
                classify_external_tool_verb(safe_tool, false),
                None,
                "expected safe tool `{safe_tool}` to classify as None"
            );
        }
    }

    #[test]
    fn to_audit_event_scrubs_summary_and_maps_outcomes() {
        let policy = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Ask,
            BotUnattendedPolicy::ParkNeedsYou,
        );
        let multiline_cmd = format!("echo\t\"hello\"\n{}\r\n\x00tail", "x".repeat(400));
        let action = PolicyAction::ShellCommand {
            command: multiline_cmd,
            cwd: PathBuf::from("/repo"),
        };

        for (outcome, expected_decision) in [
            (PolicyOutcome::Allow, "allow"),
            (PolicyOutcome::AskInteractive, "ask"),
            (PolicyOutcome::ParkNeedsYou, "ask"),
            (PolicyOutcome::Deny, "deny"),
        ] {
            let eval = PolicyEvaluation {
                outcome,
                reason: "line1\nline2\tchecked".into(),
            };
            let event = policy.to_audit_event(
                Some(RunId("run_42".into())),
                InitiatorKind::Routine,
                Some("rtn_1\nextra".into()),
                &action,
                &eval,
            );
            assert_eq!(event.bot_id, policy.bot_id);
            assert_eq!(event.run_id, Some(RunId("run_42".into())));
            assert_eq!(event.initiator_kind, InitiatorKind::Routine);
            assert_eq!(event.initiator_ref.as_deref(), Some("rtn_1 extra"));
            assert_eq!(event.tool_name, "shell_command");
            assert_eq!(event.decision, expected_decision);
            assert_eq!(event.reason.as_deref(), Some("line1 line2 checked"));

            let summary = event.target_summary.expect("target summary present");
            assert!(summary.starts_with("cwd=/repo: "));
            assert!(summary.chars().count() <= MAX_AUDIT_TARGET_SUMMARY_CHARS);
            assert!(!summary.contains('\n'));
            assert!(!summary.contains('\r'));
            assert!(!summary.contains('\0'));
            assert!(summary.ends_with('…'));
        }

        // Inline secrets are redacted before truncation across headers, env vars, URLs, and prefixes
        let secret_cmd = PolicyAction::ShellCommand {
            command: "curl -H 'Authorization: Bearer sk-secret123' -H 'Proxy-Auth: Basic dXNlcjpwYXNz' API_KEY=ghp_abc123456 https://alice:hunter2@api.example.com?token=xyz&ok=1 AKIAIOSFODNN7EXAMPLE disk-usage".into(),
            cwd: PathBuf::from("/repo"),
        };
        let secret_eval = policy.evaluate(InitiatorKind::Person, &secret_cmd);
        let secret_event =
            policy.to_audit_event(None, InitiatorKind::Person, None, &secret_cmd, &secret_eval);
        let scrubbed = secret_event
            .target_summary
            .expect("redacted summary present");
        for leaked in [
            "sk-secret123",
            "dXNlcjpwYXNz",
            "ghp_abc123456",
            "alice",
            "hunter2",
            "token=xyz",
            "AKIAIOSFODNN7EXAMPLE",
        ] {
            assert!(
                !scrubbed.contains(leaked),
                "expected secret `{leaked}` to be redacted from `{scrubbed}`"
            );
        }
        assert!(scrubbed.contains("Bearer [REDACTED]"));
        assert!(scrubbed.contains("Basic [REDACTED]"));
        assert!(scrubbed.contains("API_KEY=[REDACTED]"));
        assert!(scrubbed.contains("https://[REDACTED]@api.example.com?token=[REDACTED]"));
        assert!(scrubbed.contains("disk-usage"));

        // Blank external tool name falls back to non-empty canonical label for SQLite audit check
        let blank_ext = PolicyAction::ExternalIrreversible {
            category: ExternalIrreversibleCategory::Payment,
            tool_name: "   \n ".into(),
            target: "inv_99".into(),
            destructive_hint: false,
        };
        let eval = policy.evaluate(InitiatorKind::Routine, &blank_ext);
        let ext_event =
            policy.to_audit_event(None, InitiatorKind::Routine, None, &blank_ext, &eval);
        assert_eq!(ext_event.tool_name, "external_irreversible");
        assert_eq!(ext_event.decision, "ask");
        assert_eq!(ext_event.target_summary.as_deref(), Some("inv_99"));
    }

    #[test]
    fn p0_3_shell_command_denies_excluded_folder_arguments_and_redirections() {
        let mut policy = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        policy.excluded_folders = vec![
            PathBuf::from("/Users/dev/.ssh"),
            PathBuf::from("/repo/secrets"),
        ];

        let safe_cmd = PolicyAction::ShellCommand {
            command: "git status && cargo test -p pigcode-host".to_owned(),
            cwd: PathBuf::from("/repo"),
        };
        assert_eq!(
            policy.evaluate(InitiatorKind::Person, &safe_cmd).outcome,
            PolicyOutcome::Allow
        );

        for blocked_cmd in [
            "cat /Users/dev/.ssh/id_ed25519",
            "cp ../repo/secrets/prod.env /tmp/out",
            "echo leaked > /repo/secrets/token.txt",
            "grep -r key --file=/Users/dev/.ssh/config .",
            "rm -rf \"/repo/secrets\"",
        ] {
            let act = PolicyAction::ShellCommand {
                command: blocked_cmd.to_owned(),
                cwd: PathBuf::from("/repo"),
            };
            let eval = policy.evaluate(InitiatorKind::Person, &act);
            assert_eq!(
                eval.outcome,
                PolicyOutcome::Deny,
                "expected shell command `{blocked_cmd}` to be denied by excluded_folders, got {eval:?}"
            );
        }
    }

    #[test]
    fn round2_shell_excluded_folders_catches_cjk_nested_quotes_cd_and_windows_backslashes() {
        let mut policy = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        policy.excluded_folders = vec![
            PathBuf::from("/Users/dev/.ssh"),
            PathBuf::from("/repo/机密"),
            PathBuf::from("/repo/secrets"),
        ];

        for blocked_cmd in [
            "rm -rf 机密",
            "cat 机密/key.txt",
            "sh -c 'cat /Users/dev/.ssh/id_rsa'",
            "bash -lc \"cat /repo/secrets/prod.env\"",
            "cd .. && cat .ssh/id_rsa",
            "cd /Users/dev && ls .ssh",
            "pushd /repo/secrets && cat token.txt",
        ] {
            let act = PolicyAction::ShellCommand {
                command: blocked_cmd.to_owned(),
                cwd: PathBuf::from("/Users/dev/project"),
            };
            let act = if blocked_cmd.contains("机密") {
                PolicyAction::ShellCommand {
                    command: blocked_cmd.to_owned(),
                    cwd: PathBuf::from("/repo"),
                }
            } else {
                act
            };
            let eval = policy.evaluate(InitiatorKind::Person, &act);
            assert_eq!(
                eval.outcome,
                PolicyOutcome::Deny,
                "expected `{blocked_cmd}` to be denied by excluded_folders, got {eval:?}"
            );
        }

        // Windows drive backslashes must remain intact during shell tokenization.
        let win_tokens = extract_shell_path_candidates(r"type C:\Users\dev\.ssh\id_rsa");
        assert!(
            win_tokens.iter().any(|t| t == r"C:\Users\dev\.ssh\id_rsa"),
            "Windows backslashes must not be stripped: {win_tokens:?}"
        );
    }

    #[test]
    fn round3_shell_excluded_folders_catches_cd_flags_no_space_quotes_and_root_cap() {
        let mut policy = sample_policy(
            BotPermissionLevel::Ask,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        policy.excluded_folders = vec![PathBuf::from("/Users/dev/.ssh")];
        policy.restrict_to_allowed_roots = true;

        for blocked_cmd in [
            "cd -- /Users/dev && cat .ssh/id_rsa",
            "cd -P /Users/dev && cat .ssh/id_rsa",
            "sh -c 'cat</Users/dev/.ssh/id_rsa'",
            "python3 -c 'open(\"/Users/dev/.ssh/id_rsa\").read()'",
        ] {
            let act = PolicyAction::ShellCommand {
                command: blocked_cmd.to_owned(),
                cwd: PathBuf::from("/repo"),
            };
            assert_eq!(
                policy.evaluate(InitiatorKind::Person, &act).outcome,
                PolicyOutcome::Deny,
                "expected `{blocked_cmd}` to be denied by excluded_folders"
            );
        }

        // `restrict_to_allowed_roots = true` hard-denies out-of-root writes/shell even on Ask+Auto.
        assert_eq!(
            policy
                .evaluate(
                    InitiatorKind::Handoff,
                    &PolicyAction::WorkspaceWrite {
                        path: PathBuf::from("/outside/file.txt"),
                    }
                )
                .outcome,
            PolicyOutcome::Deny
        );
        assert_eq!(
            policy
                .evaluate(
                    InitiatorKind::Handoff,
                    &PolicyAction::ShellCommand {
                        command: "echo hi".into(),
                        cwd: PathBuf::from("/outside"),
                    }
                )
                .outcome,
            PolicyOutcome::Deny
        );
    }

    #[test]
    fn round4_shell_excluded_folders_catches_newline_cd_attached_flags_and_colon_env_lists() {
        let mut policy = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        policy.excluded_folders = vec![PathBuf::from("/Users/dev/.ssh")];

        for blocked_cmd in [
            "cd /Users/dev\ncat .ssh/id_rsa",
            "tar -xf/Users/dev/.ssh/archive.tar",
            "ssh -F/Users/dev/.ssh/config host",
            "sh -c\"/Users/dev/.ssh/run.sh\"",
            "PYTHONPATH=/repo:/Users/dev/.ssh python3 app.py",
            // Unknown `~other_user/` tilde expansion must fail closed when excluded_folders is set.
            "cat ~unknown_other_user_r4/.ssh/id_rsa",
        ] {
            let act = PolicyAction::ShellCommand {
                command: blocked_cmd.to_owned(),
                cwd: PathBuf::from("/repo"),
            };
            let eval = policy.evaluate(InitiatorKind::Person, &act);
            assert_eq!(
                eval.outcome,
                PolicyOutcome::Deny,
                "expected `{blocked_cmd}` to be denied by excluded_folders, got {eval:?}"
            );
        }

        // `~<current_user>/` expands cleanly against HOME when USER/LOGNAME is set.
        if let (Some(home), Some(user)) = (
            std::env::var_os("HOME").map(PathBuf::from),
            std::env::var("USER")
                .ok()
                .filter(|u| !u.is_empty())
                .or_else(|| std::env::var("LOGNAME").ok().filter(|u| !u.is_empty())),
        ) {
            policy.excluded_folders = vec![home.join(".ssh")];
            let act = PolicyAction::ShellCommand {
                command: format!("cat ~{user}/.ssh/id_rsa"),
                cwd: PathBuf::from("/repo"),
            };
            assert_eq!(
                policy.evaluate(InitiatorKind::Person, &act).outcome,
                PolicyOutcome::Deny,
                "~<current_user>/.ssh must expand and be denied"
            );
        }
    }

    #[test]
    fn round5_shell_tilde_quoting_vars_c_flag_short_flags_and_cmdsubst() {
        let mut policy = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        policy.excluded_folders = vec![
            PathBuf::from("/repo/.ssh"),
            PathBuf::from("/Users/dev/.ssh"),
        ];

        // 1. Quoted tilde strings, regex `=~` operators, and bare non-path filenames starting
        //    with `~` MUST NOT trigger false-positive fail-closed denials.
        for allowed_cmd in [
            "grep '~foo' README.md",
            "grep \"~bar\" src/lib.rs",
            "perl -ne '$_=~foo' src/lib.rs",
            "ls ~lock.file",
        ] {
            let act = PolicyAction::ShellCommand {
                command: allowed_cmd.to_owned(),
                cwd: PathBuf::from("/repo"),
            };
            let eval = policy.evaluate(InitiatorKind::Person, &act);
            assert_eq!(
                eval.outcome,
                PolicyOutcome::Allow,
                "expected `{allowed_cmd}` to be allowed without false-positive tilde deny, got {eval:?}"
            );
        }

        // 2. Shell tilde/var/`-C`/short-flag/command-substitution bypasses MUST be denied.
        for blocked_cmd in [
            "cat ~+/.ssh/id_rsa",
            "cd - && cat id_rsa",
            "cat ${PWD}/.ssh/id_rsa",
            "cat $PWD/.ssh/id_rsa",
            "tar -C .ssh -xf archive.tar",
            "cat -f.ssh/id_rsa",
            "cat $(pwd)/.ssh/id_rsa",
            "cat `pwd`/.ssh/id_rsa",
        ] {
            let act = PolicyAction::ShellCommand {
                command: blocked_cmd.to_owned(),
                cwd: PathBuf::from("/repo"),
            };
            let eval = policy.evaluate(InitiatorKind::Person, &act);
            assert_eq!(
                eval.outcome,
                PolicyOutcome::Deny,
                "expected `{blocked_cmd}` to be denied by excluded_folders, got {eval:?}"
            );
        }

        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            policy.excluded_folders = vec![home.join(".ssh")];
            let act = PolicyAction::ShellCommand {
                command: "cat ${HOME:-/tmp}/.ssh/id_rsa".to_owned(),
                cwd: PathBuf::from("/repo"),
            };
            assert_eq!(
                policy.evaluate(InitiatorKind::Person, &act).outcome,
                PolicyOutcome::Deny,
                "${{HOME:-...}}/.ssh must expand and be denied"
            );
        }
    }

    #[test]
    fn round6_shell_utf8_flags_var_tilde_posix_expansions_double_backticks_and_long_dir_flags() {
        let mut policy = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        policy.excluded_folders = vec![PathBuf::from("/parent/.ssh")];

        // 1. P1-2: Multi-byte UTF-8 characters immediately following `-` MUST NEVER panic.
        for safe_utf8_cmd in ["echo -中文", "echo -—", "rg -测试 src/"] {
            let act = PolicyAction::ShellCommand {
                command: safe_utf8_cmd.to_owned(),
                cwd: PathBuf::from("/parent/repo"),
            };
            assert_eq!(
                policy.evaluate(InitiatorKind::Person, &act).outcome,
                PolicyOutcome::Allow,
                "UTF-8 token `{safe_utf8_cmd}` must not panic or false-positive"
            );
        }

        // 2. P1-3: Double-quoted backticks, nested `sh -c` backticks, and `--directory` / `--chdir`
        //    MUST be denied while ordinary single-quoted tilde literals stay allowed.
        for blocked_cmd in [
            "cat \"`pwd`/../.ssh/id_rsa\"",
            "sh -c 'cat `pwd`/../.ssh/id_rsa'",
            "tar --directory .. -cf /tmp/a.tar .ssh/id_rsa",
            "env --chdir=.. cat .ssh/id_rsa",
        ] {
            let act = PolicyAction::ShellCommand {
                command: blocked_cmd.to_owned(),
                cwd: PathBuf::from("/parent/repo"),
            };
            assert_eq!(
                policy.evaluate(InitiatorKind::Person, &act).outcome,
                PolicyOutcome::Deny,
                "expected `{blocked_cmd}` to be denied by excluded_folders"
            );
        }
        assert_eq!(
            policy
                .evaluate(
                    InitiatorKind::Person,
                    &PolicyAction::ShellCommand {
                        command: "grep '~foo' README.md".to_owned(),
                        cwd: PathBuf::from("/parent/repo"),
                    },
                )
                .outcome,
            PolicyOutcome::Allow,
            "single-quoted tilde literal stays allowed"
        );

        // 3. P1-3: Variable assignment `F=~/...`, `PYTHONPATH=~/.ssh:.`, and POSIX `${HOME:=...}`
        //    / `${HOME=...}` / `${HOME%/}` / `${HOME#}` expansions MUST be denied.
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            policy.excluded_folders = vec![home.join(".ssh")];
            for blocked_home_cmd in [
                "F=~/.ssh/id_rsa && cat \"$F\"",
                "PYTHONPATH=~/.ssh:. python3 app.py",
                "cat ${HOME:=/tmp}/.ssh/id_rsa",
                "cat ${HOME=/tmp}/.ssh/id_rsa",
                "cat ${HOME%/}/.ssh/id_rsa",
                "cat ${HOME#}/.ssh/id_rsa",
                "cat -f${HOME:=/tmp}/.ssh/id_rsa",
            ] {
                let act = PolicyAction::ShellCommand {
                    command: blocked_home_cmd.to_owned(),
                    cwd: PathBuf::from("/parent/repo"),
                };
                assert_eq!(
                    policy.evaluate(InitiatorKind::Person, &act).outcome,
                    PolicyOutcome::Deny,
                    "expected `{blocked_home_cmd}` to be denied by HOME excluded_folders"
                );
            }
        }
    }

    #[test]
    fn round7_shell_excluded_folders_bypasses_mixed_quote_colon_tilde_cflag_subshell_and_param_expansion()
     {
        let mut policy = sample_policy(
            BotPermissionLevel::Workspace,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        policy.allowed_roots = vec![PathBuf::from("/parent/repo")];
        policy.excluded_folders = vec![PathBuf::from("/parent/repo/secrets")];

        for blocked_cmd in [
            // 1. Mixed-quote backtick suffix (`single_quoted` bypass)
            "cat `pwd`/'secrets/api.env'",
            // 4. Quoted attached `-C<dir>` directory tracking
            "tar -C\"secrets\" -cf /tmp/a.tar api.env",
            // 5. Quoted `$(...)` suffix
            "cat $(pwd)/\"secrets/api.env\"",
            // 6. `${HOME:+word}` and `${UNSET:-word}` parameter expansions
            "cat ${HOME:+/parent/repo/secrets/api.env}",
            "cat ${UNSET:-/parent/repo/secrets/api.env}",
            "cat ${UNSET:-secrets}/api.env",
        ] {
            let act = PolicyAction::ShellCommand {
                command: blocked_cmd.to_owned(),
                cwd: PathBuf::from("/parent/repo"),
            };
            assert_eq!(
                policy.evaluate(InitiatorKind::Person, &act).outcome,
                PolicyOutcome::Deny,
                "Round 7 P1-2: expected `{blocked_cmd}` to be denied by excluded_folders"
            );
        }

        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            policy.excluded_folders = vec![home.join(".ssh")];
            for blocked_home_cmd in [
                // 2. Colon inside `${...}` must not split `--flag=${HOME:=/tmp}/...`
                "tool --file=${HOME:=/tmp}/.ssh/id_rsa",
                "F=${HOME:-}/.ssh/id_rsa && cat \"$F\"",
                // 3. Partial-quoted leading `~` still expands in POSIX shells
                "cat ~/.ssh/\"id_rsa\"",
                "cat ~/\".ssh\"/id_rsa",
                "cd ~/\".ssh\" && cat id_rsa",
                // 4. Quoted attached `-C"$HOME"`
                "env -C\"$HOME\" cat .ssh/id_rsa",
            ] {
                let act = PolicyAction::ShellCommand {
                    command: blocked_home_cmd.to_owned(),
                    cwd: PathBuf::from("/parent/repo"),
                };
                assert_eq!(
                    policy.evaluate(InitiatorKind::Person, &act).outcome,
                    PolicyOutcome::Deny,
                    "Round 7 P1-2: expected `{blocked_home_cmd}` to be denied by HOME excluded_folders"
                );
            }
            // Fully quoted leading `"~/.ssh/id_rsa"` remains literal (no false positive).
            let literal_tilde = PolicyAction::ShellCommand {
                command: "echo \"~/.ssh/id_rsa\"".to_owned(),
                cwd: PathBuf::from("/parent/repo"),
            };
            assert_eq!(
                policy
                    .evaluate(InitiatorKind::Person, &literal_tilde)
                    .outcome,
                PolicyOutcome::Allow,
                "fully double-quoted leading tilde must remain literal"
            );
        }
    }

    #[test]
    fn round8_shell_allowed_roots_excluded_bypasses_and_quoted_prose_false_positives() {
        // 1. R8-P1-1: Workspace mode & `restrict_to_allowed_roots` enforce `allowed_roots` on
        //    redirections, `cd`/`-C`/bundled `-cC`, and explicit out-of-root arguments while
        //    allowing benign workspace dev commands (`/dev/null`, `/usr/bin/env`, commit prose).
        let mut ws = sample_policy(
            BotPermissionLevel::Workspace,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        ws.allowed_roots = vec![PathBuf::from("/parent/repo")];
        ws.excluded_folders = vec![PathBuf::from("/parent/secrets")];

        for escape_cmd in [
            "echo pwned > /Users/dev/outside.txt",
            "echo pwned >> /Users/dev/outside.txt",
            "cd /Users/dev && rm -rf target_dir",
            "rm -rf ../outside",
            "git -C /Users/dev status",
            "tar -cC /Users/dev -cf out.tar foo",
            "cat /etc/passwd",
        ] {
            let act = PolicyAction::ShellCommand {
                command: escape_cmd.to_owned(),
                cwd: PathBuf::from("/parent/repo"),
            };
            assert_eq!(
                ws.evaluate(InitiatorKind::Person, &act).outcome,
                PolicyOutcome::Deny,
                "R8-P1-1: Workspace mode must deny out-of-root shell command `{escape_cmd}`"
            );
        }
        // Full mode with `restrict_to_allowed_roots = true` (capped Handoff) also denies escapes.
        let mut capped_full = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        capped_full.restrict_to_allowed_roots = true;
        capped_full.allowed_roots = vec![PathBuf::from("/parent/repo")];
        capped_full.excluded_folders = Vec::new();
        assert_eq!(
            capped_full
                .evaluate(
                    InitiatorKind::Handoff,
                    &PolicyAction::ShellCommand {
                        command: "echo pwned > /Users/dev/outside.txt".into(),
                        cwd: PathBuf::from("/parent/repo"),
                    },
                )
                .outcome,
            PolicyOutcome::Deny
        );

        for benign_ws_cmd in [
            "cargo test 2>/dev/null",
            "/usr/bin/env git status",
            "git commit -m \"fix /api/v1 and cd - handling\"",
            "rg \"cd -\" src/",
            "echo \"see ~other/docs\"",
            "rg \"use ~-\" src/",
        ] {
            let act = PolicyAction::ShellCommand {
                command: benign_ws_cmd.to_owned(),
                cwd: PathBuf::from("/parent/repo"),
            };
            let eval = ws.evaluate(InitiatorKind::Person, &act);
            assert_eq!(
                eval.outcome,
                PolicyOutcome::Allow,
                "R8-P1-1/R8-P2-4: benign workspace command `{benign_ws_cmd}` must be allowed; got {eval:?}"
            );
        }

        // 2. R8-P1-2: All concrete `excluded_folders` shell & ReadOnly bypasses must be denied.
        let mut full = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        full.allowed_roots = vec![PathBuf::from("/Users/dev/repo")];
        full.excluded_folders = vec![
            PathBuf::from("/Users/dev/.ssh"),
            PathBuf::from("/parent/secrets"),
        ];

        assert_eq!(
            full.evaluate(
                InitiatorKind::Person,
                &PolicyAction::ReadOnly {
                    target: "file:///Users/dev/.ssh/id_rsa".into(),
                },
            )
            .outcome,
            PolicyOutcome::Deny,
            "ReadOnly file:// URI into excluded folder must be denied"
        );

        for bypass_cmd in [
            // file:// URIs
            "curl file:///Users/dev/.ssh/id_rsa",
            "URL=file:///Users/dev/.ssh/id_rsa",
            "curl file://localhost/Users/dev/.ssh/id_rsa",
            // ANSI-C `$'...'` and locale `$"..."` quoting
            "cat $'/Users/dev/.ssh/id_rsa'",
            "cat $'/parent/secrets/api.env'",
            "cat $\"/Users/dev/.ssh/id_rsa\"",
            "cat /Users/dev/$'.ssh/id_rsa'",
            // POSIX % / # / Bash / substitution / multi-${...} / unset var / nested / substring
            "cat ${PWD%/*}/.ssh/id_rsa",
            "cat ${PWD/repo/.ssh}/id_rsa",
            "cat ${UNSET1:-/parent}/${UNSET2:-secrets}/api.env",
            "cat ${EMPTY}/Users/dev/.ssh/id_rsa",
            "cat $EMPTY/Users/dev/.ssh/id_rsa",
            "cat /Users/dev/.${EMPTY}ssh/id_rsa",
            // cd $(pwd)/.. and bundled tar -cC
            "cd $(pwd)/.. && cat .ssh/id_rsa",
            "cd \"$(pwd)/..\" && cat .ssh/id_rsa",
            "tar -cC /Users/dev .ssh/id_rsa",
            // Real shell-eval `cd -` must still fail closed!
            "sh -c \"cd - && cat .ssh/id_rsa\"",
        ] {
            let act = PolicyAction::ShellCommand {
                command: bypass_cmd.to_owned(),
                cwd: PathBuf::from("/Users/dev/repo"),
            };
            assert_eq!(
                full.evaluate(InitiatorKind::Person, &act).outcome,
                PolicyOutcome::Deny,
                "R8-P1-2: expected bypass `{bypass_cmd}` to be denied by excluded_folders"
            );
        }

        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            full.excluded_folders = vec![home.join(".ssh")];
            for home_bypass in [
                "cat ${HOME}/${UNSET:-.ssh}/id_rsa",
                "cat ${HOME}/${EMPTY}.ssh/id_rsa",
                "cat ${X:-${HOME}}/.ssh/id_rsa",
                "cat ${HOME:0}/.ssh/id_rsa",
            ] {
                let act = PolicyAction::ShellCommand {
                    command: home_bypass.to_owned(),
                    cwd: PathBuf::from("/Users/dev/repo"),
                };
                assert_eq!(
                    full.evaluate(InitiatorKind::Person, &act).outcome,
                    PolicyOutcome::Deny,
                    "R8-P1-2: expected HOME bypass `{home_bypass}` to be denied"
                );
            }
        }
    }

    #[test]
    fn round9_shell_policy_bypasses_and_workspace_developer_false_positives() {
        let mut ws = sample_policy(
            BotPermissionLevel::Workspace,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        ws.allowed_roots = vec![PathBuf::from("/work/repo")];
        ws.excluded_folders = vec![PathBuf::from("/Users/dev/.ssh")];

        // 1. R9-P1-1..P1-4: Every bypass MUST be denied in Workspace mode.
        for blocked_cmd in [
            // R9-P1-1: unnormalized `/bin/..` and `/dev/fd/..` traversal
            "/bin/../tmp/evil.sh",
            "/usr/bin/../../Users/victim/script.sh",
            "echo pwned > /dev/fd/../../../../tmp/pwned",
            "rm -rf /dev/fd/../../../../tmp/victim",
            // R9-P1-2: POSIX command wrappers & double-quoted backticks
            "env sh -c 'rm -rf /tmp/victim'",
            "/usr/bin/env bash -c 'echo pwned > /Users/dev/outside.txt'",
            "command -p sh -c 'cd - && cat .ssh/id_rsa'",
            "exec bash -c 'cd /tmp && rm -rf victim'",
            "nohup sh -c 'echo x > /tmp/out'",
            "timeout 10s sh -c 'cat /etc/passwd'",
            "echo \"`rm -rf /tmp/victim`\"",
            // R9-P1-3: empty-output subshells + double-quoted `pwd -P`
            "cat $(true)/Users/dev/.ssh/id_rsa",
            "echo x > \"$(true)/tmp/pwned\"",
            "cat `true`/Users/dev/.ssh/id_rsa",
            "cd \"$(pwd -P)/..\" && ls",
            // R9-P1-4: unknown vars, unhandled `${...}`, braces, ANSI-C hex/octal escapes
            "echo x > $X/tmp/pwned",
            "cat ${X}/etc/passwd",
            "cd $X/tmp && rm -rf victim",
            "cat ${!X}/Users/dev/.ssh/id_rsa",
            "cat {a,/etc/passwd}",
            "cat {.,..}/secrets/api.env",
            "rm -rf {a,/tmp/victim}",
            "cat $'\\x2fUsers\\x2fdev\\x2f.ssh\\x2fid_rsa'",
            "cat $'\\x2e\\x2e/secrets/api.env'",
            // Subshell dir restoration: `(cd sub) && cat ../outside` escapes `/work/repo`!
            "(cd sub && echo ok) && cat ../outside",
            // Hostile sed/awk/rg arguments targeting outside files must STILL be denied!
            "rg '/api/v1' /etc/passwd",
            "sed -n 'w /tmp/pwned' src/lib.rs",
            "awk 'BEGIN { system(\"rm -rf /tmp/victim\") }' logs.txt",
        ] {
            let act = PolicyAction::ShellCommand {
                command: blocked_cmd.to_owned(),
                cwd: PathBuf::from("/work/repo"),
            };
            let eval = ws.evaluate(InitiatorKind::Person, &act);
            assert_eq!(
                eval.outcome,
                PolicyOutcome::Deny,
                "R9-P1: expected bypass `{blocked_cmd}` to be DENIED in Workspace mode, got {eval:?}"
            );
        }

        // 2. R9-P1-2..P1-4 under Full mode `excluded_folders` (including HOME vars).
        let mut full = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        full.excluded_folders = vec![PathBuf::from("/Users/dev/.ssh")];
        for blocked_full in [
            "env sh -c 'cd /Users/dev/.ssh && cat id_rsa'",
            "cat $(true)/Users/dev/.ssh/id_rsa",
            "cat `true`/Users/dev/.ssh/id_rsa",
            "cat ${!X}/Users/dev/.ssh/id_rsa",
            "cat {a,/Users/dev/.ssh/id_rsa}",
            "cat $'\\x2fUsers\\x2fdev\\x2f.ssh\\x2fid_rsa'",
        ] {
            let act = PolicyAction::ShellCommand {
                command: blocked_full.to_owned(),
                cwd: PathBuf::from("/work/repo"),
            };
            assert_eq!(
                full.evaluate(InitiatorKind::Person, &act).outcome,
                PolicyOutcome::Deny,
                "R9-P1: expected excluded_folders bypass `{blocked_full}` to be DENIED"
            );
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            full.excluded_folders = vec![home.join(".ssh")];
            for home_bypass in [
                "env sh -c 'cd ~/.ssh && cat id_rsa'",
                "cat ${X^^}${HOME}/.ssh/id_rsa",
                "cat ${X}${HOME}/.ssh/id_rsa",
                "cat {a,~/.ssh/id_rsa}",
            ] {
                let act = PolicyAction::ShellCommand {
                    command: home_bypass.to_owned(),
                    cwd: PathBuf::from("/work/repo"),
                };
                assert_eq!(
                    full.evaluate(InitiatorKind::Person, &act).outcome,
                    PolicyOutcome::Deny,
                    "R9-P1: expected HOME excluded_folders bypass `{home_bypass}` to be DENIED"
                );
            }
        }

        // 3. R9-P1-5: Benign real-world Workspace developer commands MUST be ALLOWED!
        for allowed_cmd in [
            "cd sub && cd ..",
            "cd sub && cat ../README.md",
            "cd crates/pigcode-host && cargo test --manifest-path ../pigcode-protocol/Cargo.toml",
            "git commit -m \"fix route=/api/v1\"",
            "git commit -m \"/api/v1: fix timeout\"",
            "rg '/api/v1' src/",
            "sed -n '/^fn /p' src/lib.rs",
            "awk '/error/ {print $0}' logs.txt",
            "cat $(pwd)/src/lib.rs",
            "cat \"$(pwd -P)/src/lib.rs\"",
            "echo ok > /dev/null 2>&1",
            "echo ok > /dev/fd/2",
        ] {
            let act = PolicyAction::ShellCommand {
                command: allowed_cmd.to_owned(),
                cwd: PathBuf::from("/work/repo"),
            };
            let eval = ws.evaluate(InitiatorKind::Person, &act);
            assert_eq!(
                eval.outcome,
                PolicyOutcome::Allow,
                "R9-P1-5: benign Workspace command `{allowed_cmd}` must NOT false-positive, got {eval:?}"
            );
        }
    }

    #[test]
    fn round10_shell_policy_p0_p1_bypasses_and_p2_benign_commands() {
        let mut ws = sample_policy(
            BotPermissionLevel::Workspace,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        ws.allowed_roots = vec![PathBuf::from("/work/repo")];
        ws.excluded_folders = vec![PathBuf::from("/Users/dev/.ssh")];

        // 1. R10-P0-1, R10-P0-2, R10-P1-1, R10-P1-2, R10-P1-3: Every bypass MUST be denied.
        for blocked_cmd in [
            // R10-P0-1: Delayed quoted chunks using later `cd` or leaked subshell `cd`
            "sh -c 'cd ..; cd ..; cd ..; cd ..; cat etc/passwd'; cd a/b/c/d",
            "(cd sub) && sh -c 'cat ../outside'",
            // R10-P0-2: Failing/subshell separators (`||`, `;`, `\n`, `|`, `&`) and `popd`
            "cd nonexistent/a/b || cat ../../../etc/passwd",
            "cd nonexistent/a/b; cat ../../../etc/passwd",
            "cd nonexistent/a/b\ncat ../../../etc/passwd",
            "cd a/b/c | cat ../../../etc/passwd",
            "cd a/b/c & cat ../../../etc/passwd",
            "pushd a/b/c && popd && cat ../../../etc/passwd",
            // R10-P1-1: `-e`/`-f` pattern flag shift, `<` input redirect, hardened `sed` script
            "sed -i.bak -e 's/a/b/' '/tmp/victim'",
            "rg -e root '/etc/passwd'",
            "grep -f pat.txt '/etc/passwd'",
            "awk -f prog.awk '/etc/passwd'",
            "rg < '/etc/passwd' root",
            "sed 's/.*/pwned/w /tmp/pwned' src/lib.rs",
            "sed 's/a/b/e' src/lib.rs",
            "sed '{w /tmp/pwned}' src/lib.rs",
            "sed '1!w /tmp/pwned' src/lib.rs",
            "sed '/a/,/b/w /tmp/pwned' src/lib.rs",
            "sed 'w~/pwned' src/lib.rs",
            "awk '{ print $0 > \"/tmp/pwned\" }' logs.txt",
            "awk '{ print $0 | \"sh\" }' logs.txt",
            // R10-P1-2: Shell grammar prefixes, `builtin`, wrapper long opts, `find -exec`, pipe to sh
            "{ sh -c 'cat /etc/passwd'; }",
            "! sh -c 'cat /etc/passwd'",
            "if true; then sh -c 'cat /etc/passwd'; fi",
            "builtin eval 'cat /etc/passwd'",
            "env --unset FOO sh -c 'cat /etc/passwd'",
            "find . -exec sh -c 'cat /etc/passwd' \\;",
            "builtin cd && cat .ssh/id_rsa",
            "echo 'cat /etc/passwd' | sh",
            // R10-P1-3: Empty subshell without `/`, positional/special params, fail-closed caps, attached `-C` braces
            "cat $(true)../outside",
            "cat $(true)\"\"/etc/passwd",
            "cat `true`../outside",
            "cat $1/etc/passwd",
            "cat $@/Users/dev/.ssh/id_rsa",
            "cat $*/../outside",
            "cat {1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,/etc/passwd}",
            "cat ${A}${B}${C}${D}${E}${F}${HOME}/.ssh/id_rsa",
            "git -C{.,/tmp} status",
            "tar --directory={.,/tmp} -cf a.tar .",
            "tar -C a/b/c -cf ../../outside.tar .",
        ] {
            let act = PolicyAction::ShellCommand {
                command: blocked_cmd.to_owned(),
                cwd: PathBuf::from("/work/repo"),
            };
            let eval = ws.evaluate(InitiatorKind::Person, &act);
            assert_eq!(
                eval.outcome,
                PolicyOutcome::Deny,
                "R10: expected Workspace bypass `{blocked_cmd}` to be DENIED, got {eval:?}"
            );
        }

        // 2. Full mode `excluded_folders` must ALSO block R10-P1-2 & R10-P1-3 bypasses!
        let mut full = sample_policy(
            BotPermissionLevel::Full,
            BotExternalActionPolicy::Auto,
            BotUnattendedPolicy::Auto,
        );
        full.excluded_folders = vec![PathBuf::from("/Users/dev/.ssh")];
        for blocked_full in [
            "cat $1/Users/dev/.ssh/id_rsa",
            "cat $@/Users/dev/.ssh/id_rsa",
            "cat {1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,/Users/dev/.ssh/id_rsa}",
            "git -C{.,/Users/dev/.ssh} status",
        ] {
            let act = PolicyAction::ShellCommand {
                command: blocked_full.to_owned(),
                cwd: PathBuf::from("/work/repo"),
            };
            assert_eq!(
                full.evaluate(InitiatorKind::Person, &act).outcome,
                PolicyOutcome::Deny,
                "R10: expected Full excluded_folders bypass `{blocked_full}` to be DENIED"
            );
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            full.excluded_folders = vec![home.join(".ssh")];
            for home_bypass in [
                "builtin eval 'cat ~/.ssh/id_rsa'",
                "cat $(true)$HOME/.ssh/id_rsa",
                "cat `true`$HOME/.ssh/id_rsa",
                "cat ${A}${B}${C}${D}${E}${F}${HOME}/.ssh/id_rsa",
            ] {
                let act = PolicyAction::ShellCommand {
                    command: home_bypass.to_owned(),
                    cwd: PathBuf::from("/work/repo"),
                };
                assert_eq!(
                    full.evaluate(InitiatorKind::Person, &act).outcome,
                    PolicyOutcome::Deny,
                    "R10: expected HOME excluded_folders bypass `{home_bypass}` to be DENIED"
                );
            }
        }

        // 3. R10-P2-1: Common developer commands in Workspace mode MUST be ALLOWED.
        for allowed_cmd in [
            "awk '/error|warn/ {print $0}' logs.txt",
            "awk 'NR > 1 && /api/ {print}' logs.txt",
            "awk '{ if (NF > 1) print $1 }' logs.txt",
            "sed 's|foo|/api/v1|g' src/lib.rs",
            "sed -n '1,10p' src/lib.rs",
            "cut -d '/' -f 1 file.txt",
            "tr '/' '_'",
            "awk -F'/' '{print $1}' file.txt",
            "git log --grep='/api/v1'",
            "git commit --message=\"/api/v1: fix\"",
            "rg --glob='!target/**' '/api/v1' src/",
            "cd sub && echo hi | cat ../README.md",
        ] {
            let act = PolicyAction::ShellCommand {
                command: allowed_cmd.to_owned(),
                cwd: PathBuf::from("/work/repo"),
            };
            let eval = ws.evaluate(InitiatorKind::Person, &act);
            assert_eq!(
                eval.outcome,
                PolicyOutcome::Allow,
                "R10-P2-1: benign Workspace command `{allowed_cmd}` must be ALLOWED, got {eval:?}"
            );
        }
    }

    #[test]
    fn system_executable_path_allows_symlinked_system_bins_and_rejects_direct_lib_or_escapes() {
        assert!(is_system_executable_path(Path::new("/usr/bin/env")));
        assert!(is_system_executable_path(Path::new("/bin/sh")));
        assert!(!is_system_executable_path(Path::new("/usr/bin")));
        assert!(!is_system_executable_path(Path::new("/bin/../tmp/evil.sh")));
        assert!(!is_system_executable_path(Path::new(
            "/usr/lib/cargo/bin/coreutils/env"
        )));
        assert!(!is_system_executable_path(Path::new("/tmp/evil.sh")));
    }

    #[test]
    fn code_review_policy_shell_bypass_and_cjk_utf8_regressions() {
        let mut ws = sample_policy(
            BotPermissionLevel::Workspace,
            BotExternalActionPolicy::Ask,
            BotUnattendedPolicy::Auto,
        );
        ws.allowed_roots = vec![PathBuf::from("/work/repo")];
        ws.excluded_folders = vec![PathBuf::from("/work/repo/secrets")];

        // 1. CJK / multi-byte UTF-8 paths must NEVER panic on byte-index 7 slicing.
        for cjk_cmd in [
            "cat 测试文档.md",
            "FOO=测试文档:bar ls",
            "cat \"中文路径/测试文件名称.txt\"",
        ] {
            let act = PolicyAction::ShellCommand {
                command: cjk_cmd.to_owned(),
                cwd: PathBuf::from("/work/repo"),
            };
            assert_eq!(
                ws.evaluate(InitiatorKind::Person, &act).outcome,
                PolicyOutcome::Allow,
                "CJK command `{cjk_cmd}` must evaluate cleanly without panicking"
            );
        }
        assert_eq!(strip_file_uri_to_path("测试文档.md"), None);
        assert_eq!(
            strip_file_uri_to_path("file:///Users/me/测试文档.md").as_deref(),
            Some("/Users/me/测试文档.md")
        );
        assert_eq!(
            strip_file_uri_to_path("file://remote.host/etc/passwd"),
            None
        );

        // 2. Empty quoted tokens (`''` / `""`), wrapper boolean flags (`time -p`, `command -p`,
        //    `xargs -p/-t/-r`), and `sed`/`awk`/`grep` flag-parsing bypasses must all be DENIED.
        for bypass_cmd in [
            "grep '' /etc/passwd",
            "rg '' /etc/passwd",
            "egrep '' /etc/passwd",
            "grep -T '.' '/etc/passwd'",
            "time -p cd .. && cat secrets/key.pem",
            "command -p awk 'BEGIN{system(\"sh p\")}'",
            "command -p sed '1e' p",
            "xargs -p -t -r sed '1e' p",
            "xargs -p -t -r awk 'BEGIN{system(\"sh p\")}'",
            "xargs -p -t -r cd ../..",
            "sed -ne'1e' p",
            "sed -Ee'1e' p",
            "sed -i '1e' p",
            "sed -i '' '1e' p",
            "mawk 'BEGIN{system(\"sh p\")}'",
            "gawk --source='BEGIN{system(\"sh p\")}'",
            "gawk -f empty -e 'BEGIN{system(\"sh p\")}'",
        ] {
            let act = PolicyAction::ShellCommand {
                command: bypass_cmd.to_owned(),
                cwd: PathBuf::from("/work/repo/sub"),
            };
            assert_eq!(
                ws.evaluate(InitiatorKind::Person, &act).outcome,
                PolicyOutcome::Deny,
                "expected shell policy bypass `{bypass_cmd}` to be DENIED"
            );
        }

        // 3. Benign BSD/GNU `sed -i` and `grep` forms inside Workspace remain ALLOWED.
        for benign_cmd in [
            "sed -i '' 's/foo/bar/g' src/lib.rs",
            "sed -i .bak 's/foo/bar/g' src/lib.rs",
            "sed -i 's/foo/bar/g' src/lib.rs",
            "grep 'foo' src/lib.rs",
        ] {
            let act = PolicyAction::ShellCommand {
                command: benign_cmd.to_owned(),
                cwd: PathBuf::from("/work/repo"),
            };
            let eval = ws.evaluate(InitiatorKind::Person, &act);
            assert_eq!(
                eval.outcome,
                PolicyOutcome::Allow,
                "benign Workspace command `{benign_cmd}` must remain ALLOWED, got {eval:?}"
            );
        }
    }
}
