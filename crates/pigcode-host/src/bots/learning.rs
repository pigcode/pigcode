//! Host-side Auto-Learning, Memory Review, Re-add Guard, and Skill Distillation (`bots/learning.rs`).
//!
//! Aligns with OpenBot's `memory-review.ts` & `skill-learning.ts`:
//! - Incremental per-thread review cursors (`bot_learning_cursors`) so repeated reviews scan only
//!   new events.
//! - Normalized SHA-256 Re-add Guard (`bot_forgotten_memory_hashes`) preventing rejected or
//!   explicitly forgotten memories from ever resurfacing.
//! - Secret-safe extraction of durable user preferences/directives and multi-step repeatable
//!   procedures into structured [`BotLearningProposal`] rows (`Memory*` / `SkillCreate` /
//!   `SkillUpdate`).
//! - Atomic on-disk application into `MEMORY.md`, `memory/<topic>.md`, or
//!   `<bot_home>/skills/<slug>/SKILL.md` (enforcing [`super::home::revision_keeps_skill`]).

use std::collections::HashSet;
use std::io;

use pigcode_protocol::{
    BotLearningClearGuardsParams, BotLearningClearGuardsResult, BotLearningDecideParams,
    BotLearningDecideResult, BotLearningId, BotLearningKind, BotLearningListParams,
    BotLearningListResult, BotLearningProposal, BotLearningReviewParams, BotLearningReviewResult,
    BotLearningStatus, BotMemoryMode, BotSkillDeleteParams, BotSkillDeleteResult,
    BotSkillListParams, BotSkillListResult, HostEvent, ThreadEventPayload, ThreadId,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::storage::{NewBotAuditEvent, bot_learning::NewBotLearningProposal, now_utc_iso8601};

use super::BotError;
use super::home::{
    BotHome, MAX_MEMORY_BYTES, MAX_MEMORY_LINES, slugify_bot_name, validate_topic_slug,
};
use super::service::BotService;

const MAX_REVIEW_EVENTS_PER_THREAD: u32 = 200;
const MAX_FACT_CHARS: usize = 320;
const MAX_PROPOSALS_PER_REVIEW: usize = 12;

/// Computes the canonical SHA-256 fingerprint for a memory fact (used by the Re-add Guard and
/// pending proposal deduplication).
#[must_use]
pub fn normalize_memory_fingerprint(fact: &str) -> String {
    let trimmed = fact
        .trim()
        .trim_start_matches(['-', '*', '•', '·', ' '])
        .trim_end_matches(['.', '。', '!', '！', ';', '；', ' ']);
    let normalized = trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let digest = Sha256::digest(format!("mem:{normalized}").as_bytes());
    hex::encode(digest)
}

/// Computes a deterministic SHA-256 fingerprint for a skill draft proposal over the full
/// whitespace-normalized body (so CJK text and edits past word 48 never falsely collide).
#[must_use]
pub fn normalize_skill_fingerprint(slug: &str, instructions: &str) -> String {
    let norm_body: String = instructions
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let digest = Sha256::digest(format!("skill:{}:{norm_body}", slug.to_lowercase()).as_bytes());
    hex::encode(digest)
}

/// Returns `true` when `raw` looks like an API key, bearer token, JWT, webhook credential URL, or
/// private key block that MUST never be distilled into persistent memory or a `SKILL.md` file.
#[must_use]
pub fn contains_likely_secret(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    raw.contains("-----BEGIN ")
        || raw.contains("sk-")
        || raw.contains("sk_live_")
        || raw.contains("ghp_")
        || raw.contains("gho_")
        || raw.contains("ghs_")
        || raw.contains("ghr_")
        || raw.contains("github_pat_")
        || raw.contains("AKIA")
        || raw.contains("AIza")
        || raw.contains("xoxb-")
        || raw.contains("xoxp-")
        || raw.contains("xapp-")
        || lower.contains("bearer ")
        || lower.contains("api_key=")
        || lower.contains("apikey=")
        || lower.contains("secret_key=")
        || lower.contains("password=")
        || lower.contains("access_token=")
        || lower.contains("token=")
        || super::policy::redact_inline_secrets(raw) != raw
        || crate::storage::redact_urls_in_text(raw, false) != raw
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in raw.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Returns `true` when `line` explicitly instructs the Bot NOT to memorize / save the statement
/// (e.g., `"别记住这条"`, `"不要记住"`, `"don't remember this"`). Checked BEFORE positive memory
/// intent so `"别记住"` can NEVER match `"记住"`.
fn has_negated_memory_intent(line: &str, lower: &str) -> bool {
    const ZH_NEGATED_MEMORY: &[&str] = &[
        "别记住",
        "不要记住",
        "不用记住",
        "不需要记住",
        "无需记住",
        "不必记住",
        "勿记住",
        "别记下",
        "不要记下",
        "不用记下",
        "别记进",
        "不要记进",
        "别记入",
        "不要记入",
        "不记入",
        "不用记入",
        "别写入记忆",
        "不要写入记忆",
        "别写进记忆",
        "不要写进记忆",
        "别存入记忆",
        "不要存入记忆",
        "别加入记忆",
        "不要加入记忆",
        "别保存到记忆",
        "不要保存到记忆",
        "别保存为记忆",
        "不要保存为记忆",
        "别保存这条记忆",
        "不要保存这条记忆",
        "别当成记忆",
        "不要当成记忆",
        "别作为记忆",
        "不要作为记忆",
        "别作为长期记忆",
        "不要作为长期记忆",
        "别长期记住",
        "不要长期记住",
        "别记这个",
        "不要记这个",
        "别记这条",
        "不要记这条",
        "别记这句",
        "不要记这句",
    ];
    const EN_NEGATED_MEMORY: &[&str] = &[
        "don't remember",
        "do not remember",
        "never remember",
        "no need to remember",
        "don't save to memory",
        "do not save to memory",
        "don't save this to memory",
        "do not save this to memory",
        "don't store in memory",
        "do not store in memory",
        "don't store this in memory",
        "do not store this in memory",
        "don't add to memory",
        "do not add to memory",
        "not for memory",
        "skip memory",
        "forget this",
    ];
    ZH_NEGATED_MEMORY.iter().any(|k| line.contains(k))
        || EN_NEGATED_MEMORY.iter().any(|k| lower.contains(k))
}

/// Returns `true` when `line` expresses an explicit single-turn / temporary scope constraint
/// (e.g., `"这次"`, `"本轮"`, `"临时"`, `"for this turn"`, `"one-off"`).
///
/// Bare output-format or tool-usage directives (`只输出`, `不要调用工具`, `only output`) are
/// intentionally NOT listed here: when paired with a durable scope cue (`"以后每次导出都只输出 JSON"`),
/// they express a long-term preference and MUST enter memory review; when used without any durable
/// scope cue (`"只输出 JSON"`), `has_explicit_durable_memory_intent` already rejects them.
fn has_ephemeral_turn_scope(line: &str, lower: &str) -> bool {
    const ZH_EPHEMERAL: &[&str] = &[
        "这次",
        "本次",
        "这轮",
        "本轮",
        "这一轮",
        "当前这轮",
        "当前轮",
        "这条消息",
        "仅限本次",
        "仅此次",
        "仅这一次",
        "临时",
        "暂时",
        "先别",
        "先不要",
        "测试回执",
    ];
    const EN_EPHEMERAL: &[&str] = &[
        "this time",
        "for this turn",
        "this turn",
        "this message",
        "for now",
        "temporarily",
        "temporary",
        "one-off",
        "one off",
        "just this once",
        "only this once",
    ];
    ZH_EPHEMERAL.iter().any(|k| line.contains(k)) || EN_EPHEMERAL.iter().any(|k| lower.contains(k))
}

/// Returns `true` when `line` contains an explicit long-term / recurring intent cue rather than
/// an ordinary single-turn instruction (`不要`, `优先`, `默认`, `务必` alone are NOT sufficient).
fn has_explicit_durable_memory_intent(line: &str, lower: &str) -> (bool, bool) {
    let explicit_save = line.contains("记住")
        || lower.starts_with("remember ")
        || lower.starts_with("remember:")
        || lower.starts_with("remember,")
        || lower.contains("please remember")
        || lower.contains("remember to ")
        || lower.contains("remember that ");
    let explicit_recurring = line.contains("以后")
        || line.contains("今后")
        || line.contains("往后")
        || line.contains("每次")
        || line.contains("总是")
        || line.contains("一直")
        || line.contains("长期")
        || line.contains("始终")
        || line.contains("从现在开始")
        || line.contains("后续都")
        || line.contains("之后都")
        || line.contains("默认都")
        || lower.contains("always ")
        || lower.contains("from now on")
        || lower.contains("in the future")
        || lower.contains("in future")
        || lower.contains("every time")
        || lower.contains("going forward")
        || lower.contains("as a rule");
    (explicit_save, explicit_save || explicit_recurring)
}

/// Extracts durable preference / directive statements from a user message.
fn extract_memory_candidates_from_user_text(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.len() < 6 || trimmed.starts_with("> ") || contains_likely_secret(trimmed) {
            continue;
        }
        let lower = trimmed
            .to_ascii_lowercase()
            .replace(['\u{2018}', '\u{2019}'], "'");
        // Explicit memory negation ALWAYS wins over positive memory / recurring cues.
        if has_negated_memory_intent(trimmed, &lower) {
            continue;
        }
        let (explicit_save, has_durable_intent) =
            has_explicit_durable_memory_intent(trimmed, &lower);
        if !has_durable_intent {
            continue;
        }
        // Single-turn / temporary scope constraints never belong in long-term MEMORY.md unless
        // the user explicitly wrote a save command like `"请记住：..."` / `"remember: ..."`.
        if !explicit_save && has_ephemeral_turn_scope(trimmed, &lower) {
            continue;
        }
        let cleaned = trimmed
            .trim_start_matches("记住：")
            .trim_start_matches("记住:")
            .trim_start_matches("请记住：")
            .trim_start_matches("请记住:")
            .trim_start_matches("记住")
            .trim_start_matches("请记住")
            .trim_start_matches([':', '：', ',', '，', ' '])
            .trim();
        if cleaned.chars().count() >= 4 {
            out.push(truncate_chars(cleaned, MAX_FACT_CHARS));
        }
    }
    out
}

struct CompletedTurnDigest {
    thread_id: ThreadId,
    end_seq: u64,
    user_goal: String,
    successful_steps: Vec<String>,
}

fn extract_completed_skill_digests(
    thread_id: &ThreadId,
    events: &[pigcode_protocol::ThreadEvent],
) -> (
    Vec<CompletedTurnDigest>,
    Option<(u64, Option<pigcode_protocol::RunId>)>,
) {
    let mut digests = Vec::new();
    let mut current_goal: Option<String> = None;
    let mut current_start_seq: Option<u64> = None;
    let mut current_run_id: Option<pigcode_protocol::RunId> = None;
    let mut current_steps: Vec<String> = Vec::new();

    for ev in events {
        match &ev.payload {
            ThreadEventPayload::MessageUser { text, .. } => {
                // Only emit completed skill digests on explicit `RunCompleted`, never mid-turn.
                current_goal = None;
                current_start_seq = None;
                current_run_id = None;
                current_steps.clear();
                let cleaned = text.lines().next().unwrap_or("").trim();
                if !cleaned.is_empty()
                    && !cleaned.starts_with("<external_connector")
                    && !cleaned.starts_with("<channel_context")
                    && !contains_likely_secret(text)
                {
                    current_goal = Some(truncate_chars(cleaned, 120));
                    current_start_seq = Some(ev.seq);
                    current_run_id = ev.run_id.clone();
                }
            }
            ThreadEventPayload::ToolCompleted {
                tool_name,
                is_error,
                ..
            } if !*is_error => {
                // Never copy raw untrusted `ToolCompleted.output` text verbatim into distilled
                // executable `SKILL.md` instructions (prevents indirect prompt injection).
                let safe_name = tool_name.trim().replace(['\r', '\n', '`'], "");
                if !safe_name.is_empty() {
                    let note = format!("`{safe_name}`");
                    if !current_steps.contains(&note) {
                        current_steps.push(note);
                    }
                }
            }
            ThreadEventPayload::RunCompleted { .. } => {
                if let Some(goal) = current_goal.take()
                    && current_steps.len() >= 2
                {
                    digests.push(CompletedTurnDigest {
                        thread_id: thread_id.clone(),
                        end_seq: ev.seq,
                        user_goal: goal,
                        successful_steps: std::mem::take(&mut current_steps),
                    });
                } else {
                    current_steps.clear();
                }
                current_start_seq = None;
                current_run_id = None;
            }
            ThreadEventPayload::RunFailed { .. } | ThreadEventPayload::RunInterrupted { .. } => {
                current_goal = None;
                current_start_seq = None;
                current_run_id = None;
                current_steps.clear();
            }
            _ => {}
        }
    }
    let open_turn = current_goal
        .is_some()
        .then_some(current_start_seq)
        .flatten()
        .map(|seq| (seq, current_run_id));
    (digests, open_turn)
}

fn render_distilled_skill_body(goal: &str, steps: &[String]) -> (String, String, String, String) {
    let raw_slug = slugify_bot_name(goal);
    let slug = if matches!(raw_slug.as_str(), "archive" | "journal") {
        format!("skill-{raw_slug}")
    } else {
        raw_slug
    };
    let name = truncate_chars(goal, 48);
    let description = format!(
        "当需要执行「{}」类任务时，按已验证步骤稳定完成并验收。",
        truncate_chars(goal, 64)
    );
    let mut body = String::from("## 适用场景\n\n");
    body.push_str(&format!("- {description}\n\n"));
    body.push_str("## 执行步骤\n\n");
    for (idx, step) in steps.iter().take(8).enumerate() {
        body.push_str(&format!("{}. 执行 {step} 并核查输出无报错。\n", idx + 1));
    }
    body.push_str("\n## 验收标准\n\n- 确认全部命令与工具步骤均成功退出且无未处理告警。\n");
    (slug, name, description, body)
}

fn topic_from_target_doc(target_doc: &str) -> Result<Option<String>, BotError> {
    if target_doc == "MEMORY.md" {
        return Ok(None);
    }
    if let Some(rest) = target_doc.strip_prefix("memory/")
        && let Some(slug) = rest.strip_suffix(".md")
    {
        return Ok(Some(validate_topic_slug(slug)?));
    }
    Err(BotError::InvalidInput(format!(
        "unsupported memory target_doc: {target_doc}"
    )))
}

fn apply_memory_proposal_blocking(
    home: &BotHome,
    kind: BotLearningKind,
    target_doc: &str,
    proposed_text: &str,
    old_text: Option<&str>,
) -> Result<String, BotError> {
    let topic = topic_from_target_doc(target_doc)?;
    let (existing, _) = home.read_memory(topic.as_deref())?;
    let bullet = format!(
        "- {}",
        proposed_text.trim().trim_start_matches(['-', '*', ' '])
    );
    let proposed_fp = normalize_memory_fingerprint(proposed_text);

    let next_content = match kind {
        BotLearningKind::MemoryAdd => {
            // Crash-retry idempotency: if a previous approval wrote this fact to disk before the
            // Host crashed or failed to commit SQLite, do NOT append a duplicate bullet.
            if !proposed_fp.is_empty()
                && existing
                    .lines()
                    .any(|line| normalize_memory_fingerprint(line) == proposed_fp)
            {
                return Ok(target_doc.to_owned());
            }
            let trimmed = existing.trim_end();
            if trimmed.is_empty() {
                format!("{bullet}\n")
            } else {
                format!("{trimmed}\n{bullet}\n")
            }
        }
        BotLearningKind::MemoryReplace => {
            let needle = old_text
                .map(|s| s.trim().trim_start_matches(['-', '*', ' ']))
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    BotError::InvalidInput("oldText is required for memory-replace".into())
                })?;
            let needle_fp = normalize_memory_fingerprint(needle);
            let mut replaced = false;
            let mut lines: Vec<String> = Vec::new();
            for line in existing.lines() {
                let norm = line.trim().trim_start_matches(['-', '*', ' ']);
                let line_matches = norm.eq_ignore_ascii_case(needle)
                    || (!needle_fp.is_empty() && normalize_memory_fingerprint(line) == needle_fp);
                if !replaced && line_matches {
                    lines.push(bullet.clone());
                    replaced = true;
                } else {
                    lines.push(line.to_owned());
                }
            }
            if !replaced {
                // Crash-retry idempotency: if `old_text` is already gone and `proposed_text` is
                // already present on disk, treat as already applied without duplicating.
                if !proposed_fp.is_empty()
                    && existing
                        .lines()
                        .any(|line| normalize_memory_fingerprint(line) == proposed_fp)
                {
                    return Ok(target_doc.to_owned());
                }
                return Err(BotError::Conflict(
                    "目标记忆原文已变更，该替换提案已过期（stale），请拒绝或重新提炼".into(),
                ));
            }
            format!("{}\n", lines.join("\n").trim_end())
        }
        BotLearningKind::MemoryRemove => {
            let needle = proposed_text.trim().trim_start_matches(['-', '*', ' ']);
            let lines: Vec<&str> = existing
                .lines()
                .filter(|line| {
                    let norm = line.trim().trim_start_matches(['-', '*', ' ']);
                    let matches_exact = norm.eq_ignore_ascii_case(needle);
                    let matches_fp = !proposed_fp.is_empty()
                        && normalize_memory_fingerprint(line) == proposed_fp;
                    !(matches_exact || matches_fp)
                })
                .collect();
            let joined = lines.join("\n").trim_end().to_owned();
            let rendered = if joined.is_empty() {
                String::new()
            } else {
                format!("{joined}\n")
            };
            if rendered == existing {
                return Ok(target_doc.to_owned());
            }
            rendered
        }
        BotLearningKind::SkillCreate | BotLearningKind::SkillUpdate => {
            return Err(BotError::InvalidInput(
                "skill proposal cannot be applied via memory path".into(),
            ));
        }
    };

    if topic.is_none()
        && (next_content.len() > MAX_MEMORY_BYTES
            || next_content.lines().count() > MAX_MEMORY_LINES)
    {
        return Err(BotError::InvalidInput(format!(
            "applying proposal would exceed MEMORY.md limits ({MAX_MEMORY_LINES} lines / {MAX_MEMORY_BYTES} bytes)"
        )));
    }

    home.write_memory(topic.as_deref(), &next_content)?;
    match kind {
        BotLearningKind::MemoryReplace => {
            if let Some(superseded) = old_text.map(str::trim).filter(|s| !s.is_empty())
                && let Err(err) = home.append_memory_archive("replaced", target_doc, superseded)
            {
                tracing::warn!(%err, target_doc, "failed to append superseded memory to archive.md");
            }
        }
        BotLearningKind::MemoryRemove => {
            if let Err(err) = home.append_memory_archive("removed", target_doc, proposed_text) {
                tracing::warn!(%err, target_doc, "failed to append removed memory to archive.md");
            }
        }
        _ => {}
    }
    if let Err(err) = home.append_journal_entry(
        0,
        "learning",
        Some(target_doc),
        &truncate_chars(proposed_text, 120),
    ) {
        tracing::warn!(%err, target_doc, "failed to append learning journal entry");
    }
    Ok(target_doc.to_owned())
}

impl BotService {
    /// Lists learning proposals, forgotten Re-add Guard count, and last review timestamp.
    pub async fn list_bot_learnings(
        &self,
        params: BotLearningListParams,
    ) -> Result<BotLearningListResult, BotError> {
        let Some(_bot) = self.storage().get_bot(&params.bot_id).await? else {
            return Err(BotError::NotFound(format!(
                "bot `{}` not found",
                params.bot_id.0
            )));
        };
        let (proposals, forgotten_count, last_reviewed_at) = self
            .storage()
            .list_bot_learning_proposals(self.host_id(), params.bot_id, params.include_decided)
            .await?;
        Ok(BotLearningListResult {
            proposals,
            forgotten_count,
            last_reviewed_at,
        })
    }

    /// Scans unreviewed events across a Bot's threads (using per-thread cursors), extracts
    /// candidate memories and repeatable `SKILL.md` drafts while enforcing the Re-add Guard,
    /// and emits [`HostEvent::BotLearningChanged`] for each new proposal.
    pub async fn review_bot_learnings(
        &self,
        params: BotLearningReviewParams,
    ) -> Result<BotLearningReviewResult, BotError> {
        let review_lock = self.learning_review_lock(&params.bot_id);
        let _review_guard = review_lock.lock().await;
        self.review_bot_learnings_internal(
            params,
            pigcode_protocol::InitiatorKind::Person,
            "manual learning review",
        )
        .await
    }

    /// Background post-turn auto-learning hook invoked when a Bot run completes cleanly.
    ///
    /// Runs deterministically with zero LLM tokens, skips silently under `ESTOP`, paused/archived
    /// Bots, `BotMemoryMode::Off`, or when another review for this Bot is already in progress.
    pub(super) async fn trigger_auto_learning_review_best_effort(
        &self,
        bot_id: &pigcode_protocol::BotId,
    ) {
        if self.estop_status().engaged {
            return;
        }
        let Ok(Some(bot)) = self.storage().get_bot(bot_id).await else {
            return;
        };
        if bot.archived_at.is_some() || bot.paused || bot.memory_mode == BotMemoryMode::Off {
            return;
        }
        let review_lock = self.learning_review_lock(bot_id);
        let Ok(_review_guard) = review_lock.try_lock() else {
            return;
        };
        if let Err(err) = self
            .review_bot_learnings_internal(
                BotLearningReviewParams {
                    bot_id: bot_id.clone(),
                    include_skills: true,
                },
                pigcode_protocol::InitiatorKind::System,
                "auto post-turn learning review",
            )
            .await
        {
            tracing::debug!(
                bot_id = %bot_id.0,
                %err,
                "background auto-learning review skipped or failed"
            );
        }
    }

    async fn review_bot_learnings_internal(
        &self,
        params: BotLearningReviewParams,
        initiator_kind: pigcode_protocol::InitiatorKind,
        audit_reason: &str,
    ) -> Result<BotLearningReviewResult, BotError> {
        let estop = self.estop_status();
        if estop.engaged {
            return Err(BotError::EstopEngaged(estop.reason));
        }
        let Some(bot) = self.storage().get_bot(&params.bot_id).await? else {
            return Err(BotError::NotFound(format!(
                "bot `{}` not found",
                params.bot_id.0
            )));
        };
        if bot.archived_at.is_some() {
            return Err(BotError::Conflict(format!(
                "bot `{}` is archived",
                bot.id.0
            )));
        }

        let profile_dir = self.profile_dir().to_path_buf();
        let bot_id_for_io = bot.id.clone();
        let slug_for_io = bot.slug.clone();
        let (existing_mem_hashes, existing_skill_slugs) = tokio::task::spawn_blocking(move || {
            let home = BotHome::open_verified(&profile_dir, &bot_id_for_io, &slug_for_io)?;
            let (mem, _) = home.read_memory(None)?;
            let mem_hashes: HashSet<String> = mem
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(normalize_memory_fingerprint)
                .collect();
            let skill_slugs: HashSet<String> = home
                .list_bot_skills()
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.slug)
                .collect();
            Ok::<_, BotError>((mem_hashes, skill_slugs))
        })
        .await
        .map_err(|err| BotError::Io {
            path: self.profile_dir().to_path_buf(),
            source: io::Error::other(err),
        })??;

        let mut thread_ids: Vec<ThreadId> = Vec::new();
        if let Some(home_tid) = bot.home_thread_id.clone() {
            thread_ids.push(home_tid);
        }
        let side_tasks = self.storage().list_bot_tasks(&bot.id, false).await?;
        for tk in side_tasks {
            if matches!(
                tk.thread_kind,
                pigcode_protocol::BotThreadKind::BotRoutine
                    | pigcode_protocol::BotThreadKind::BotChannel
            ) {
                continue;
            }
            if !thread_ids.contains(&tk.thread_id) {
                thread_ids.push(tk.thread_id);
            }
        }

        let reviewed_at = now_utc_iso8601();
        let mut scanned_events: u32 = 0;
        let mut skipped_by_readd_guard: u32 = 0;
        let mut created_proposals: Vec<BotLearningProposal> = Vec::new();
        let mut budget_reached = false;

        for tid in thread_ids {
            if budget_reached || created_proposals.len() >= MAX_PROPOSALS_PER_REVIEW {
                break;
            }
            let cursor_seq = self
                .storage()
                .get_bot_learning_cursor(bot.id.clone(), tid.clone())
                .await?;
            let page = self
                .storage()
                .catch_up_events(tid.clone(), cursor_seq, Some(MAX_REVIEW_EVENTS_PER_THREAD))
                .await?;
            if page.events.is_empty() {
                continue;
            }

            // Provenance quarantine: filter out events produced by non-`Person` runs (`Channel`,
            // `Routine`, `Handoff`, `System`) so untrusted external inputs can never distill
            // memory or executable `SKILL.md` proposals.
            let mut run_is_person_cache: std::collections::HashMap<pigcode_protocol::RunId, bool> =
                std::collections::HashMap::new();
            let mut person_events: Vec<pigcode_protocol::ThreadEvent> =
                Vec::with_capacity(page.events.len());
            for ev in &page.events {
                let is_person = if let Some(ref rid) = ev.run_id {
                    if let Some(&cached) = run_is_person_cache.get(rid) {
                        cached
                    } else {
                        let allowed = match self.storage().get_run_initiator(rid).await {
                            Ok(Some(meta)) => {
                                meta.initiator_kind == pigcode_protocol::InitiatorKind::Person
                            }
                            Ok(None) => true,
                            Err(_) => false,
                        };
                        run_is_person_cache.insert(rid.clone(), allowed);
                        allowed
                    }
                } else {
                    true
                };
                if is_person {
                    person_events.push(ev.clone());
                }
            }

            let mut digests_by_end_seq: std::collections::HashMap<u64, Vec<CompletedTurnDigest>> =
                std::collections::HashMap::new();
            let mut open_turn_hold_seq: Option<u64> = None;
            if params.include_skills {
                let (digests, open_turn) = extract_completed_skill_digests(&tid, &person_events);
                for digest in digests {
                    digests_by_end_seq
                        .entry(digest.end_seq)
                        .or_default()
                        .push(digest);
                }
                if let Some((open_seq, open_run_id)) = open_turn {
                    let hold_for_page_split =
                        page.has_more && open_seq > cursor_seq.saturating_add(1);
                    let hold_for_active_run = if !page.has_more {
                        let is_non_terminal = |status: pigcode_protocol::RunStatus| {
                            !matches!(
                                status,
                                pigcode_protocol::RunStatus::Completed
                                    | pigcode_protocol::RunStatus::Failed
                                    | pigcode_protocol::RunStatus::Interrupted
                            )
                        };
                        let run_still_open = if let Some(ref rid) = open_run_id {
                            self.storage()
                                .get_run(rid.clone())
                                .await
                                .ok()
                                .flatten()
                                .is_some_and(|run| is_non_terminal(run.status))
                        } else {
                            false
                        };
                        run_still_open
                            || self
                                .storage()
                                .list_runs_for_thread(tid.clone())
                                .await
                                .ok()
                                .is_some_and(|runs| {
                                    runs.into_iter().any(|run| is_non_terminal(run.status))
                                })
                    } else {
                        false
                    };
                    if hold_for_page_split || hold_for_active_run {
                        open_turn_hold_seq = Some(open_seq.saturating_sub(1));
                    }
                }
            }

            let mut processed_seq = cursor_seq;

            for ev in &page.events {
                if created_proposals.len() >= MAX_PROPOSALS_PER_REVIEW {
                    budget_reached = true;
                    break;
                }
                scanned_events = scanned_events.saturating_add(1);
                let mut event_budget_hit = false;

                let is_person_ev = ev
                    .run_id
                    .as_ref()
                    .and_then(|rid| run_is_person_cache.get(rid).copied())
                    .unwrap_or(true);

                // 1. Extract memory directives only from Owner-initiated messages when memory is enabled.
                if is_person_ev
                    && bot.memory_mode != BotMemoryMode::Off
                    && let ThreadEventPayload::MessageUser { text, .. } = &ev.payload
                    && !text.trim_start().starts_with("<external_connector")
                    && !text.trim_start().starts_with("<channel_context")
                {
                    for fact in extract_memory_candidates_from_user_text(text) {
                        if created_proposals.len() >= MAX_PROPOSALS_PER_REVIEW {
                            event_budget_hit = true;
                            break;
                        }
                        let fact_hash = normalize_memory_fingerprint(&fact);
                        if existing_mem_hashes.contains(&fact_hash) {
                            continue;
                        }
                        if self
                            .storage()
                            .is_bot_memory_hash_forgotten(bot.id.clone(), fact_hash.clone())
                            .await?
                        {
                            skipped_by_readd_guard = skipped_by_readd_guard.saturating_add(1);
                            continue;
                        }
                        let title = format!("记住规则：{}", truncate_chars(&fact, 36));
                        let proposal = NewBotLearningProposal {
                            id: BotLearningId(format!("lrn_{}", Uuid::new_v4().simple())),
                            bot_id: bot.id.clone(),
                            kind: BotLearningKind::MemoryAdd,
                            title,
                            target_doc: "MEMORY.md".to_owned(),
                            summary: "从近期对话指令中自动提炼，待确认后写入长期记忆。".to_owned(),
                            old_text: None,
                            proposed_text: fact,
                            skill_slug: None,
                            skill_description: None,
                            fact_hash,
                            source_thread_id: Some(tid.clone()),
                        };
                        if let Some(inserted) = self
                            .storage()
                            .insert_bot_learning_proposal_dedup(self.host_id(), proposal)
                            .await?
                        {
                            self.broadcast_event(HostEvent::BotLearningChanged {
                                proposal: inserted.clone(),
                            });
                            created_proposals.push(inserted);
                        }
                    }
                }

                // 2. Distill repeatable multi-step tool procedures completing at `ev.seq`.
                if !event_budget_hit && let Some(digests) = digests_by_end_seq.remove(&ev.seq) {
                    for digest in digests {
                        if created_proposals.len() >= MAX_PROPOSALS_PER_REVIEW {
                            event_budget_hit = true;
                            break;
                        }
                        let (slug, name, desc, body) = render_distilled_skill_body(
                            &digest.user_goal,
                            &digest.successful_steps,
                        );
                        let fact_hash = normalize_skill_fingerprint(&slug, &body);
                        if self
                            .storage()
                            .is_bot_memory_hash_forgotten(bot.id.clone(), fact_hash.clone())
                            .await?
                        {
                            skipped_by_readd_guard = skipped_by_readd_guard.saturating_add(1);
                            continue;
                        }
                        let kind = if existing_skill_slugs.contains(&slug) {
                            BotLearningKind::SkillUpdate
                        } else {
                            BotLearningKind::SkillCreate
                        };
                        let proposal = NewBotLearningProposal {
                            id: BotLearningId(format!("lrn_{}", Uuid::new_v4().simple())),
                            bot_id: bot.id.clone(),
                            kind,
                            title: format!("技能草案：{name}"),
                            target_doc: format!("skills/{slug}/SKILL.md"),
                            summary: format!(
                                "基于已验证成功的 {} 个工具步骤提炼，批准后沉淀为 Bot 专属 SKILL.md。",
                                digest.successful_steps.len()
                            ),
                            old_text: None,
                            proposed_text: body,
                            skill_slug: Some(slug),
                            skill_description: Some(desc),
                            fact_hash,
                            source_thread_id: Some(digest.thread_id),
                        };
                        if let Some(inserted) = self
                            .storage()
                            .insert_bot_learning_proposal_dedup(self.host_id(), proposal)
                            .await?
                        {
                            self.broadcast_event(HostEvent::BotLearningChanged {
                                proposal: inserted.clone(),
                            });
                            created_proposals.push(inserted);
                        }
                    }
                }

                if event_budget_hit {
                    budget_reached = true;
                    break;
                }
                processed_seq = ev.seq;
            }

            if let Some(hold_cap) = open_turn_hold_seq {
                processed_seq = processed_seq.min(hold_cap);
            }

            if processed_seq > cursor_seq {
                self.storage()
                    .upsert_bot_learning_cursor(
                        bot.id.clone(),
                        tid,
                        processed_seq,
                        reviewed_at.clone(),
                    )
                    .await?;
            }
        }

        if let Err(err) = self
            .storage()
            .append_bot_audit_event(NewBotAuditEvent {
                bot_id: bot.id,
                run_id: None,
                initiator_kind,
                initiator_ref: Some("bot.learning.review".into()),
                tool_name: "bot.learning.review".into(),
                target_summary: Some(format!(
                    "scanned={scanned_events} created={} skipped_guard={skipped_by_readd_guard}",
                    created_proposals.len()
                )),
                decision: "allow".into(),
                reason: Some(audit_reason.to_owned()),
                created_at: None,
            })
            .await
        {
            tracing::warn!(%err, "failed to record bot.learning.review audit event");
        }

        Ok(BotLearningReviewResult {
            created_proposals,
            scanned_events,
            skipped_by_readd_guard,
            last_reviewed_at: reviewed_at,
        })
    }

    /// Approves or rejects a pending [`BotLearningProposal`], atomically applying on-disk changes
    /// (`MEMORY.md` / `memory/<topic>.md` / `<bot_home>/skills/<slug>/SKILL.md`) or recording the
    /// Re-add Guard fingerprint on rejection.
    ///
    /// Both Approve and Reject serialize on the Bot's `memory_lock` so a concurrent rejection can
    /// never race past an in-flight approval disk write.
    pub async fn decide_bot_learning(
        &self,
        params: BotLearningDecideParams,
    ) -> Result<BotLearningDecideResult, BotError> {
        let Some(bot) = self.storage().get_bot(&params.bot_id).await? else {
            return Err(BotError::NotFound(format!(
                "bot `{}` not found",
                params.bot_id.0
            )));
        };
        if bot.archived_at.is_some() {
            return Err(BotError::Conflict(format!(
                "bot `{}` is archived",
                bot.id.0
            )));
        }

        // Serialize Approve and Reject under `memory_lock` to eliminate any TOCTOU window
        // between verifying `status == Pending`, writing on-disk files, and committing SQLite.
        let mem_lock = self.memory_lock(&bot.id);
        let _mem_guard = mem_lock.lock().await;

        let Some(proposal) = self
            .storage()
            .get_bot_learning_proposal(self.host_id(), bot.id.clone(), params.proposal_id.clone())
            .await?
        else {
            return Err(BotError::NotFound(format!(
                "learning proposal `{}` not found",
                params.proposal_id.0
            )));
        };
        if proposal.status != BotLearningStatus::Pending {
            return Err(BotError::Conflict(format!(
                "learning proposal `{}` is already decided",
                proposal.id.0
            )));
        }

        let mut applied_target = None;
        let mut revision = None;

        if params.approve {
            if contains_likely_secret(&proposal.proposed_text)
                || proposal
                    .skill_description
                    .as_deref()
                    .is_some_and(contains_likely_secret)
            {
                return Err(BotError::Forbidden(
                    "学习提案包含疑似密钥或凭据，拒绝写入磁盘".into(),
                ));
            }
            if proposal.kind != BotLearningKind::MemoryRemove
                && self
                    .storage()
                    .is_bot_memory_hash_forgotten(bot.id.clone(), proposal.fact_hash.clone())
                    .await?
            {
                return Err(BotError::Conflict(
                    "该条记忆仍在 14 天重加保护期（Re-add Guard）内，如需恢复请先清空重加保护"
                        .into(),
                ));
            }

            let profile_dir = self.profile_dir().to_path_buf();
            let bot_id_io = bot.id.clone();
            let slug_io = bot.slug.clone();
            let prop_clone = proposal.clone();
            let err_path = profile_dir.join("bots").join(&slug_io);

            let (target_out, rev_out) = tokio::task::spawn_blocking(move || {
                let home = BotHome::open_verified(&profile_dir, &bot_id_io, &slug_io)?;
                match prop_clone.kind {
                    BotLearningKind::MemoryAdd
                    | BotLearningKind::MemoryReplace
                    | BotLearningKind::MemoryRemove => {
                        let applied = apply_memory_proposal_blocking(
                            &home,
                            prop_clone.kind,
                            &prop_clone.target_doc,
                            &prop_clone.proposed_text,
                            prop_clone.old_text.as_deref(),
                        )?;
                        Ok::<_, BotError>((applied, None))
                    }
                    BotLearningKind::SkillCreate | BotLearningKind::SkillUpdate => {
                        let skill_slug = prop_clone
                            .skill_slug
                            .as_deref()
                            .ok_or_else(|| BotError::InvalidInput("missing skill_slug".into()))?;
                        let name = prop_clone
                            .title
                            .strip_prefix("技能草案：")
                            .unwrap_or(&prop_clone.title);
                        let desc = prop_clone.skill_description.as_deref().unwrap_or("");
                        let written = home.write_bot_skill(
                            skill_slug,
                            name,
                            desc,
                            &prop_clone.proposed_text,
                        )?;
                        Ok((
                            format!("skills/{}/SKILL.md", written.slug),
                            Some(written.revision),
                        ))
                    }
                }
            })
            .await
            .map_err(|err| BotError::Io {
                path: err_path,
                source: io::Error::other(err),
            })??;

            applied_target = Some(target_out);
            revision = rev_out;

            // Approving an explicit `MemoryRemove` also records its hash in the Re-add Guard!
            let guard_pair = if proposal.kind == BotLearningKind::MemoryRemove {
                Some((
                    proposal.fact_hash.clone(),
                    truncate_chars(&proposal.proposed_text, 120),
                ))
            } else {
                None
            };
            let decided = self
                .storage()
                .decide_bot_learning_proposal(
                    self.host_id(),
                    bot.id.clone(),
                    proposal.id.clone(),
                    BotLearningStatus::Approved,
                    params.note,
                    guard_pair,
                )
                .await?
                .ok_or_else(|| BotError::Conflict("proposal already decided".into()))?;

            self.broadcast_event(HostEvent::BotLearningChanged {
                proposal: decided.clone(),
            });
            return Ok(BotLearningDecideResult {
                proposal: decided,
                applied_target,
                revision,
            });
        }

        // Rejected: optionally record Re-add Guard fingerprint atomically.
        let guard_pair = params.record_readd_guard.then(|| {
            (
                proposal.fact_hash.clone(),
                truncate_chars(&proposal.proposed_text, 120),
            )
        });
        let decided = self
            .storage()
            .decide_bot_learning_proposal(
                self.host_id(),
                bot.id.clone(),
                proposal.id.clone(),
                BotLearningStatus::Rejected,
                params.note,
                guard_pair,
            )
            .await?
            .ok_or_else(|| BotError::Conflict("proposal already decided".into()))?;

        self.broadcast_event(HostEvent::BotLearningChanged {
            proposal: decided.clone(),
        });
        Ok(BotLearningDecideResult {
            proposal: decided,
            applied_target,
            revision,
        })
    }

    /// Clears all forgotten-fact Re-add Guard entries for a Bot.
    pub async fn clear_bot_learning_guards(
        &self,
        params: BotLearningClearGuardsParams,
    ) -> Result<BotLearningClearGuardsResult, BotError> {
        let Some(bot) = self.storage().get_bot(&params.bot_id).await? else {
            return Err(BotError::NotFound(format!(
                "bot `{}` not found",
                params.bot_id.0
            )));
        };
        if bot.archived_at.is_some() {
            return Err(BotError::Conflict(format!(
                "bot `{}` is archived",
                bot.id.0
            )));
        }
        let cleared_count = self
            .storage()
            .clear_bot_forgotten_memory_hashes(bot.id)
            .await?;
        Ok(BotLearningClearGuardsResult { cleared_count })
    }

    /// Lists all Bot-scoped learned skills under `<bot_home>/skills/<slug>/SKILL.md`.
    pub async fn list_bot_skills(
        &self,
        params: BotSkillListParams,
    ) -> Result<BotSkillListResult, BotError> {
        let Some(bot) = self.storage().get_bot(&params.bot_id).await? else {
            return Err(BotError::NotFound(format!(
                "bot `{}` not found",
                params.bot_id.0
            )));
        };
        let profile_dir = self.profile_dir().to_path_buf();
        let bot_id = bot.id.clone();
        let slug = bot.slug.clone();
        let err_path = profile_dir.join("bots").join(&slug);
        let skills = tokio::task::spawn_blocking(move || {
            let home = BotHome::open_verified(&profile_dir, &bot_id, &slug)?;
            home.list_bot_skills()
        })
        .await
        .map_err(|err| BotError::Io {
            path: err_path,
            source: io::Error::other(err),
        })??;
        Ok(BotSkillListResult { skills })
    }

    /// Deletes a Bot-scoped learned skill from `<bot_home>/skills/<slug>/SKILL.md`.
    pub async fn delete_bot_skill(
        &self,
        params: BotSkillDeleteParams,
    ) -> Result<BotSkillDeleteResult, BotError> {
        let Some(bot) = self.storage().get_bot(&params.bot_id).await? else {
            return Err(BotError::NotFound(format!(
                "bot `{}` not found",
                params.bot_id.0
            )));
        };
        if bot.archived_at.is_some() {
            return Err(BotError::Conflict(format!(
                "bot `{}` is archived",
                bot.id.0
            )));
        }
        let profile_dir = self.profile_dir().to_path_buf();
        let bot_id = bot.id.clone();
        let bot_slug = bot.slug.clone();
        let skill_slug = params.slug;
        let err_path = profile_dir.join("bots").join(&bot_slug);
        let deleted = tokio::task::spawn_blocking(move || {
            let home = BotHome::open_verified(&profile_dir, &bot_id, &bot_slug)?;
            home.delete_bot_skill(&skill_slug)
        })
        .await
        .map_err(|err| BotError::Io {
            path: err_path,
            source: io::Error::other(err),
        })??;
        Ok(BotSkillDeleteResult { deleted })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bots::home::revision_keeps_skill;

    #[test]
    fn normalized_memory_fingerprint_ignores_bullets_case_and_trailing_punctuation() {
        let a = normalize_memory_fingerprint("- Always run cargo clippy before commit.");
        let b = normalize_memory_fingerprint("  always   run cargo clippy before commit  ");
        let c = normalize_memory_fingerprint("• ALWAYS RUN CARGO CLIPPY BEFORE COMMIT！");
        assert_eq!(a, b);
        assert_eq!(b, c);
    }

    #[test]
    fn secret_guard_blocks_tokens_and_extracts_safe_directives() {
        let safe = extract_memory_candidates_from_user_text(
            "记住：发布前必须运行 cargo clippy --workspace。\nAPI key is sk-live-secret123456789 记住不要泄露",
        );
        assert_eq!(safe.len(), 1);
        assert!(safe[0].contains("cargo clippy"));
        assert!(contains_likely_secret("Bearer eyJhbGciOi"));
        assert!(contains_likely_secret("-----BEGIN PRIVATE KEY-----"));
        assert!(contains_likely_secret("AKIAIOSFODNN7EXAMPLE"));
        assert!(contains_likely_secret("github_pat_11ABCDEF123456"));
        assert!(contains_likely_secret("xapp-1-A0123-456789-abcdef"));
        // R10-P1-4: Ordinary documentation URLs must NOT trigger secret rejection, while
        // credentialed / token / webhook URLs MUST still be blocked.
        assert!(!contains_likely_secret(
            "记住：优先参考 https://docs.rs/tokio"
        ));
        let doc_directives =
            extract_memory_candidates_from_user_text("记住：优先参考 https://docs.rs/tokio");
        assert_eq!(doc_directives.len(), 1);
        assert!(contains_likely_secret(
            "记住：使用 https://user:pass@proxy.corp/api"
        ));
        assert!(contains_likely_secret(
            "记住：发到 https://hooks.slack.com/services/T1/B2/SECRETTOKEN"
        ));
    }

    #[test]
    fn memory_extractor_rejects_ephemeral_turn_constraints_and_keeps_explicit_durable_intent() {
        // Real on-device false positives from PR #6 review: one-shot output/tool instructions MUST
        // NOT enter the long-term MEMORY.md review queue.
        let one_shot_prompts = [
            "只回复这次的测试回执，不要调用工具",
            "不要调用工具，直接告诉我当前时间",
            "本次优先检查 auth.rs，不要修改其他文件",
            "默认按上面的格式只输出 JSON",
            "务必在 5 分钟内给我回复这次排查结果",
            "这次暂时总是只输出 JSON，不要调用工具",
            "本轮只输出 JSON，不要调用工具",
            "don't call tools for this turn, just reply OK",
            "do not run cargo test this time",
            "prefer checking Cargo.toml first on this turn",
            // Explicit memory negation MUST suppress memory extraction even alongside `记住` / `以后`.
            "别记住这条临时规则",
            "不要记住：以后每次都输出 JSON",
            "不用记住我刚才说的习惯，这次临时这样就行",
            "请不要写进记忆，今后也不用记入记忆",
            "please don't remember that I always output JSON",
            "Please don’t remember that I always output JSON",
            "do not remember this preference going forward",
            "never remember my temporary debug format",
        ];
        for prompt in one_shot_prompts {
            assert!(
                extract_memory_candidates_from_user_text(prompt).is_empty(),
                "P2-4: ephemeral or negated prompt must NOT trigger MEMORY.md proposal: `{prompt}`"
            );
        }

        // Explicit durable / recurring preferences (including long-term format & tool directives!)
        // MUST enter human review.
        let durable_prompts = [
            "以后每次回复都使用中文并给出文件路径链接",
            "以后每次导出都只输出 JSON",
            "今后汇总日报时不要调用工具，只输出 Markdown 表格",
            "请记住：提交代码前先运行 cargo clippy --workspace -- -D warnings",
            "请记住：不要记录明文调试日志",
            "从现在开始，所有脚本默认都使用 zsh 语法",
            "Please remember to use pnpm instead of npm in this repo",
            "From now on always include unit tests for parser fixes",
            "Going forward only output JSON and do not call tools for summary exports",
        ];
        for prompt in durable_prompts {
            let extracted = extract_memory_candidates_from_user_text(prompt);
            assert_eq!(
                extracted.len(),
                1,
                "P2-4: durable preference must enter MEMORY.md review: `{prompt}`"
            );
        }
    }

    #[test]
    fn revision_keeps_skill_rejects_silent_truncation_and_allows_additive_updates() {
        let existing = "Step 1: Run cargo clippy across the whole workspace with -D warnings.\n\
Step 2: Run cargo test -p pigcode-host and verify all integration suites pass.\n\
Step 3: Export protocol v1 schema with export_schema --check and verify Dart models.\n\
Step 4: Capture light and dark screenshots and inspect spacing carefully.";
        assert!(revision_keeps_skill(
            existing,
            &format!("{existing}\nStep 5: Commit cleanly.")
        ));
        assert!(!revision_keeps_skill(existing, "Step 1: Run cargo test."));
        // Equal-length completely unrelated replacement must also be rejected.
        let unrelated = "Alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon phi chi psi omega.\n\
Completely different instructions that erase every single original guideline while keeping identical length and structure.";
        assert!(!revision_keeps_skill(existing, unrelated));
    }
}
