//! UI-agnostic multi-host Pigcode Bots state reducer ([`BotsState`]) and strongly-typed
//! JSON-RPC 2.0 client extension trait ([`BotRpcExt`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use pigcode_protocol::bots::{
    BotChannelCreateParams, BotChannelCreateResult, BotChannelDeleteParams, BotChannelDeleteResult,
    BotChannelDispatch, BotChannelDispatchStatus, BotChannelId, BotChannelListParams,
    BotChannelListResult, BotChannelMessage, BotChannelMessageId, BotChannelMessagesParams,
    BotChannelMessagesResult, BotChannelRetryParams, BotChannelRetryResult, BotChannelSendParams,
    BotChannelSendResult, BotChannelSummary, BotChannelUpdateParams, BotChannelUpdateResult,
    BotConnectorDeleteParams, BotConnectorDeleteResult, BotConnectorDispatchInboundParams,
    BotConnectorDispatchInboundResult, BotConnectorEventSummary, BotConnectorEventsParams,
    BotConnectorEventsResult, BotConnectorId, BotConnectorListParams, BotConnectorListResult,
    BotConnectorPairingListParams, BotConnectorPairingListResult, BotConnectorPairingResolveParams,
    BotConnectorPairingResolveResult, BotConnectorPairingStatus, BotConnectorPairingSummary,
    BotConnectorSummary, BotConnectorTestParams, BotConnectorTestResult, BotConnectorUpsertParams,
    BotConnectorUpsertResult, BotCreateParams, BotCreateResult, BotDeleteParams, BotDeleteResult,
    BotDetail, BotDocReadParams, BotDocReadResult, BotDocWriteParams, BotDocWriteResult,
    BotEstopSetParams, BotEstopStatus, BotGetParams, BotGetResult, BotId, BotItemAnswerParams,
    BotItemAnswerResult, BotItemId, BotItemListParams, BotItemListResult, BotItemSnoozeParams,
    BotItemSnoozeResult, BotItemStatus, BotItemSummary, BotLearningClearGuardsParams,
    BotLearningClearGuardsResult, BotLearningDecideParams, BotLearningDecideResult,
    BotLearningListParams, BotLearningListResult, BotLearningProposal, BotLearningReviewParams,
    BotLearningReviewResult, BotLearningStatus, BotListParams, BotListResult,
    BotRoutineDeleteResult, BotRoutineIdParams, BotRoutineListParams, BotRoutineListResult,
    BotRoutineRunNowResult, BotRoutineRunSummary, BotRoutineSummary, BotRoutineToggleParams,
    BotRoutineToggleResult, BotRoutineUpsertParams, BotRoutineUpsertResult, BotSkillDeleteParams,
    BotSkillDeleteResult, BotSkillListParams, BotSkillListResult, BotSkillSummary, BotSummary,
    BotTaskArchiveParams, BotTaskArchiveResult, BotTaskCreateParams, BotTaskCreateResult,
    BotTaskListParams, BotTaskListResult, BotTaskSummary, BotTopicNewParams, BotTopicNewResult,
    BotUpdateParams, BotUpdateResult, HostDesktopActivityParams, HostDesktopActivityResult,
};
use pigcode_protocol::methods::{desktop_only, shared};
use pigcode_protocol::{HostEvent, HostId, ThreadId};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::timeline::parse_rfc3339_millis;
use crate::{ClientRpcFuture, HostRpcCaller};

/// Maximum number of recent Routine execution ledger rows retained per `(HostId, BotId)`.
pub const MAX_CACHED_ROUTINE_RUNS_PER_BOT: usize = 50;

/// Maximum number of group-channel messages retained in memory per `(HostId, BotChannelId)`.
pub const MAX_CACHED_CHANNEL_MESSAGES: usize = 500;
const MAX_DELETED_CHANNEL_TOMBSTONES: usize = 1024;
const MAX_DELETED_BOT_TOMBSTONES: usize = 512;
const MAX_INFLIGHT_ITEM_FETCH_WATERMARKS: usize = 64;

/// Returns `true` when a pending DM pairing request has expired at `now_ms` (or carries an
/// unparseable `expires_at` timestamp, fail-closed).
#[must_use]
pub fn is_pairing_expired_at(req: &BotConnectorPairingSummary, now_ms: i64) -> bool {
    let trimmed = req.expires_at.trim();
    if trimmed.is_empty() {
        return true;
    }
    match parse_rfc3339_millis(trimmed) {
        Some(exp_ms) => exp_ms <= now_ms,
        None => true,
    }
}

#[must_use]
fn is_active_pending_pairing_at(req: &BotConnectorPairingSummary, now_ms: i64) -> bool {
    req.status == BotConnectorPairingStatus::Pending && !is_pairing_expired_at(req, now_ms)
}

/// Returns current UTC epoch milliseconds using `std::time::SystemTime`.
#[must_use]
fn now_utc_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Returns `true` when `item` is currently snoozed at `now_ms` (or carries an unparseable
/// `snoozed_until` timestamp, matching Host fail-closed SQLite/push filtering).
#[must_use]
pub fn is_item_snoozed_at(item: &BotItemSummary, now_ms: i64) -> bool {
    let Some(raw) = item
        .snoozed_until
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    match parse_rfc3339_millis(raw) {
        Some(until_ms) => until_ms > now_ms,
        None => true,
    }
}

#[must_use]
fn is_active_needs_you_at(item: &BotItemSummary, now_ms: i64) -> bool {
    item.status == BotItemStatus::NeedsYou && !is_item_snoozed_at(item, now_ms)
}

#[must_use]
fn is_timestamp_newer(candidate: &str, baseline: &str) -> bool {
    match (
        parse_rfc3339_millis(candidate),
        parse_rfc3339_millis(baseline),
    ) {
        (Some(c), Some(b)) => c > b,
        _ => candidate > baseline,
    }
}

#[must_use]
fn is_channel_strictly_newer(candidate: &BotChannelSummary, baseline: &BotChannelSummary) -> bool {
    if is_timestamp_newer(&candidate.updated_at, &baseline.updated_at) {
        return true;
    }
    if is_timestamp_newer(&baseline.updated_at, &candidate.updated_at) {
        return false;
    }
    if candidate.message_count != baseline.message_count {
        return candidate.message_count > baseline.message_count;
    }
    match (&candidate.last_message_at, &baseline.last_message_at) {
        (Some(c), Some(b)) => is_timestamp_newer(c, b),
        (Some(_), None) => true,
        _ => false,
    }
}

fn compare_channel_messages(a: &BotChannelMessage, b: &BotChannelMessage) -> std::cmp::Ordering {
    // Strict total order across both legacy (`seq == None`) and sequenced (`seq == Some(_)`)
    // messages: lexicographic `(created_at, seq [None < Some], id)`.
    a.created_at
        .cmp(&b.created_at)
        .then_with(|| a.seq.cmp(&b.seq))
        .then_with(|| a.id.cmp(&b.id))
}

fn merge_topic_history(previous: Option<bool>, incoming: Option<bool>) -> Option<bool> {
    if previous == Some(true) {
        previous
    } else {
        incoming.or(previous)
    }
}

fn sort_tasks(tasks: &mut [BotTaskSummary]) {
    tasks.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.thread_id.cmp(&b.thread_id))
    });
}

fn sort_and_cap_routine_runs(runs: &mut Vec<BotRoutineRunSummary>) {
    runs.sort_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    runs.truncate(MAX_CACHED_ROUTINE_RUNS_PER_BOT);
}

fn sort_item_refs(items: &mut [&BotItemSummary]) {
    items.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.number.cmp(&a.number))
            .then_with(|| b.id.cmp(&a.id))
    });
}

/// Multi-host UI-agnostic Pigcode Bots state reducer keyed by `(HostId, BotId)` /
/// `(HostId, BotItemId)` so identically-ID'd Bots on different Hosts never collide.
#[derive(Debug, Default, Clone)]
pub struct BotsState {
    bots: BTreeMap<(HostId, BotId), BotSummary>,
    details: BTreeMap<(HostId, BotId), BotDetail>,
    tasks: BTreeMap<(HostId, BotId), Vec<BotTaskSummary>>,
    items: BTreeMap<(HostId, BotItemId), BotItemSummary>,
    routines: BTreeMap<(HostId, BotId), Vec<BotRoutineSummary>>,
    routine_runs: BTreeMap<(HostId, BotId), Vec<BotRoutineRunSummary>>,
    estops: BTreeMap<HostId, BotEstopStatus>,
    hydrated_item_hosts: BTreeSet<HostId>,
    hydrated_item_bots: BTreeSet<(HostId, BotId)>,
    item_mutation_seq: u64,
    /// Per-cached-item logical mutation sequence (1-to-1 parallel with `self.items`, pruned
    /// whenever an item is removed). Updated ONLY when an item is actually inserted or refreshed,
    /// never for untouched items during filtered `merge_needs_you_items_at` calls.
    item_seqs: BTreeMap<(HostId, BotItemId), u64>,
    host_items_fetch_seqs: BTreeMap<HostId, VecDeque<u64>>,
    bot_items_fetch_seqs: BTreeMap<(HostId, BotId), VecDeque<u64>>,
    host_needs_you_fetch_seqs: BTreeMap<HostId, VecDeque<u64>>,
    bot_needs_you_fetch_seqs: BTreeMap<(HostId, BotId), VecDeque<u64>>,
    /// Maximum `fetch_start_seq` of a completed authoritative `set_host_items` per host/bot scope
    /// so an older overlapping snapshot cannot resurrect items deleted by a newer snapshot.
    host_items_completed_start_seq: BTreeMap<HostId, u64>,
    bot_items_completed_start_seq: BTreeMap<(HostId, BotId), u64>,
    /// Maximum `fetch_start_seq` of a completed filtered `merge_needs_you_items_at_for_fetch` per
    /// host/bot scope so an older out-of-order filtered fetch cannot resurrect pruned `NeedsYou`
    /// items.
    host_needs_you_completed_start_seq: BTreeMap<HostId, u64>,
    bot_needs_you_completed_start_seq: BTreeMap<(HostId, BotId), u64>,
    learnings: BTreeMap<(HostId, BotId), Vec<BotLearningProposal>>,
    forgotten_counts: BTreeMap<(HostId, BotId), u32>,
    last_reviewed_at: BTreeMap<(HostId, BotId), String>,
    bot_skills: BTreeMap<(HostId, BotId), Vec<BotSkillSummary>>,
    connectors: BTreeMap<(HostId, BotId), Vec<BotConnectorSummary>>,
    connector_events: BTreeMap<(HostId, BotId), Vec<BotConnectorEventSummary>>,
    connector_pairings: BTreeMap<(HostId, String), BotConnectorPairingSummary>,
    webhook_base_urls: BTreeMap<HostId, String>,
    channels: BTreeMap<(HostId, BotChannelId), BotChannelSummary>,
    channel_messages: BTreeMap<(HostId, BotChannelId), Vec<BotChannelMessage>>,
    channel_dispatches:
        BTreeMap<(HostId, BotChannelId, BotChannelMessageId, BotId), BotChannelDispatch>,
    channel_pagination: BTreeMap<(HostId, BotChannelId), (bool, Option<BotChannelMessageId>)>,
    /// Newest message covered by the last server page. Live events do not advance this boundary.
    channel_fetched_tail: BTreeMap<(HostId, BotChannelId), BotChannelMessageId>,
    /// Tracks channels where the user explicitly loaded older pages so live appends and further
    /// backward pagination NEVER truncate already-expanded history (even past 500 / 2,500 items).
    channel_history_expanded: BTreeSet<(HostId, BotChannelId)>,
    hydrated_channel_hosts: BTreeSet<HostId>,
    live_channel_upserts: BTreeSet<(HostId, BotChannelId)>,
    deleted_channel_tombstones: BTreeSet<(HostId, BotChannelId)>,
    deleted_bot_tombstones: BTreeSet<(HostId, BotId)>,
    /// Hosts explicitly removed via [`Self::remove_host`]; cleared once [`Self::set_host_bots`]
    /// re-hydrates a re-added host, preventing late in-flight responses from resurrecting stale data.
    removed_hosts: BTreeSet<HostId>,
}

impl BotsState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears `main_unread` on any cached Bot whose `home_thread_id` matches `thread_id`, keeping
    /// the Bot sidebar unread indicator strictly synchronized when the owner reads the active
    /// home thread.
    pub fn mark_home_thread_read(&mut self, host_id: Option<&HostId>, thread_id: &ThreadId) {
        for ((hid, _), bot) in &mut self.bots {
            if host_id.is_some_and(|h| h != hid) {
                continue;
            }
            if bot.home_thread_id.as_ref() == Some(thread_id) {
                bot.main_unread = false;
            }
        }
        for ((hid, _), detail) in &mut self.details {
            if host_id.is_some_and(|h| h != hid) {
                continue;
            }
            if detail.summary.home_thread_id.as_ref() == Some(thread_id) {
                detail.summary.main_unread = false;
            }
        }
    }

    /// Advances `updated_at` on any cached Bot whose `home_thread_id` matches `thread_id` when a
    /// newer home-thread event arrives before the corresponding `HostEvent::BotChanged` refresh.
    pub fn bump_home_thread_activity(
        &mut self,
        host_id: Option<&HostId>,
        thread_id: &ThreadId,
        timestamp: &str,
    ) {
        if timestamp.trim().is_empty() {
            return;
        }
        for ((hid, _), bot) in &mut self.bots {
            if host_id.is_some_and(|h| h != hid) {
                continue;
            }
            if bot.home_thread_id.as_ref() == Some(thread_id)
                && is_timestamp_newer(timestamp, &bot.updated_at)
            {
                bot.updated_at = timestamp.to_owned();
            }
        }
        for ((hid, _), detail) in &mut self.details {
            if host_id.is_some_and(|h| h != hid) {
                continue;
            }
            if detail.summary.home_thread_id.as_ref() == Some(thread_id)
                && is_timestamp_newer(timestamp, &detail.summary.updated_at)
            {
                detail.summary.updated_at = timestamp.to_owned();
            }
        }
    }

    /// Prunes every per-Bot cached collection for `(host_id, bot_id)`.
    fn prune_bot(&mut self, host_id: &HostId, bot_id: &BotId) {
        let key = (host_id.clone(), bot_id.clone());
        let _ = self.bots.remove(&key);
        let _ = self.details.remove(&key);
        let _ = self.tasks.remove(&key);
        let _ = self.routines.remove(&key);
        let _ = self.routine_runs.remove(&key);
        let _ = self.learnings.remove(&key);
        let _ = self.forgotten_counts.remove(&key);
        let _ = self.last_reviewed_at.remove(&key);
        let _ = self.bot_skills.remove(&key);
        let _ = self.connectors.remove(&key);
        let _ = self.connector_events.remove(&key);
        let _ = self.hydrated_item_bots.remove(&key);
        let _ = self.bot_items_fetch_seqs.remove(&key);
        let _ = self.bot_needs_you_fetch_seqs.remove(&key);
        let _ = self.bot_items_completed_start_seq.remove(&key);
        let _ = self.bot_needs_you_completed_start_seq.remove(&key);
        if self.deleted_bot_tombstones.len() >= MAX_DELETED_BOT_TOMBSTONES {
            self.deleted_bot_tombstones.pop_first();
        }
        self.deleted_bot_tombstones.insert(key);
        self.connector_pairings
            .retain(|(hid, _), req| !(hid == host_id && &req.bot_id == bot_id));
        let dropped_items: BTreeSet<BotItemId> = self
            .items
            .iter()
            .filter_map(|((hid, iid), item)| {
                (hid == host_id && &item.bot_id == bot_id).then_some(iid.clone())
            })
            .collect();
        self.items
            .retain(|(hid, _), item| !(hid == host_id && &item.bot_id == bot_id));
        self.item_seqs
            .retain(|(hid, iid), _| !(hid == host_id && dropped_items.contains(iid)));
    }

    /// Replaces the complete Bot fleet summary list and global `ESTOP` status for `host_id`
    /// (e.g. after `bot.list` hydration), pruning cached details/tasks/items/routines/learnings/
    /// connectors/pairings belonging to Bots that are no longer present on `host_id`.
    pub fn set_host_bots(&mut self, host_id: &HostId, result: BotListResult) {
        let _ = self.removed_hosts.remove(host_id);
        self.estops.insert(host_id.clone(), result.estop);

        let prev_bot_ids: BTreeSet<BotId> = self
            .bots
            .keys()
            .filter_map(|(hid, bid)| (hid == host_id).then_some(bid.clone()))
            .collect();
        let retained_bot_ids: BTreeSet<BotId> = result.bots.iter().map(|b| b.id.clone()).collect();
        let has_new_bot = retained_bot_ids
            .iter()
            .any(|bid| !prev_bot_ids.contains(bid));
        if has_new_bot {
            self.demote_host_item_state_for_new_bots(
                host_id,
                prev_bot_ids.intersection(&retained_bot_ids),
            );
        }
        let removed_bot_ids: Vec<BotId> = prev_bot_ids
            .iter()
            .filter(|bid| !retained_bot_ids.contains(*bid))
            .cloned()
            .collect();
        for bid in removed_bot_ids {
            self.prune_bot(host_id, &bid);
        }

        self.bots.retain(|(hid, _), _| hid != host_id);
        for bot in result.bots {
            let key = (host_id.clone(), bot.id.clone());
            let _ = self.deleted_bot_tombstones.remove(&key);
            if let Some(detail) = self.details.get_mut(&key) {
                detail.summary = bot.clone();
            }
            self.bots.insert(key, bot);
        }

        // Also prune any orphaned per-Bot collections whose Bot was never in `self.bots`.
        self.details
            .retain(|(hid, bid), _| hid != host_id || retained_bot_ids.contains(bid));
        self.tasks
            .retain(|(hid, bid), _| hid != host_id || retained_bot_ids.contains(bid));
        self.routines
            .retain(|(hid, bid), _| hid != host_id || retained_bot_ids.contains(bid));
        self.routine_runs
            .retain(|(hid, bid), _| hid != host_id || retained_bot_ids.contains(bid));
        self.learnings
            .retain(|(hid, bid), _| hid != host_id || retained_bot_ids.contains(bid));
        self.forgotten_counts
            .retain(|(hid, bid), _| hid != host_id || retained_bot_ids.contains(bid));
        self.last_reviewed_at
            .retain(|(hid, bid), _| hid != host_id || retained_bot_ids.contains(bid));
        self.bot_skills
            .retain(|(hid, bid), _| hid != host_id || retained_bot_ids.contains(bid));
        self.connectors
            .retain(|(hid, bid), _| hid != host_id || retained_bot_ids.contains(bid));
        self.connector_events
            .retain(|(hid, bid), _| hid != host_id || retained_bot_ids.contains(bid));
        self.connector_pairings
            .retain(|(hid, _), req| hid != host_id || retained_bot_ids.contains(&req.bot_id));
        self.items
            .retain(|(hid, _), item| hid != host_id || retained_bot_ids.contains(&item.bot_id));
        // Only prune per-item seqs & per-Bot item watermarks for Bots no longer present on
        // `host_id` so online `bot.list` refreshes NEVER destroy in-flight `bot.item.list`
        // protection windows or live `BotItemChanged` watermarks for retained Bots.
        // Full reconnect watermark/seq resets happen in `mark_host_channels_pending_hydration`.
        let items = &self.items;
        self.item_seqs
            .retain(|key, _| &key.0 != host_id || items.contains_key(key));
        self.bot_items_fetch_seqs
            .retain(|(hid, bid), _| hid != host_id || retained_bot_ids.contains(bid));
        self.bot_needs_you_fetch_seqs
            .retain(|(hid, bid), _| hid != host_id || retained_bot_ids.contains(bid));
        self.bot_items_completed_start_seq
            .retain(|(hid, bid), _| hid != host_id || retained_bot_ids.contains(bid));
        self.bot_needs_you_completed_start_seq
            .retain(|(hid, bid), _| hid != host_id || retained_bot_ids.contains(bid));
        // Reset item hydration flags for `host_id` so fresh server-side `needs_you_count`
        // values returned on reconnect are never shadowed by stale pre-disconnect cached items.
        let _ = self.hydrated_item_hosts.remove(host_id);
        self.hydrated_item_bots.retain(|(hid, _)| hid != host_id);
    }

    /// Demotes host-wide item hydration flags and completed-fetch watermarks onto `existing_bots`
    /// whenever one or more previously unknown Bots appear on `host_id` (via `set_host_bots`,
    /// `set_bot_detail`, or live `HostEvent::BotChanged`), ensuring newly discovered Bots fall back
    /// to their server-side `needs_you_count` until fetched and are never dropped by a subsequent
    /// `merge_hydrated_host_items(fetch_start_seq = 0)`.
    fn demote_host_item_state_for_new_bots<'a>(
        &mut self,
        host_id: &HostId,
        existing_bots: impl IntoIterator<Item = &'a BotId>,
    ) {
        let host_completed = self.host_items_completed_start_seq.remove(host_id);
        let host_ny_completed = self.host_needs_you_completed_start_seq.remove(host_id);
        let was_host_hydrated = self.hydrated_item_hosts.remove(host_id);
        if host_completed.is_none() && host_ny_completed.is_none() && !was_host_hydrated {
            return;
        }
        for bid in existing_bots {
            if let Some(seq) = host_completed {
                self.bot_items_completed_start_seq
                    .entry((host_id.clone(), bid.clone()))
                    .and_modify(|cur| *cur = (*cur).max(seq))
                    .or_insert(seq);
            }
            if let Some(seq) = host_ny_completed {
                self.bot_needs_you_completed_start_seq
                    .entry((host_id.clone(), bid.clone()))
                    .and_modify(|cur| *cur = (*cur).max(seq))
                    .or_insert(seq);
            }
            if was_host_hydrated {
                self.hydrated_item_bots
                    .insert((host_id.clone(), bid.clone()));
            }
        }
    }

    /// Upserts full [`BotDetail`] for `(host_id, detail.summary.id)` and syncs its summary entry.
    pub fn set_bot_detail(&mut self, host_id: &HostId, detail: BotDetail) {
        let key = (host_id.clone(), detail.summary.id.clone());
        if self.removed_hosts.contains(host_id) || self.deleted_bot_tombstones.contains(&key) {
            return;
        }
        if !self.bots.contains_key(&key) {
            let prev_bot_ids: Vec<BotId> = self
                .bots
                .keys()
                .filter_map(|(hid, bid)| (hid == host_id).then_some(bid.clone()))
                .collect();
            self.demote_host_item_state_for_new_bots(host_id, prev_bot_ids.iter());
        }
        self.bots.insert(key.clone(), detail.summary.clone());
        self.details.insert(key, detail);
    }

    /// Replaces cached parallel side tasks for `(host_id, bot_id)`, sorted by
    /// `updated_at DESC, thread_id ASC`.
    pub fn set_bot_tasks(
        &mut self,
        host_id: &HostId,
        bot_id: &BotId,
        mut tasks: Vec<BotTaskSummary>,
    ) {
        if self.removed_hosts.contains(host_id)
            || !self.bots.contains_key(&(host_id.clone(), bot_id.clone()))
        {
            return;
        }
        if let Some(previous) = self.tasks.get(&(host_id.clone(), bot_id.clone())) {
            let by_id: HashMap<_, _> = previous
                .iter()
                .map(|task| (&task.thread_id, task))
                .collect();
            for task in &mut tasks {
                if let Some(old) = by_id.get(&task.thread_id) {
                    let history = merge_topic_history(old.has_conversation, task.has_conversation);
                    if old.updated_at > task.updated_at {
                        *task = (*old).clone();
                    }
                    task.has_conversation = history;
                }
            }
        }
        sort_tasks(&mut tasks);
        self.tasks.insert((host_id.clone(), bot_id.clone()), tasks);
    }

    /// Records and returns the current `item_mutation_seq` watermark when a fresh full
    /// `bot.item.list` fetch starts for `(host_id, bot_id_filter)`. Multiple overlapping fetches
    /// for the same scope are tracked independently in FIFO order (or matched explicitly via
    /// [`Self::set_host_items_for_fetch`]), and host-wide (`None`) vs per-Bot (`Some(bid)`)
    /// watermarks never clobber each other.
    pub fn begin_host_items_fetch(
        &mut self,
        host_id: &HostId,
        bot_id_filter: Option<&BotId>,
    ) -> u64 {
        self.item_mutation_seq = self.item_mutation_seq.saturating_add(1);
        let seq = self.item_mutation_seq;
        let queue = match bot_id_filter {
            None => self
                .host_items_fetch_seqs
                .entry(host_id.clone())
                .or_default(),
            Some(bid) => self
                .bot_items_fetch_seqs
                .entry((host_id.clone(), bid.clone()))
                .or_default(),
        };
        if queue.len() >= MAX_INFLIGHT_ITEM_FETCH_WATERMARKS {
            let _ = queue.pop_front();
        }
        queue.push_back(seq);
        seq
    }

    /// Cancels an abandoned full `bot.item.list` fetch token previously returned by
    /// [`Self::begin_host_items_fetch`] (e.g. when a superseded or failed RPC response is dropped).
    pub fn cancel_host_items_fetch(
        &mut self,
        host_id: &HostId,
        bot_id_filter: Option<&BotId>,
        fetch_seq: u64,
    ) {
        match bot_id_filter {
            None => {
                if let Some(queue) = self.host_items_fetch_seqs.get_mut(host_id) {
                    if let Some(pos) = queue.iter().position(|&s| s == fetch_seq) {
                        let _ = queue.remove(pos);
                    }
                    if queue.is_empty() {
                        let _ = self.host_items_fetch_seqs.remove(host_id);
                    }
                }
            }
            Some(bid) => {
                let key = (host_id.clone(), bid.clone());
                if let Some(queue) = self.bot_items_fetch_seqs.get_mut(&key) {
                    if let Some(pos) = queue.iter().position(|&s| s == fetch_seq) {
                        let _ = queue.remove(pos);
                    }
                    if queue.is_empty() {
                        let _ = self.bot_items_fetch_seqs.remove(&key);
                    }
                }
            }
        }
    }

    /// Records and returns the current `item_mutation_seq` watermark when a filtered
    /// `bot.item.list { onlyNeedsYou: true }` fetch starts, isolated from full `set_host_items`
    /// watermarks so concurrent full and filtered fetches never steal each other's watermarks.
    pub fn begin_needs_you_items_fetch(
        &mut self,
        host_id: &HostId,
        bot_id_filter: Option<&BotId>,
    ) -> u64 {
        self.item_mutation_seq = self.item_mutation_seq.saturating_add(1);
        let seq = self.item_mutation_seq;
        let queue = match bot_id_filter {
            None => self
                .host_needs_you_fetch_seqs
                .entry(host_id.clone())
                .or_default(),
            Some(bid) => self
                .bot_needs_you_fetch_seqs
                .entry((host_id.clone(), bid.clone()))
                .or_default(),
        };
        if queue.len() >= MAX_INFLIGHT_ITEM_FETCH_WATERMARKS {
            let _ = queue.pop_front();
        }
        queue.push_back(seq);
        seq
    }

    fn take_full_items_fetch_seq(
        &mut self,
        host_id: &HostId,
        bot_id_filter: Option<&BotId>,
        explicit_seq: Option<u64>,
    ) -> u64 {
        let mut pop_from = |queue: &mut VecDeque<u64>| -> Option<u64> {
            match explicit_seq {
                Some(target) => {
                    if let Some(pos) = queue.iter().position(|&s| s == target) {
                        queue.remove(pos)
                    } else {
                        Some(target)
                    }
                }
                None => queue.pop_front(),
            }
        };
        match bot_id_filter {
            None => {
                let taken = self
                    .host_items_fetch_seqs
                    .get_mut(host_id)
                    .and_then(&mut pop_from);
                if self
                    .host_items_fetch_seqs
                    .get(host_id)
                    .is_some_and(VecDeque::is_empty)
                {
                    let _ = self.host_items_fetch_seqs.remove(host_id);
                }
                taken.or(explicit_seq).unwrap_or(self.item_mutation_seq)
            }
            Some(bid) => {
                let key = (host_id.clone(), bid.clone());
                let taken = self
                    .bot_items_fetch_seqs
                    .get_mut(&key)
                    .and_then(&mut pop_from);
                if self
                    .bot_items_fetch_seqs
                    .get(&key)
                    .is_some_and(VecDeque::is_empty)
                {
                    let _ = self.bot_items_fetch_seqs.remove(&key);
                }
                taken.or(explicit_seq).unwrap_or(self.item_mutation_seq)
            }
        }
    }

    /// Cancels an abandoned or stale filtered `onlyNeedsYou` fetch watermark returned by
    /// [`Self::begin_needs_you_items_fetch`].
    pub fn cancel_needs_you_items_fetch(
        &mut self,
        host_id: &HostId,
        bot_id_filter: Option<&BotId>,
        fetch_seq: u64,
    ) {
        match bot_id_filter {
            None => {
                if let Some(queue) = self.host_needs_you_fetch_seqs.get_mut(host_id) {
                    if let Some(pos) = queue.iter().position(|&s| s == fetch_seq) {
                        let _ = queue.remove(pos);
                    }
                    if queue.is_empty() {
                        let _ = self.host_needs_you_fetch_seqs.remove(host_id);
                    }
                }
            }
            Some(bid) => {
                let key = (host_id.clone(), bid.clone());
                if let Some(queue) = self.bot_needs_you_fetch_seqs.get_mut(&key) {
                    if let Some(pos) = queue.iter().position(|&s| s == fetch_seq) {
                        let _ = queue.remove(pos);
                    }
                    if queue.is_empty() {
                        let _ = self.bot_needs_you_fetch_seqs.remove(&key);
                    }
                }
            }
        }
    }

    fn take_needs_you_fetch_seq(
        &mut self,
        host_id: &HostId,
        bot_id_filter: Option<&BotId>,
        explicit_seq: Option<u64>,
    ) -> u64 {
        let mut pop_from = |queue: &mut VecDeque<u64>| -> Option<u64> {
            match explicit_seq {
                Some(target) => {
                    if let Some(pos) = queue.iter().position(|&s| s == target) {
                        queue.remove(pos)
                    } else {
                        Some(target)
                    }
                }
                None => queue.pop_front(),
            }
        };
        match bot_id_filter {
            None => {
                let taken = self
                    .host_needs_you_fetch_seqs
                    .get_mut(host_id)
                    .and_then(&mut pop_from);
                if self
                    .host_needs_you_fetch_seqs
                    .get(host_id)
                    .is_some_and(VecDeque::is_empty)
                {
                    let _ = self.host_needs_you_fetch_seqs.remove(host_id);
                }
                taken.or(explicit_seq).unwrap_or(self.item_mutation_seq)
            }
            Some(bid) => {
                let key = (host_id.clone(), bid.clone());
                let taken = self
                    .bot_needs_you_fetch_seqs
                    .get_mut(&key)
                    .and_then(&mut pop_from);
                if self
                    .bot_needs_you_fetch_seqs
                    .get(&key)
                    .is_some_and(VecDeque::is_empty)
                {
                    let _ = self.bot_needs_you_fetch_seqs.remove(&key);
                }
                taken.or(explicit_seq).unwrap_or(self.item_mutation_seq)
            }
        }
    }

    /// Replaces the complete unfiltered work-item snapshot for `host_id` (either host-wide when
    /// `bot_id_filter == None`, or scoped to a single Bot when `bot_id_filter == Some(bot_id)`),
    /// while refusing to regress any cached item to a strictly older `version` / `updated_at` and
    /// preserving any item created or updated (via live `BotItemChanged` or a newer scoped fetch)
    /// AFTER this scope's `begin_host_items_fetch` watermark.
    ///
    /// For filtered `bot.item.list { onlyNeedsYou: true }` responses, use
    /// [`Self::merge_needs_you_items`] instead so non-`NeedsYou` / snoozed items are preserved.
    pub fn set_host_items(
        &mut self,
        host_id: &HostId,
        bot_id_filter: Option<&BotId>,
        items: Vec<BotItemSummary>,
    ) {
        self.set_host_items_for_fetch(host_id, bot_id_filter, items, None);
    }

    /// Merges the initial or post-reconnect `HostHydrated` `bot_items` snapshot for `host_id`
    /// WITHOUT consuming any in-flight `begin_host_items_fetch` FIFO token. Uses watermark `0` so
    /// stale pre-disconnect cached items (whose `item_seqs` were cleared to `0` on disconnect) are
    /// cleanly pruned while live `BotItemChanged` events arriving during the hydration window
    /// (`item_seqs >= 1`) are preserved, and any newer completed `BotItemsLoaded` snapshot prevents
    /// stale resurrection.
    pub fn merge_hydrated_host_items(&mut self, host_id: &HostId, items: Vec<BotItemSummary>) {
        self.apply_host_items_with_watermark(host_id, None, items, 0);
    }

    /// Explicit-token variant of [`Self::set_host_items`] matching an in-flight token returned by
    /// [`Self::begin_host_items_fetch`] even if overlapping requests finish out of order.
    pub fn set_host_items_for_fetch(
        &mut self,
        host_id: &HostId,
        bot_id_filter: Option<&BotId>,
        items: Vec<BotItemSummary>,
        fetch_seq: Option<u64>,
    ) {
        if self.removed_hosts.contains(host_id) {
            return;
        }
        if let Some(bid) = bot_id_filter
            && self
                .deleted_bot_tombstones
                .contains(&(host_id.clone(), bid.clone()))
        {
            return;
        }
        let fetch_start_seq = self.take_full_items_fetch_seq(host_id, bot_id_filter, fetch_seq);
        self.apply_host_items_with_watermark(host_id, bot_id_filter, items, fetch_start_seq);
    }

    fn apply_host_items_with_watermark(
        &mut self,
        host_id: &HostId,
        bot_id_filter: Option<&BotId>,
        items: Vec<BotItemSummary>,
        fetch_start_seq: u64,
    ) {
        if self.removed_hosts.contains(host_id) {
            return;
        }
        if let Some(bid) = bot_id_filter
            && self
                .deleted_bot_tombstones
                .contains(&(host_id.clone(), bid.clone()))
        {
            return;
        }
        let prev_in_scope: BTreeMap<BotItemId, (BotItemSummary, u64)> = self
            .items
            .iter()
            .filter(|((hid, _), item)| {
                hid == host_id && bot_id_filter.is_none_or(|bid| &item.bot_id == bid)
            })
            .map(|((hid, iid), item)| {
                let seq = self
                    .item_seqs
                    .get(&(hid.clone(), iid.clone()))
                    .copied()
                    .unwrap_or(0);
                (iid.clone(), (item.clone(), seq))
            })
            .collect();

        match bot_id_filter {
            Some(bid) => {
                self.items
                    .retain(|(hid, _), item| !(hid == host_id && &item.bot_id == bid));
                self.hydrated_item_bots
                    .insert((host_id.clone(), bid.clone()));
            }
            None => {
                self.items.retain(|(hid, _), _| hid != host_id);
                self.hydrated_item_hosts.insert(host_id.clone());
            }
        }
        for iid in prev_in_scope.keys() {
            let _ = self.item_seqs.remove(&(host_id.clone(), iid.clone()));
        }

        let host_completed_start = self
            .host_items_completed_start_seq
            .get(host_id)
            .copied()
            .unwrap_or(0);
        let host_ny_completed_start = self
            .host_needs_you_completed_start_seq
            .get(host_id)
            .copied()
            .unwrap_or(0);
        let now_ms = now_utc_millis();
        let filtered_items: Vec<BotItemSummary> = items
            .into_iter()
            .filter(|item| {
                bot_id_filter.is_none_or(|bid| &item.bot_id == bid)
                    && !self
                        .deleted_bot_tombstones
                        .contains(&(host_id.clone(), item.bot_id.clone()))
            })
            .collect();
        let incoming_ids: BTreeSet<BotItemId> =
            filtered_items.iter().map(|item| item.id.clone()).collect();

        // Preserve ONLY items individually inserted/updated AFTER `fetch_start_seq` (via live
        // `BotItemChanged` or a newer scoped refresh). Untouched pre-existing items with
        // `prev_seq <= fetch_start_seq` are cleanly deleted when omitted from this authoritative
        // snapshot.
        for (iid, (prev, prev_seq)) in &prev_in_scope {
            if self
                .deleted_bot_tombstones
                .contains(&(host_id.clone(), prev.bot_id.clone()))
            {
                continue;
            }
            if !incoming_ids.contains(iid) && *prev_seq > fetch_start_seq {
                let key = (host_id.clone(), iid.clone());
                self.items.insert(key.clone(), prev.clone());
                self.item_seqs.insert(key, *prev_seq);
            }
        }

        // Stamp snapshot items with `prev_seq.max(fetch_start_seq)` (NEVER an arrival-time
        // incremented `batch_seq`) so an older overlapping fetch completing after a newer fetch
        // started never inflates `item_seqs` past the newer fetch's `fetch_start_seq` and
        // prevents the newer snapshot from pruning deleted items.
        for item in filtered_items {
            // If a strictly newer authoritative snapshot (full OR filtered `only_needs_you`)
            // already completed for this item's scope (`completed_start_seq > fetch_start_seq`)
            // and the item is absent from `prev_in_scope`, that newer snapshot deleted/pruned it —
            // refuse to resurrect it from this older snapshot!
            let bot_completed_start = self
                .bot_items_completed_start_seq
                .get(&(host_id.clone(), item.bot_id.clone()))
                .copied()
                .unwrap_or(0);
            let bot_ny_completed_start = self
                .bot_needs_you_completed_start_seq
                .get(&(host_id.clone(), item.bot_id.clone()))
                .copied()
                .unwrap_or(0);
            let scope_completed_newer = host_completed_start > fetch_start_seq
                || bot_completed_start > fetch_start_seq
                || (is_active_needs_you_at(&item, now_ms)
                    && (host_ny_completed_start > fetch_start_seq
                        || bot_ny_completed_start > fetch_start_seq));
            if scope_completed_newer && !prev_in_scope.contains_key(&item.id) {
                continue;
            }
            let (chosen, chosen_seq) = match prev_in_scope.get(&item.id) {
                Some((prev, prev_seq))
                    if prev.version > item.version
                        || (prev.version == item.version
                            && is_timestamp_newer(&prev.updated_at, &item.updated_at)) =>
                {
                    (prev.clone(), (*prev_seq).max(fetch_start_seq))
                }
                Some((_, prev_seq)) => (item, (*prev_seq).max(fetch_start_seq)),
                None => (item, fetch_start_seq),
            };
            let key = (host_id.clone(), chosen.id.clone());
            self.items.insert(key.clone(), chosen);
            self.item_seqs.insert(key, chosen_seq);
        }

        match bot_id_filter {
            None => {
                let entry = self
                    .host_items_completed_start_seq
                    .entry(host_id.clone())
                    .or_insert(0);
                *entry = (*entry).max(fetch_start_seq);
            }
            Some(bid) => {
                let entry = self
                    .bot_items_completed_start_seq
                    .entry((host_id.clone(), bid.clone()))
                    .or_insert(0);
                *entry = (*entry).max(fetch_start_seq);
            }
        }
    }

    /// Merges the response of a filtered `bot.item.list { onlyNeedsYou: true }` query for
    /// `host_id` (either host-wide when `bot_id_filter == None`, or scoped to a single Bot when
    /// `bot_id_filter == Some(bot_id)`).
    ///
    /// Upserts returned items in scope and prunes previously cached unsnoozed `NeedsYou` items
    /// dropped from the filtered response, while preserving non-`NeedsYou` items, snoozed items,
    /// and without falsely marking the scope as fully item-hydrated.
    pub fn merge_needs_you_items(
        &mut self,
        host_id: &HostId,
        bot_id_filter: Option<&BotId>,
        items: Vec<BotItemSummary>,
    ) {
        self.merge_needs_you_items_at(host_id, bot_id_filter, items, now_utc_millis());
    }

    /// Deterministic variant of [`Self::merge_needs_you_items`] evaluated at `now_ms`.
    pub fn merge_needs_you_items_at(
        &mut self,
        host_id: &HostId,
        bot_id_filter: Option<&BotId>,
        items: Vec<BotItemSummary>,
        now_ms: i64,
    ) {
        self.merge_needs_you_items_at_for_fetch(host_id, bot_id_filter, items, now_ms, None);
    }

    /// Explicit-token variant of [`Self::merge_needs_you_items_at`] matching an in-flight token
    /// returned by [`Self::begin_needs_you_items_fetch`] even if overlapping filtered fetches
    /// complete out of order.
    pub fn merge_needs_you_items_at_for_fetch(
        &mut self,
        host_id: &HostId,
        bot_id_filter: Option<&BotId>,
        items: Vec<BotItemSummary>,
        now_ms: i64,
        fetch_seq: Option<u64>,
    ) {
        if self.removed_hosts.contains(host_id) {
            return;
        }
        if let Some(bid) = bot_id_filter
            && self
                .deleted_bot_tombstones
                .contains(&(host_id.clone(), bid.clone()))
        {
            return;
        }
        let fetch_start_seq = self.take_needs_you_fetch_seq(host_id, bot_id_filter, fetch_seq);
        let scoped_items: Vec<BotItemSummary> = items
            .into_iter()
            .filter(|item| {
                bot_id_filter.is_none_or(|bid| &item.bot_id == bid)
                    && !self
                        .deleted_bot_tombstones
                        .contains(&(host_id.clone(), item.bot_id.clone()))
            })
            .collect();
        let returned_ids: BTreeSet<BotItemId> =
            scoped_items.iter().map(|item| item.id.clone()).collect();

        // Prune previously cached unsnoozed `NeedsYou` items missing from the filtered snapshot,
        // EXCEPT items individually updated AFTER `fetch_start_seq` so an in-flight snapshot never
        // clobbers a newly arrived card. Untouched retained items keep their original `item_seqs`
        // so a concurrent full `set_host_items` can still delete removed non-`NeedsYou` items.
        let item_seqs = &self.item_seqs;
        let mut pruned_keys: Vec<(HostId, BotItemId)> = Vec::new();
        self.items.retain(|(hid, iid), existing| {
            let in_scope =
                hid == host_id && bot_id_filter.is_none_or(|bid| &existing.bot_id == bid);
            if !in_scope || returned_ids.contains(iid) {
                return true;
            }
            if item_seqs
                .get(&(hid.clone(), iid.clone()))
                .is_some_and(|&seq| seq > fetch_start_seq)
            {
                return true;
            }
            let keep = !is_active_needs_you_at(existing, now_ms);
            if !keep {
                pruned_keys.push((hid.clone(), iid.clone()));
            }
            keep
        });
        for key in pruned_keys {
            let _ = self.item_seqs.remove(&key);
        }

        let host_completed_start = self
            .host_items_completed_start_seq
            .get(host_id)
            .copied()
            .unwrap_or(0);
        let host_ny_completed_start = self
            .host_needs_you_completed_start_seq
            .get(host_id)
            .copied()
            .unwrap_or(0);
        if !scoped_items.is_empty() {
            for item in scoped_items {
                let key = (host_id.clone(), item.id.clone());
                let bot_completed_start = self
                    .bot_items_completed_start_seq
                    .get(&(host_id.clone(), item.bot_id.clone()))
                    .copied()
                    .unwrap_or(0);
                let bot_ny_completed_start = self
                    .bot_needs_you_completed_start_seq
                    .get(&(host_id.clone(), item.bot_id.clone()))
                    .copied()
                    .unwrap_or(0);
                let scope_completed_newer = host_completed_start > fetch_start_seq
                    || bot_completed_start > fetch_start_seq
                    || (is_active_needs_you_at(&item, now_ms)
                        && (host_ny_completed_start > fetch_start_seq
                            || bot_ny_completed_start > fetch_start_seq));
                if scope_completed_newer && !self.items.contains_key(&key) {
                    continue;
                }
                let prev_seq = self.item_seqs.get(&key).copied().unwrap_or(0);
                let chosen = match self.items.get(&key) {
                    Some(existing)
                        if existing.version > item.version
                            || (existing.version == item.version
                                && is_timestamp_newer(&existing.updated_at, &item.updated_at)) =>
                    {
                        existing.clone()
                    }
                    _ => item,
                };
                self.items.insert(key.clone(), chosen);
                self.item_seqs.insert(key, prev_seq.max(fetch_start_seq));
            }
        }

        match bot_id_filter {
            None => {
                let entry = self
                    .host_needs_you_completed_start_seq
                    .entry(host_id.clone())
                    .or_insert(0);
                *entry = (*entry).max(fetch_start_seq);
            }
            Some(bid) => {
                let entry = self
                    .bot_needs_you_completed_start_seq
                    .entry((host_id.clone(), bid.clone()))
                    .or_insert(0);
                *entry = (*entry).max(fetch_start_seq);
            }
        }

        // Recompute `needs_you_count` across ALL retained active items in scope (including
        // preserved live items that arrived while the snapshot was in flight).
        let mut active_counts_by_bot: BTreeMap<BotId, u32> = BTreeMap::new();
        for ((hid, _), item) in &self.items {
            if hid == host_id
                && bot_id_filter.is_none_or(|bid| &item.bot_id == bid)
                && is_active_needs_you_at(item, now_ms)
            {
                let count = active_counts_by_bot.entry(item.bot_id.clone()).or_insert(0);
                *count = count.saturating_add(1);
            }
        }

        for ((hid, bid), bot) in &mut self.bots {
            if hid == host_id && bot_id_filter.is_none_or(|filter| filter == bid) {
                let fresh_count = active_counts_by_bot.get(bid).copied().unwrap_or(0);
                bot.needs_you_count = fresh_count;
                if let Some(detail) = self.details.get_mut(&(hid.clone(), bid.clone())) {
                    detail.summary.needs_you_count = fresh_count;
                }
            }
        }
    }

    /// Returns `true` iff `(host_id, item_id)` is currently cached in `items`.
    #[must_use]
    pub fn has_item(&self, host_id: &HostId, item_id: &BotItemId) -> bool {
        self.items.contains_key(&(host_id.clone(), item_id.clone()))
    }

    /// Invalidates cached `bot_items` and hydration flags for `bot_ids` (or all Bots on `host_id`
    /// when `bot_ids` is empty) so stale items deleted on the Host (e.g. when a multi-Bot group
    /// channel or connector thread is purged) never linger in Desktop lists or `needs_you_count`
    /// badges while a fresh `bot.item.list` snapshot is being fetched.
    pub fn invalidate_items_for_bots(&mut self, host_id: &HostId, bot_ids: &[BotId]) {
        if bot_ids.is_empty() {
            self.items.retain(|(hid, _), _| hid != host_id);
            self.item_seqs.retain(|(hid, _), _| hid != host_id);
            self.host_items_fetch_seqs.remove(host_id);
            self.bot_items_fetch_seqs
                .retain(|(hid, _), _| hid != host_id);
            self.host_needs_you_fetch_seqs.remove(host_id);
            self.bot_needs_you_fetch_seqs
                .retain(|(hid, _), _| hid != host_id);
            self.host_items_completed_start_seq.remove(host_id);
            self.bot_items_completed_start_seq
                .retain(|(hid, _), _| hid != host_id);
            self.host_needs_you_completed_start_seq.remove(host_id);
            self.bot_needs_you_completed_start_seq
                .retain(|(hid, _), _| hid != host_id);
            self.hydrated_item_hosts.remove(host_id);
            self.hydrated_item_bots.retain(|(hid, _)| hid != host_id);
            return;
        }
        let target: BTreeSet<&BotId> = bot_ids.iter().collect();
        if self.hydrated_item_hosts.remove(host_id) {
            for (hid, bid) in self.bots.keys() {
                if hid == host_id && !target.contains(bid) {
                    self.hydrated_item_bots.insert((hid.clone(), bid.clone()));
                }
            }
        }
        // R8-P2-2: Demote host-wide completed watermarks onto non-invalidated Bots so subsequent
        // hydration/fetches for invalidated Bots can re-populate their surviving items cleanly
        // without dropping them under a stale host-wide watermark.
        if let Some(host_seq) = self.host_items_completed_start_seq.remove(host_id) {
            for (hid, bid) in self.bots.keys() {
                if hid == host_id && !target.contains(bid) {
                    let entry = self
                        .bot_items_completed_start_seq
                        .entry((hid.clone(), bid.clone()))
                        .or_insert(0);
                    *entry = (*entry).max(host_seq);
                }
            }
        }
        if let Some(host_ny_seq) = self.host_needs_you_completed_start_seq.remove(host_id) {
            for (hid, bid) in self.bots.keys() {
                if hid == host_id && !target.contains(bid) {
                    let entry = self
                        .bot_needs_you_completed_start_seq
                        .entry((hid.clone(), bid.clone()))
                        .or_insert(0);
                    *entry = (*entry).max(host_ny_seq);
                }
            }
        }
        for bid in bot_ids {
            self.hydrated_item_bots
                .remove(&(host_id.clone(), bid.clone()));
            self.bot_items_fetch_seqs
                .remove(&(host_id.clone(), bid.clone()));
            self.bot_needs_you_fetch_seqs
                .remove(&(host_id.clone(), bid.clone()));
            self.bot_items_completed_start_seq
                .remove(&(host_id.clone(), bid.clone()));
            self.bot_needs_you_completed_start_seq
                .remove(&(host_id.clone(), bid.clone()));
        }
        let dropped_ids: BTreeSet<BotItemId> = self
            .items
            .iter()
            .filter_map(|((hid, iid), item)| {
                (hid == host_id && target.contains(&item.bot_id)).then_some(iid.clone())
            })
            .collect();
        self.item_seqs
            .retain(|(hid, iid), _| hid != host_id || !dropped_ids.contains(iid));
        self.items
            .retain(|(hid, _), item| hid != host_id || !target.contains(&item.bot_id));
    }

    /// Replaces cached Routines and recent Routine run ledger entries for `(host_id, bot_id)`.
    pub fn set_bot_routines(
        &mut self,
        host_id: &HostId,
        bot_id: &BotId,
        mut result: BotRoutineListResult,
    ) {
        if self.removed_hosts.contains(host_id)
            || !self.bots.contains_key(&(host_id.clone(), bot_id.clone()))
        {
            return;
        }
        let key = (host_id.clone(), bot_id.clone());
        self.routines.insert(key.clone(), result.routines);
        sort_and_cap_routine_runs(&mut result.recent_runs);
        self.routine_runs.insert(key, result.recent_runs);
    }

    /// Updates cached global `ESTOP` status for `host_id`.
    pub fn set_host_estop(&mut self, host_id: &HostId, estop: BotEstopStatus) {
        if self.removed_hosts.contains(host_id) {
            return;
        }
        self.estops.insert(host_id.clone(), estop);
    }

    /// Removes all cached Bot state belonging to `host_id` and records it in `removed_hosts`
    /// until [`Self::set_host_bots`] explicitly re-hydrates that host.
    pub fn remove_host(&mut self, host_id: &HostId) {
        self.removed_hosts.insert(host_id.clone());
        self.bots.retain(|(hid, _), _| hid != host_id);
        self.details.retain(|(hid, _), _| hid != host_id);
        self.tasks.retain(|(hid, _), _| hid != host_id);
        self.items.retain(|(hid, _), _| hid != host_id);
        self.routines.retain(|(hid, _), _| hid != host_id);
        self.routine_runs.retain(|(hid, _), _| hid != host_id);
        self.learnings.retain(|(hid, _), _| hid != host_id);
        self.forgotten_counts.retain(|(hid, _), _| hid != host_id);
        self.last_reviewed_at.retain(|(hid, _), _| hid != host_id);
        self.bot_skills.retain(|(hid, _), _| hid != host_id);
        self.connectors.retain(|(hid, _), _| hid != host_id);
        self.connector_events.retain(|(hid, _), _| hid != host_id);
        self.connector_pairings.retain(|(hid, _), _| hid != host_id);
        let _ = self.webhook_base_urls.remove(host_id);
        self.channels.retain(|(hid, _), _| hid != host_id);
        self.channel_messages.retain(|(hid, _), _| hid != host_id);
        self.channel_dispatches
            .retain(|(hid, _, _, _), _| hid != host_id);
        self.channel_pagination.retain(|(hid, _), _| hid != host_id);
        self.channel_fetched_tail
            .retain(|(hid, _), _| hid != host_id);
        self.channel_history_expanded
            .retain(|(hid, _)| hid != host_id);
        let _ = self.hydrated_channel_hosts.remove(host_id);
        self.live_channel_upserts.retain(|(hid, _)| hid != host_id);
        self.deleted_channel_tombstones
            .retain(|(hid, _)| hid != host_id);
        self.deleted_bot_tombstones
            .retain(|(hid, _)| hid != host_id);
        let _ = self.estops.remove(host_id);
        let _ = self.hydrated_item_hosts.remove(host_id);
        self.hydrated_item_bots.retain(|(hid, _)| hid != host_id);
        self.item_seqs.retain(|(hid, _), _| hid != host_id);
        let _ = self.host_items_fetch_seqs.remove(host_id);
        self.bot_items_fetch_seqs
            .retain(|(hid, _), _| hid != host_id);
        let _ = self.host_needs_you_fetch_seqs.remove(host_id);
        self.bot_needs_you_fetch_seqs
            .retain(|(hid, _), _| hid != host_id);
        let _ = self.host_items_completed_start_seq.remove(host_id);
        self.bot_items_completed_start_seq
            .retain(|(hid, _), _| hid != host_id);
        let _ = self.host_needs_you_completed_start_seq.remove(host_id);
        self.bot_needs_you_completed_start_seq
            .retain(|(hid, _), _| hid != host_id);
    }

    /// Marks `host_id`'s group-channel & item-fetch caches as pending reconnect hydration (e.g.
    /// on disconnect), clearing stale pre-disconnect live upserts, per-item watermarks, and
    /// abandoned in-flight fetch queues so post-reconnect authoritative snapshots drop items
    /// deleted while offline while keeping permanent deleted-channel tombstones.
    pub fn mark_host_channels_pending_hydration(&mut self, host_id: &HostId) {
        let _ = self.hydrated_channel_hosts.remove(host_id);
        self.live_channel_upserts.retain(|(hid, _)| hid != host_id);
        let _ = self.hydrated_item_hosts.remove(host_id);
        self.hydrated_item_bots.retain(|(hid, _)| hid != host_id);
        self.item_seqs.retain(|(hid, _), _| hid != host_id);
        let _ = self.host_items_fetch_seqs.remove(host_id);
        self.bot_items_fetch_seqs
            .retain(|(hid, _), _| hid != host_id);
        let _ = self.host_needs_you_fetch_seqs.remove(host_id);
        self.bot_needs_you_fetch_seqs
            .retain(|(hid, _), _| hid != host_id);
        let _ = self.host_items_completed_start_seq.remove(host_id);
        self.bot_items_completed_start_seq
            .retain(|(hid, _), _| hid != host_id);
        let _ = self.host_needs_you_completed_start_seq.remove(host_id);
        self.bot_needs_you_completed_start_seq
            .retain(|(hid, _), _| hid != host_id);
    }

    /// Records a channel deletion tombstone even when `channel_id` was already evicted from the
    /// local map so a late `BotChannelsLoaded` or `HostHydrated` snapshot can never resurrect it.
    pub fn mark_channel_deleted(&mut self, host_id: &HostId, channel_id: &BotChannelId) {
        let key = (host_id.clone(), channel_id.clone());
        self.channels.remove(&key);
        self.channel_messages.remove(&key);
        self.channel_pagination.remove(&key);
        self.channel_fetched_tail.remove(&key);
        self.channel_history_expanded.remove(&key);
        self.channel_dispatches
            .retain(|(hid, cid, _, _), _| !(hid == host_id && cid == channel_id));
        self.live_channel_upserts.remove(&key);
        if self.deleted_channel_tombstones.len() >= MAX_DELETED_CHANNEL_TOMBSTONES {
            self.deleted_channel_tombstones.pop_first();
        }
        self.deleted_channel_tombstones.insert(key);
    }

    /// Reduces a real-time [`HostEvent`] emitted by `host_id` into multi-host Bots state.
    pub fn apply_event(&mut self, host_id: &HostId, event: &HostEvent) {
        self.apply_event_at(host_id, event, now_utc_millis());
    }

    /// Deterministic variant of [`Self::apply_event`] evaluated at `now_ms`.
    pub fn apply_event_at(&mut self, host_id: &HostId, event: &HostEvent, now_ms: i64) {
        if self.removed_hosts.contains(host_id) {
            return;
        }
        match event {
            HostEvent::BotChanged { bot, removed } => {
                let key = (host_id.clone(), bot.id.clone());
                if *removed {
                    self.prune_bot(host_id, &bot.id);
                } else {
                    if self.deleted_bot_tombstones.contains(&key) {
                        return;
                    }
                    if !self.bots.contains_key(&key) {
                        let prev_bot_ids: Vec<BotId> = self
                            .bots
                            .keys()
                            .filter_map(|(hid, bid)| (hid == host_id).then_some(bid.clone()))
                            .collect();
                        self.demote_host_item_state_for_new_bots(host_id, prev_bot_ids.iter());
                    }
                    if let Some(detail) = self.details.get_mut(&key) {
                        detail.summary = bot.clone();
                    }
                    self.bots.insert(key, bot.clone());
                }
            }
            HostEvent::BotTaskChanged { task } => {
                let key = (host_id.clone(), task.bot_id.clone());
                if self.deleted_bot_tombstones.contains(&key) {
                    return;
                }
                let entry = self.tasks.entry(key).or_default();
                if let Some(existing) = entry.iter_mut().find(|t| t.thread_id == task.thread_id) {
                    let history =
                        merge_topic_history(existing.has_conversation, task.has_conversation);
                    *existing = task.clone();
                    existing.has_conversation = history;
                } else {
                    entry.push(task.clone());
                }
                sort_tasks(entry);
            }
            HostEvent::BotItemChanged { item } => {
                let bot_key = (host_id.clone(), item.bot_id.clone());
                if self.deleted_bot_tombstones.contains(&bot_key) {
                    return;
                }
                let item_key = (host_id.clone(), item.id.clone());
                if let Some(existing) = self.items.get(&item_key)
                    && existing.version > item.version
                {
                    return;
                }
                self.item_mutation_seq = self.item_mutation_seq.saturating_add(1);
                let seq = self.item_mutation_seq;
                self.item_seqs.insert(item_key.clone(), seq);
                let prev = self.items.insert(item_key, item.clone());

                // When this Bot's item list has not yet been hydrated via `bot.item.list`, keep
                // cached `BotSummary::needs_you_count` (and synced `BotDetail.summary`) updated
                // only when the item event is strictly newer than `bot.updated_at`, avoiding
                // double-decrementing after a reconnect `set_host_bots` refresh.
                if !self.is_bot_items_hydrated(host_id, &item.bot_id)
                    && let Some(bot) = self.bots.get_mut(&bot_key)
                    && is_timestamp_newer(&item.updated_at, &bot.updated_at)
                {
                    let was_active = match prev.as_ref() {
                        Some(prev_item) => is_active_needs_you_at(prev_item, now_ms),
                        // An unhydrated item snoozed while still `NeedsYou` was active prior to snooze.
                        None => {
                            item.status == BotItemStatus::NeedsYou
                                && is_item_snoozed_at(item, now_ms)
                        }
                    };
                    let now_active = is_active_needs_you_at(item, now_ms);
                    if was_active && !now_active {
                        bot.needs_you_count = bot.needs_you_count.saturating_sub(1);
                    } else if !was_active && now_active {
                        bot.needs_you_count = bot.needs_you_count.saturating_add(1);
                    }
                    if let Some(detail) = self.details.get_mut(&bot_key) {
                        detail.summary.needs_you_count = bot.needs_you_count;
                    }
                }
            }
            HostEvent::BotRoutineRunChanged { bot_id, run } => {
                let key = (host_id.clone(), bot_id.clone());
                if self.deleted_bot_tombstones.contains(&key) {
                    return;
                }
                let entry = self.routine_runs.entry(key).or_default();
                if let Some(existing) = entry.iter_mut().find(|r| r.id == run.id) {
                    *existing = run.clone();
                } else {
                    entry.push(run.clone());
                }
                sort_and_cap_routine_runs(entry);
            }
            HostEvent::BotEstopChanged { estop } => {
                self.estops.insert(host_id.clone(), estop.clone());
            }
            HostEvent::BotLearningChanged { proposal } => {
                let key = (host_id.clone(), proposal.bot_id.clone());
                if self.deleted_bot_tombstones.contains(&key) {
                    return;
                }
                let entry = self.learnings.entry(key).or_default();
                if let Some(existing) = entry.iter_mut().find(|p| p.id == proposal.id) {
                    *existing = proposal.clone();
                } else {
                    entry.insert(0, proposal.clone());
                }
                entry.sort_by(|a, b| {
                    let a_pend = u8::from(a.status != BotLearningStatus::Pending);
                    let b_pend = u8::from(b.status != BotLearningStatus::Pending);
                    a_pend
                        .cmp(&b_pend)
                        .then_with(|| b.updated_at.cmp(&a.updated_at))
                });
            }
            HostEvent::BotConnectorChanged { connector, removed } => {
                let key = (host_id.clone(), connector.bot_id.clone());
                if !*removed && self.deleted_bot_tombstones.contains(&key) {
                    return;
                }
                let entry = self.connectors.entry(key).or_default();
                if *removed {
                    entry.retain(|c| c.id != connector.id);
                    self.connector_pairings.retain(|(hid, _), req| {
                        !(hid == host_id && req.connector_id == connector.id)
                    });
                } else if let Some(existing) = entry.iter_mut().find(|c| c.id == connector.id) {
                    *existing = connector.clone();
                } else {
                    entry.push(connector.clone());
                }
            }
            HostEvent::BotConnectorPairingChanged { request } => {
                if self
                    .deleted_bot_tombstones
                    .contains(&(host_id.clone(), request.bot_id.clone()))
                {
                    return;
                }
                let key = (host_id.clone(), request.code.clone());
                self.connector_pairings.insert(key, request.clone());
            }
            HostEvent::BotChannelChanged { channel, removed } => {
                let key = (host_id.clone(), channel.id.clone());
                let pre_hydration = !self.hydrated_channel_hosts.contains(host_id);
                if *removed {
                    self.channels.remove(&key);
                    self.channel_messages.remove(&key);
                    self.channel_pagination.remove(&key);
                    self.channel_fetched_tail.remove(&key);
                    self.channel_history_expanded.remove(&key);
                    self.channel_dispatches
                        .retain(|(hid, cid, _, _), _| !(hid == host_id && cid == &channel.id));
                    self.live_channel_upserts.remove(&key);
                    if self.deleted_channel_tombstones.len() >= MAX_DELETED_CHANNEL_TOMBSTONES {
                        self.deleted_channel_tombstones.pop_first();
                    }
                    self.deleted_channel_tombstones.insert(key);
                } else {
                    if self.deleted_channel_tombstones.contains(&key) {
                        return;
                    }
                    let is_stale = self
                        .channels
                        .get(&key)
                        .is_some_and(|existing| is_channel_strictly_newer(existing, channel));
                    if !is_stale {
                        self.channels.insert(key.clone(), channel.clone());
                    }
                    if pre_hydration {
                        self.live_channel_upserts.insert(key);
                    }
                }
            }
            HostEvent::BotChannelMessageAppended { message } => {
                let key = (host_id.clone(), message.channel_id.clone());
                let pre_hydration = !self.hydrated_channel_hosts.contains(host_id);
                if self.deleted_channel_tombstones.contains(&key) {
                    return;
                }
                for d in &message.dispatches {
                    self.merge_channel_dispatch(host_id, d.clone());
                }
                let entry = self.channel_messages.entry(key.clone()).or_default();
                if let Some(existing) = entry.iter_mut().find(|m| m.id == message.id) {
                    for d in &message.dispatches {
                        merge_dispatch_into_vec(&mut existing.dispatches, d.clone());
                    }
                } else {
                    let mut hydrated = message.clone();
                    // Re-attach any early-arriving dispatches already cached for this message.
                    for ((hid, cid, mid, _), d) in &self.channel_dispatches {
                        if hid == host_id && cid == &message.channel_id && mid == &message.id {
                            merge_dispatch_into_vec(&mut hydrated.dispatches, d.clone());
                        }
                    }
                    entry.push(hydrated);
                    entry.sort_by(compare_channel_messages);
                    if entry.len() > MAX_CACHED_CHANNEL_MESSAGES
                        && !self.channel_history_expanded.contains(&key)
                    {
                        let excess = entry.len() - MAX_CACHED_CHANNEL_MESSAGES;
                        entry.drain(0..excess);
                        if let Some(oldest_remaining) = entry.first() {
                            self.channel_pagination
                                .insert(key.clone(), (true, Some(oldest_remaining.id.clone())));
                        }
                    }
                }
                if pre_hydration {
                    self.live_channel_upserts.insert(key);
                }
            }
            HostEvent::BotChannelDispatchChanged { dispatch } => {
                let key = (host_id.clone(), dispatch.channel_id.clone());
                if self.deleted_channel_tombstones.contains(&key) {
                    return;
                }
                self.merge_channel_dispatch(host_id, dispatch.clone());
                if let Some(msgs) = self.channel_messages.get_mut(&key)
                    && let Some(msg) = msgs.iter_mut().find(|m| m.id == dispatch.source_message_id)
                {
                    merge_dispatch_into_vec(&mut msg.dispatches, dispatch.clone());
                }
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // Accessors & Multi-Host Aggregations
    // -----------------------------------------------------------------------

    /// Returns all cached Bots across every connected/cached Host.
    #[must_use]
    pub fn all_bots(&self) -> Vec<&BotSummary> {
        self.bots.values().collect()
    }

    /// Returns all cached Bots belonging to `host_id`.
    #[must_use]
    pub fn bots_for_host(&self, host_id: &HostId) -> Vec<&BotSummary> {
        self.bots
            .iter()
            .filter_map(|((hid, _), bot)| (hid == host_id).then_some(bot))
            .collect()
    }

    /// Fetches a cached [`BotSummary`] for `(host_id, bot_id)`.
    #[must_use]
    pub fn bot(&self, host_id: &HostId, bot_id: &BotId) -> Option<&BotSummary> {
        self.bots.get(&(host_id.clone(), bot_id.clone()))
    }

    /// Fetches cached full [`BotDetail`] for `(host_id, bot_id)`.
    #[must_use]
    pub fn bot_detail(&self, host_id: &HostId, bot_id: &BotId) -> Option<&BotDetail> {
        self.details.get(&(host_id.clone(), bot_id.clone()))
    }

    /// Returns cached side tasks for `(host_id, bot_id)` sorted by `updated_at DESC, thread_id ASC`.
    #[must_use]
    pub fn tasks_for_bot(&self, host_id: &HostId, bot_id: &BotId) -> &[BotTaskSummary] {
        self.tasks
            .get(&(host_id.clone(), bot_id.clone()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Replaces cached learning proposals, forgotten guard count, and last review timestamp for a Bot.
    pub fn set_bot_learnings(
        &mut self,
        host_id: &HostId,
        bot_id: &BotId,
        result: BotLearningListResult,
    ) {
        if self.removed_hosts.contains(host_id)
            || !self.bots.contains_key(&(host_id.clone(), bot_id.clone()))
        {
            return;
        }
        let key = (host_id.clone(), bot_id.clone());
        self.learnings.insert(key.clone(), result.proposals);
        self.forgotten_counts
            .insert(key.clone(), result.forgotten_count);
        if let Some(ts) = result.last_reviewed_at {
            self.last_reviewed_at.insert(key, ts);
        } else {
            self.last_reviewed_at.remove(&key);
        }
    }

    /// Replaces cached Bot-scoped learned skills (`<bot_home>/skills/`).
    pub fn set_bot_skills(
        &mut self,
        host_id: &HostId,
        bot_id: &BotId,
        skills: Vec<BotSkillSummary>,
    ) {
        if self.removed_hosts.contains(host_id)
            || !self.bots.contains_key(&(host_id.clone(), bot_id.clone()))
        {
            return;
        }
        self.bot_skills
            .insert((host_id.clone(), bot_id.clone()), skills);
    }

    #[must_use]
    pub fn learnings_for_bot(&self, host_id: &HostId, bot_id: &BotId) -> &[BotLearningProposal] {
        self.learnings
            .get(&(host_id.clone(), bot_id.clone()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    #[must_use]
    pub fn pending_learning_count_for_bot(&self, host_id: &HostId, bot_id: &BotId) -> usize {
        self.learnings_for_bot(host_id, bot_id)
            .iter()
            .filter(|p| p.status == BotLearningStatus::Pending)
            .count()
    }

    #[must_use]
    pub fn forgotten_memory_count_for_bot(&self, host_id: &HostId, bot_id: &BotId) -> u32 {
        self.forgotten_counts
            .get(&(host_id.clone(), bot_id.clone()))
            .copied()
            .unwrap_or(0)
    }

    #[must_use]
    pub fn last_reviewed_at_for_bot(&self, host_id: &HostId, bot_id: &BotId) -> Option<&str> {
        self.last_reviewed_at
            .get(&(host_id.clone(), bot_id.clone()))
            .map(String::as_str)
    }

    #[must_use]
    pub fn skills_for_bot(&self, host_id: &HostId, bot_id: &BotId) -> &[BotSkillSummary] {
        self.bot_skills
            .get(&(host_id.clone(), bot_id.clone()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Replaces cached external connectors and Host webhook base URL for `(host_id, bot_id)`.
    pub fn set_bot_connectors(
        &mut self,
        host_id: &HostId,
        bot_id: &BotId,
        result: BotConnectorListResult,
    ) {
        if self.removed_hosts.contains(host_id)
            || !self.bots.contains_key(&(host_id.clone(), bot_id.clone()))
        {
            return;
        }
        self.connectors
            .insert((host_id.clone(), bot_id.clone()), result.connectors);
        if let Some(base) = result.webhook_base_url {
            self.webhook_base_urls.insert(host_id.clone(), base);
        } else {
            let _ = self.webhook_base_urls.remove(host_id);
        }
    }

    /// Replaces cached DM pairing requests for `host_id` (optionally scoped to `bot_id`).
    pub fn set_host_pairings(
        &mut self,
        host_id: &HostId,
        bot_id_filter: Option<&BotId>,
        requests: Vec<BotConnectorPairingSummary>,
    ) {
        if self.removed_hosts.contains(host_id) {
            return;
        }
        if let Some(bid) = bot_id_filter
            && self
                .deleted_bot_tombstones
                .contains(&(host_id.clone(), bid.clone()))
        {
            return;
        }
        self.connector_pairings.retain(|(hid, _), req| {
            !(hid == host_id && bot_id_filter.is_none_or(|bid| &req.bot_id == bid))
        });
        for req in requests {
            if bot_id_filter.is_none_or(|bid| &req.bot_id == bid)
                && !self
                    .deleted_bot_tombstones
                    .contains(&(host_id.clone(), req.bot_id.clone()))
            {
                self.connector_pairings
                    .insert((host_id.clone(), req.code.clone()), req);
            }
        }
    }

    /// Returns unexpired pending DM pairing requests for `(host_id, bot_id)`.
    #[must_use]
    pub fn pending_pairings_for_bot(
        &self,
        host_id: &HostId,
        bot_id: &BotId,
    ) -> Vec<&BotConnectorPairingSummary> {
        self.pending_pairings_for_bot_at(host_id, bot_id, now_utc_millis())
    }

    /// Deterministic variant of [`Self::pending_pairings_for_bot`] evaluated at `now_ms`.
    #[must_use]
    pub fn pending_pairings_for_bot_at(
        &self,
        host_id: &HostId,
        bot_id: &BotId,
        now_ms: i64,
    ) -> Vec<&BotConnectorPairingSummary> {
        let mut out: Vec<&BotConnectorPairingSummary> = self
            .connector_pairings
            .iter()
            .filter_map(|((hid, _), req)| {
                (hid == host_id
                    && &req.bot_id == bot_id
                    && is_active_pending_pairing_at(req, now_ms))
                .then_some(req)
            })
            .collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        out
    }

    /// Returns unexpired pending DM pairing requests for a single connector.
    #[must_use]
    pub fn pending_pairings_for_connector(
        &self,
        host_id: &HostId,
        connector_id: &BotConnectorId,
    ) -> Vec<&BotConnectorPairingSummary> {
        self.pending_pairings_for_connector_at(host_id, connector_id, now_utc_millis())
    }

    /// Deterministic variant of [`Self::pending_pairings_for_connector`] evaluated at `now_ms`.
    #[must_use]
    pub fn pending_pairings_for_connector_at(
        &self,
        host_id: &HostId,
        connector_id: &BotConnectorId,
        now_ms: i64,
    ) -> Vec<&BotConnectorPairingSummary> {
        let mut out: Vec<&BotConnectorPairingSummary> = self
            .connector_pairings
            .iter()
            .filter_map(|((hid, _), req)| {
                (hid == host_id
                    && &req.connector_id == connector_id
                    && is_active_pending_pairing_at(req, now_ms))
                .then_some(req)
            })
            .collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        out
    }

    /// Returns all unexpired pending DM pairing requests across every connected Host.
    #[must_use]
    pub fn all_pending_pairings(&self) -> Vec<&BotConnectorPairingSummary> {
        self.all_pending_pairings_at(now_utc_millis())
    }

    /// Deterministic variant of [`Self::all_pending_pairings`] evaluated at `now_ms`.
    #[must_use]
    pub fn all_pending_pairings_at(&self, now_ms: i64) -> Vec<&BotConnectorPairingSummary> {
        let mut out: Vec<&BotConnectorPairingSummary> = self
            .connector_pairings
            .values()
            .filter(|req| is_active_pending_pairing_at(req, now_ms))
            .collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        out
    }

    /// Total unexpired pending DM pairing requests across all Hosts.
    #[must_use]
    pub fn total_pending_pairing_count(&self) -> u32 {
        self.total_pending_pairing_count_at(now_utc_millis())
    }

    /// Deterministic variant of [`Self::total_pending_pairing_count`] evaluated at `now_ms`.
    #[must_use]
    pub fn total_pending_pairing_count_at(&self, now_ms: i64) -> u32 {
        self.connector_pairings
            .values()
            .filter(|req| is_active_pending_pairing_at(req, now_ms))
            .count() as u32
    }

    /// Total pending learning/skill proposals across all Hosts.
    #[must_use]
    pub fn total_pending_learning_count(&self) -> u32 {
        self.learnings
            .values()
            .flat_map(|list| list.iter())
            .filter(|p| p.status == BotLearningStatus::Pending)
            .count() as u32
    }

    /// Replaces cached recent connector events for `(host_id, bot_id)`.
    pub fn set_bot_connector_events(
        &mut self,
        host_id: &HostId,
        bot_id: &BotId,
        events: Vec<BotConnectorEventSummary>,
    ) {
        if self.removed_hosts.contains(host_id)
            || !self.bots.contains_key(&(host_id.clone(), bot_id.clone()))
        {
            return;
        }
        self.connector_events
            .insert((host_id.clone(), bot_id.clone()), events);
    }

    #[must_use]
    pub fn connectors_for_bot(&self, host_id: &HostId, bot_id: &BotId) -> &[BotConnectorSummary] {
        self.connectors
            .get(&(host_id.clone(), bot_id.clone()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    #[must_use]
    pub fn connector_events_for_bot(
        &self,
        host_id: &HostId,
        bot_id: &BotId,
    ) -> &[BotConnectorEventSummary] {
        self.connector_events
            .get(&(host_id.clone(), bot_id.clone()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    #[must_use]
    pub fn webhook_base_url_for_host(&self, host_id: &HostId) -> Option<&str> {
        self.webhook_base_urls.get(host_id).map(String::as_str)
    }

    /// Replaces cached multi-Bot group channels for `host_id` from an explicit `bot.channel.list`
    /// response while refusing to resurrect deleted channels (tombstoned via live or local delete)
    /// or regress strictly newer cached channel summaries.
    pub fn set_host_channels(&mut self, host_id: &HostId, channels: Vec<BotChannelSummary>) {
        self.merge_hydrated_host_channels(host_id, channels);
    }

    /// Merges a startup, reconnect (`HostHydrated`), or explicit (`BotChannelsLoaded`) group-channel
    /// snapshot into `host_id` without clobbering newer live `HostEvent::BotChannelChanged` /
    /// `BotChannelMessageAppended` events:
    /// - Deleted channels (permanently tombstoned by UUID for this Host session) are never
    ///   resurrected even by late out-of-order `BotChannelsLoaded` or `HostHydrated` snapshots.
    /// - Pre-hydration live-created channels (and their messages) are preserved even if absent
    ///   from the snapshot.
    /// - Channels updated live (or with a strictly newer timestamp/count) are not regressed by an
    ///   older snapshot.
    /// - Stale channels from a prior offline session that are absent from the snapshot and were
    ///   not live-upserted during this hydration are cleanly removed.
    pub fn merge_hydrated_host_channels(
        &mut self,
        host_id: &HostId,
        channels: Vec<BotChannelSummary>,
    ) {
        if self.removed_hosts.contains(host_id) {
            return;
        }
        let incoming: BTreeMap<BotChannelId, BotChannelSummary> = channels
            .into_iter()
            .filter(|ch| {
                !self
                    .deleted_channel_tombstones
                    .contains(&(host_id.clone(), ch.id.clone()))
            })
            .map(|ch| (ch.id.clone(), ch))
            .collect();

        self.channels.retain(|(hid, cid), _| {
            hid != host_id
                || incoming.contains_key(cid)
                || self
                    .live_channel_upserts
                    .contains(&(host_id.clone(), cid.clone()))
        });

        for (cid, snap) in incoming {
            let key = (host_id.clone(), cid);
            if self.deleted_channel_tombstones.contains(&key) {
                continue;
            }
            if let Some(existing) = self.channels.get(&key) {
                let keep_existing = if self.live_channel_upserts.contains(&key) {
                    !is_channel_strictly_newer(&snap, existing)
                } else {
                    is_channel_strictly_newer(existing, &snap)
                };
                if keep_existing {
                    continue;
                }
            }
            self.channels.insert(key, snap);
        }

        self.channel_messages.retain(|(hid, cid), _| {
            hid != host_id
                || self.channels.contains_key(&(host_id.clone(), cid.clone()))
                || self
                    .live_channel_upserts
                    .contains(&(host_id.clone(), cid.clone()))
        });
        self.channel_fetched_tail
            .retain(|key, _| self.channel_messages.contains_key(key));

        self.hydrated_channel_hosts.insert(host_id.clone());
        self.live_channel_upserts.retain(|(hid, _)| hid != host_id);
    }

    /// Merges chronological messages for `(host_id, channel_id)` while ignoring tombstoned
    /// channels, preserving newer live-appended messages not yet present in the snapshot, and
    /// capping retained history at [`MAX_CACHED_CHANNEL_MESSAGES`].
    pub fn set_channel_messages(
        &mut self,
        host_id: &HostId,
        channel_id: &BotChannelId,
        messages: Vec<BotChannelMessage>,
    ) {
        self.merge_channel_messages_inner(host_id, channel_id, messages, false, false, None);
    }

    /// Merges a paginated `bot.channel.messages` response (`append_older == false` for initial/refresh
    /// tail fetch; `append_older == true` when loading older history upward via `before_message_id`),
    /// preserving chronological order, avoiding duplicates, and keeping newer dispatch states intact.
    pub fn merge_channel_messages_page(
        &mut self,
        host_id: &HostId,
        channel_id: &BotChannelId,
        messages: Vec<BotChannelMessage>,
        has_more: bool,
        next_before_message_id: Option<BotChannelMessageId>,
        is_older_page: bool,
    ) {
        self.merge_channel_messages_inner(
            host_id,
            channel_id,
            messages,
            is_older_page,
            has_more,
            next_before_message_id,
        );
    }

    fn merge_channel_messages_inner(
        &mut self,
        host_id: &HostId,
        channel_id: &BotChannelId,
        messages: Vec<BotChannelMessage>,
        is_older_page: bool,
        has_more: bool,
        next_before_message_id: Option<BotChannelMessageId>,
    ) {
        if self.removed_hosts.contains(host_id) {
            return;
        }
        let key = (host_id.clone(), channel_id.clone());
        if self.deleted_channel_tombstones.contains(&key) {
            return;
        }
        for msg in &messages {
            for d in &msg.dispatches {
                self.merge_channel_dispatch(host_id, d.clone());
            }
        }
        let existing = self.channel_messages.remove(&key).unwrap_or_default();
        if is_older_page {
            self.channel_history_expanded.insert(key.clone());
        }

        let incoming_oldest = messages
            .iter()
            .min_by(|a, b| compare_channel_messages(a, b));
        let has_older_existing = incoming_oldest.is_some_and(|oldest| {
            existing
                .iter()
                .any(|msg| compare_channel_messages(msg, oldest).is_lt())
        });
        // The oldest message in the new page must overlap the fetched history. Finding it in
        // the live tail alone does not connect older pages. Rowids are shared across channels.
        let oldest_in_cache =
            incoming_oldest.and_then(|oldest| existing.iter().find(|msg| msg.id == oldest.id));
        let fetched_tail = self
            .channel_fetched_tail
            .get(&key)
            .and_then(|id| existing.iter().find(|msg| &msg.id == id));
        let older_is_contiguous = oldest_in_cache
            .zip(fetched_tail)
            .is_some_and(|(overlap, tail)| !compare_channel_messages(overlap, tail).is_gt());
        let disjoint_reconnect_gap =
            !is_older_page && has_older_existing && !older_is_contiguous && has_more;
        if !is_older_page {
            if let Some(newest) = messages
                .iter()
                .max_by(|a, b| compare_channel_messages(a, b))
            {
                self.channel_fetched_tail
                    .insert(key.clone(), newest.id.clone());
            } else {
                self.channel_fetched_tail.remove(&key);
            }
        }
        if disjoint_reconnect_gap {
            self.channel_history_expanded.remove(&key);
        }

        let kept_existing: Vec<BotChannelMessage> = if disjoint_reconnect_gap {
            existing
                .into_iter()
                .filter(|old| {
                    incoming_oldest.is_some_and(|oldest| {
                        compare_channel_messages(old, oldest) != std::cmp::Ordering::Less
                    })
                })
                .collect()
        } else {
            existing
        };

        let existing_had_older =
            !is_older_page && !disjoint_reconnect_gap && has_older_existing && older_is_contiguous;

        let mut by_id: BTreeMap<String, BotChannelMessage> = BTreeMap::new();
        for mut msg in kept_existing {
            for d in &msg.dispatches {
                self.merge_channel_dispatch(host_id, d.clone());
            }
            // Keep existing messages in map first; incoming snapshot updates them while merging dispatches.
            msg.dispatches =
                self.dispatches_for_message_vec(host_id, channel_id, &msg.id, msg.dispatches);
            by_id.insert(msg.id.0.clone(), msg);
        }
        for mut msg in messages {
            msg.dispatches =
                self.dispatches_for_message_vec(host_id, channel_id, &msg.id, msg.dispatches);
            by_id.insert(msg.id.0.clone(), msg);
        }
        let mut merged: Vec<BotChannelMessage> = by_id.into_values().collect();
        merged.sort_by(compare_channel_messages);

        let mut trimmed_older = false;
        let preserve_expanded =
            is_older_page || existing_had_older || self.channel_history_expanded.contains(&key);
        if !preserve_expanded && merged.len() > MAX_CACHED_CHANNEL_MESSAGES {
            let excess = merged.len() - MAX_CACHED_CHANNEL_MESSAGES;
            merged.drain(0..excess);
            trimmed_older = true;
        }
        let oldest_merged_id = merged.first().map(|m| m.id.clone());
        self.channel_messages.insert(key.clone(), merged);
        if trimmed_older {
            self.channel_pagination
                .insert(key, (true, oldest_merged_id));
        } else if is_older_page || disjoint_reconnect_gap || !existing_had_older {
            self.channel_pagination
                .insert(key, (has_more, next_before_message_id));
        }
    }

    fn merge_channel_dispatch(&mut self, host_id: &HostId, incoming: BotChannelDispatch) {
        let dkey = (
            host_id.clone(),
            incoming.channel_id.clone(),
            incoming.source_message_id.clone(),
            incoming.bot_id.clone(),
        );
        if let Some(existing) = self.channel_dispatches.get(&dkey)
            && !should_replace_dispatch(existing, &incoming)
        {
            return;
        }
        self.channel_dispatches.insert(dkey, incoming);
    }

    fn dispatches_for_message_vec(
        &self,
        host_id: &HostId,
        channel_id: &BotChannelId,
        message_id: &BotChannelMessageId,
        mut seed: Vec<BotChannelDispatch>,
    ) -> Vec<BotChannelDispatch> {
        for ((hid, cid, mid, _), d) in &self.channel_dispatches {
            if hid == host_id && cid == channel_id && mid == message_id {
                merge_dispatch_into_vec(&mut seed, d.clone());
            }
        }
        seed
    }

    /// Returns whether older messages exist above the currently cached page for `(host_id, channel_id)`.
    #[must_use]
    pub fn channel_has_more(&self, host_id: &HostId, channel_id: &BotChannelId) -> bool {
        self.channel_pagination
            .get(&(host_id.clone(), channel_id.clone()))
            .is_some_and(|(more, _)| *more)
    }

    /// Returns the `before_message_id` cursor for loading the next older page in `(host_id, channel_id)`.
    #[must_use]
    pub fn channel_next_before_message_id(
        &self,
        host_id: &HostId,
        channel_id: &BotChannelId,
    ) -> Option<&BotChannelMessageId> {
        self.channel_pagination
            .get(&(host_id.clone(), channel_id.clone()))
            .and_then(|(more, cursor)| {
                if *more {
                    cursor.as_ref().or_else(|| {
                        self.channel_messages
                            .get(&(host_id.clone(), channel_id.clone()))
                            .and_then(|msgs| msgs.first().map(|m| &m.id))
                    })
                } else {
                    None
                }
            })
    }

    /// Returns all currently active (`queued` or `running`) durable dispatches for `(host_id, channel_id)`.
    #[must_use]
    pub fn active_channel_dispatches(
        &self,
        host_id: &HostId,
        channel_id: &BotChannelId,
    ) -> Vec<&BotChannelDispatch> {
        self.channel_dispatches
            .iter()
            .filter_map(|((hid, cid, _, _), d)| {
                (hid == host_id
                    && cid == channel_id
                    && matches!(
                        d.status,
                        BotChannelDispatchStatus::Queued | BotChannelDispatchStatus::Running
                    ))
                .then_some(d)
            })
            .collect()
    }

    /// Returns all cached multi-Bot group channels across every connected Host, sorted by recent activity.
    #[must_use]
    pub fn all_channels(&self) -> Vec<&BotChannelSummary> {
        let mut out: Vec<&BotChannelSummary> = self.channels.values().collect();
        out.sort_by(|a, b| {
            let a_ts = a.last_message_at.as_deref().unwrap_or(&a.updated_at);
            let b_ts = b.last_message_at.as_deref().unwrap_or(&b.updated_at);
            b_ts.cmp(a_ts).then_with(|| a.name.cmp(&b.name))
        });
        out
    }

    #[must_use]
    pub fn channel(
        &self,
        host_id: &HostId,
        channel_id: &BotChannelId,
    ) -> Option<&BotChannelSummary> {
        self.channels.get(&(host_id.clone(), channel_id.clone()))
    }

    #[must_use]
    pub fn channel_messages(
        &self,
        host_id: &HostId,
        channel_id: &BotChannelId,
    ) -> &[BotChannelMessage] {
        self.channel_messages
            .get(&(host_id.clone(), channel_id.clone()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Returns all cached work items belonging to `(host_id, bot_id)`.
    #[must_use]
    pub fn items_for_bot(&self, host_id: &HostId, bot_id: &BotId) -> Vec<&BotItemSummary> {
        let mut out: Vec<&BotItemSummary> = self
            .items
            .iter()
            .filter_map(|((hid, _), item)| {
                (hid == host_id && &item.bot_id == bot_id).then_some(item)
            })
            .collect();
        sort_item_refs(&mut out);
        out
    }

    /// Returns all active unsnoozed `NeedsYou` work items aggregated across every Host.
    #[must_use]
    pub fn all_needs_you_items(&self) -> Vec<&BotItemSummary> {
        self.all_needs_you_items_at(now_utc_millis())
    }

    /// Deterministic variant of [`Self::all_needs_you_items`] evaluated at `now_ms`.
    #[must_use]
    pub fn all_needs_you_items_at(&self, now_ms: i64) -> Vec<&BotItemSummary> {
        let mut out: Vec<&BotItemSummary> = self
            .items
            .values()
            .filter(|item| is_active_needs_you_at(item, now_ms))
            .collect();
        sort_item_refs(&mut out);
        out
    }

    /// Returns cached Routines for `(host_id, bot_id)`.
    #[must_use]
    pub fn routines_for_bot(&self, host_id: &HostId, bot_id: &BotId) -> &[BotRoutineSummary] {
        self.routines
            .get(&(host_id.clone(), bot_id.clone()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Returns cached recent Routine execution ledger rows for `(host_id, bot_id)`, sorted by
    /// `started_at DESC` and capped at [`MAX_CACHED_ROUTINE_RUNS_PER_BOT`].
    #[must_use]
    pub fn routine_runs_for_bot(
        &self,
        host_id: &HostId,
        bot_id: &BotId,
    ) -> &[BotRoutineRunSummary] {
        self.routine_runs
            .get(&(host_id.clone(), bot_id.clone()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Returns cached global `ESTOP` status for `host_id`.
    #[must_use]
    pub fn estop_for_host(&self, host_id: &HostId) -> Option<&BotEstopStatus> {
        self.estops.get(host_id)
    }

    /// Returns `true` if any known Host currently has global `ESTOP` engaged.
    #[must_use]
    pub fn any_host_estop_engaged(&self) -> bool {
        self.estops.values().any(|status| status.engaged)
    }

    /// Computes active unsnoozed `NeedsYou` work item count for a single `(host_id, bot_id)`,
    /// using hydrated `items` when loaded for that host or Bot and falling back to
    /// `bot.needs_you_count` before `bot.item.list` hydration.
    #[must_use]
    pub fn bot_needs_you_count(&self, host_id: &HostId, bot_id: &BotId) -> u32 {
        self.bot_needs_you_count_at(host_id, bot_id, now_utc_millis())
    }

    /// Deterministic variant of [`Self::bot_needs_you_count`] evaluated at `now_ms`.
    #[must_use]
    pub fn bot_needs_you_count_at(&self, host_id: &HostId, bot_id: &BotId, now_ms: i64) -> u32 {
        if self.is_bot_items_hydrated(host_id, bot_id) {
            self.items
                .iter()
                .filter(|((hid, _), item)| {
                    hid == host_id && &item.bot_id == bot_id && is_active_needs_you_at(item, now_ms)
                })
                .count() as u32
        } else {
            self.bots
                .get(&(host_id.clone(), bot_id.clone()))
                .map_or(0, |bot| bot.needs_you_count)
        }
    }

    /// Computes aggregate unsnoozed `NeedsYou` work item count across every Host, using hydrated
    /// `items` for each Bot whose items have been loaded and falling back to `bot.needs_you_count`
    /// before `bot.item.list` hydration.
    #[must_use]
    pub fn total_needs_you_count(&self) -> u32 {
        self.total_needs_you_count_at(now_utc_millis())
    }

    /// Deterministic variant of [`Self::total_needs_you_count`] evaluated at `now_ms`.
    #[must_use]
    pub fn total_needs_you_count_at(&self, now_ms: i64) -> u32 {
        let mut active_by_bot: BTreeMap<(&HostId, &BotId), u32> = BTreeMap::new();
        for ((hid, _), item) in &self.items {
            if is_active_needs_you_at(item, now_ms) {
                let counter = active_by_bot.entry((hid, &item.bot_id)).or_insert(0);
                *counter = counter.saturating_add(1);
            }
        }

        let mut total = 0u32;
        for ((hid, bid), bot) in &self.bots {
            let item_count = active_by_bot.remove(&(hid, bid)).unwrap_or(0);
            let bot_count = if self.is_bot_items_hydrated(hid, bid) {
                item_count
            } else {
                bot.needs_you_count
            };
            total = total.saturating_add(bot_count);
        }

        // Include any active `NeedsYou` items whose Bot summary has not yet been hydrated.
        for remaining in active_by_bot.values() {
            total = total.saturating_add(*remaining);
        }

        total
    }

    /// Returns `true` when `host_id` currently holds an authoritative host-wide `bot.item.list`
    /// snapshot (cleared when any Bot's items are invalidated or before host-wide hydration).
    #[must_use]
    pub fn is_host_items_hydrated(&self, host_id: &HostId) -> bool {
        self.hydrated_item_hosts.contains(host_id)
    }

    fn is_bot_items_hydrated(&self, host_id: &HostId, bot_id: &BotId) -> bool {
        self.hydrated_item_hosts.contains(host_id)
            || self
                .hydrated_item_bots
                .contains(&(host_id.clone(), bot_id.clone()))
    }
}

/// Extension trait providing strongly-typed async Pigcode Bots & Desktop Activity JSON-RPC 2.0
/// calls over any [`HostRpcCaller`] (local embedded desktop kernel or remote Noise IK session).
pub trait BotRpcExt: HostRpcCaller {
    fn call_bot_typed<'a, P, R>(
        &'a self,
        method: &'a str,
        params: &'a P,
    ) -> ClientRpcFuture<'a, Result<R, Self::Error>>
    where
        P: Serialize + Sync,
        R: DeserializeOwned + Send + 'static,
    {
        Box::pin(async move {
            let encoded = serde_json::to_value(params)?;
            let raw = self.call_json_rpc(method, Some(encoded)).await?;
            Ok(serde_json::from_value(raw)?)
        })
    }

    fn bot_list<'a>(
        &'a self,
        params: &'a BotListParams,
    ) -> ClientRpcFuture<'a, Result<BotListResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_LIST, params)
    }

    fn bot_get<'a>(
        &'a self,
        params: &'a BotGetParams,
    ) -> ClientRpcFuture<'a, Result<BotGetResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_GET, params)
    }

    fn bot_create<'a>(
        &'a self,
        params: &'a BotCreateParams,
    ) -> ClientRpcFuture<'a, Result<BotCreateResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_CREATE, params)
    }

    fn bot_update<'a>(
        &'a self,
        params: &'a BotUpdateParams,
    ) -> ClientRpcFuture<'a, Result<BotUpdateResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_UPDATE, params)
    }

    fn bot_delete<'a>(
        &'a self,
        params: &'a BotDeleteParams,
    ) -> ClientRpcFuture<'a, Result<BotDeleteResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_DELETE, params)
    }

    fn bot_soul_read<'a>(
        &'a self,
        params: &'a BotDocReadParams,
    ) -> ClientRpcFuture<'a, Result<BotDocReadResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_SOUL_READ, params)
    }

    fn bot_soul_write<'a>(
        &'a self,
        params: &'a BotDocWriteParams,
    ) -> ClientRpcFuture<'a, Result<BotDocWriteResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_SOUL_WRITE, params)
    }

    fn bot_memory_read<'a>(
        &'a self,
        params: &'a BotDocReadParams,
    ) -> ClientRpcFuture<'a, Result<BotDocReadResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_MEMORY_READ, params)
    }

    fn bot_memory_write<'a>(
        &'a self,
        params: &'a BotDocWriteParams,
    ) -> ClientRpcFuture<'a, Result<BotDocWriteResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_MEMORY_WRITE, params)
    }

    fn bot_task_list<'a>(
        &'a self,
        params: &'a BotTaskListParams,
    ) -> ClientRpcFuture<'a, Result<BotTaskListResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_TASK_LIST, params)
    }

    fn bot_task_create<'a>(
        &'a self,
        params: &'a BotTaskCreateParams,
    ) -> ClientRpcFuture<'a, Result<BotTaskCreateResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_TASK_CREATE, params)
    }

    fn bot_task_archive<'a>(
        &'a self,
        params: &'a BotTaskArchiveParams,
    ) -> ClientRpcFuture<'a, Result<BotTaskArchiveResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_TASK_ARCHIVE, params)
    }

    fn bot_item_list<'a>(
        &'a self,
        params: &'a BotItemListParams,
    ) -> ClientRpcFuture<'a, Result<BotItemListResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_ITEM_LIST, params)
    }

    fn bot_item_answer<'a>(
        &'a self,
        params: &'a BotItemAnswerParams,
    ) -> ClientRpcFuture<'a, Result<BotItemAnswerResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_ITEM_ANSWER, params)
    }

    fn bot_item_snooze<'a>(
        &'a self,
        params: &'a BotItemSnoozeParams,
    ) -> ClientRpcFuture<'a, Result<BotItemSnoozeResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_ITEM_SNOOZE, params)
    }

    fn bot_routine_list<'a>(
        &'a self,
        params: &'a BotRoutineListParams,
    ) -> ClientRpcFuture<'a, Result<BotRoutineListResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_ROUTINE_LIST, params)
    }

    fn bot_routine_upsert<'a>(
        &'a self,
        params: &'a BotRoutineUpsertParams,
    ) -> ClientRpcFuture<'a, Result<BotRoutineUpsertResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_ROUTINE_UPSERT, params)
    }

    fn bot_routine_toggle<'a>(
        &'a self,
        params: &'a BotRoutineToggleParams,
    ) -> ClientRpcFuture<'a, Result<BotRoutineToggleResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_ROUTINE_TOGGLE, params)
    }

    fn bot_routine_run_now<'a>(
        &'a self,
        params: &'a BotRoutineIdParams,
    ) -> ClientRpcFuture<'a, Result<BotRoutineRunNowResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_ROUTINE_RUN_NOW, params)
    }

    fn bot_routine_delete<'a>(
        &'a self,
        params: &'a BotRoutineIdParams,
    ) -> ClientRpcFuture<'a, Result<BotRoutineDeleteResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_ROUTINE_DELETE, params)
    }

    fn bot_estop_get<'a>(&'a self) -> ClientRpcFuture<'a, Result<BotEstopStatus, Self::Error>> {
        Box::pin(async move {
            let raw = self
                .call_json_rpc(shared::BOT_ESTOP_GET, Some(serde_json::json!({})))
                .await?;
            Ok(serde_json::from_value(raw)?)
        })
    }

    fn bot_estop_set<'a>(
        &'a self,
        params: &'a BotEstopSetParams,
    ) -> ClientRpcFuture<'a, Result<BotEstopStatus, Self::Error>> {
        self.call_bot_typed(shared::BOT_ESTOP_SET, params)
    }

    fn host_desktop_activity<'a>(
        &'a self,
        params: &'a HostDesktopActivityParams,
    ) -> ClientRpcFuture<'a, Result<HostDesktopActivityResult, Self::Error>> {
        self.call_bot_typed(desktop_only::HOST_DESKTOP_ACTIVITY, params)
    }

    fn bot_learning_list<'a>(
        &'a self,
        params: &'a BotLearningListParams,
    ) -> ClientRpcFuture<'a, Result<BotLearningListResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_LEARNING_LIST, params)
    }

    fn bot_learning_review<'a>(
        &'a self,
        params: &'a BotLearningReviewParams,
    ) -> ClientRpcFuture<'a, Result<BotLearningReviewResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_LEARNING_REVIEW, params)
    }

    fn bot_learning_decide<'a>(
        &'a self,
        params: &'a BotLearningDecideParams,
    ) -> ClientRpcFuture<'a, Result<BotLearningDecideResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_LEARNING_DECIDE, params)
    }

    fn bot_learning_clear_guards<'a>(
        &'a self,
        params: &'a BotLearningClearGuardsParams,
    ) -> ClientRpcFuture<'a, Result<BotLearningClearGuardsResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_LEARNING_CLEAR_GUARDS, params)
    }

    fn bot_skill_list<'a>(
        &'a self,
        params: &'a BotSkillListParams,
    ) -> ClientRpcFuture<'a, Result<BotSkillListResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_SKILL_LIST, params)
    }

    fn bot_skill_delete<'a>(
        &'a self,
        params: &'a BotSkillDeleteParams,
    ) -> ClientRpcFuture<'a, Result<BotSkillDeleteResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_SKILL_DELETE, params)
    }

    fn bot_connector_list<'a>(
        &'a self,
        params: &'a BotConnectorListParams,
    ) -> ClientRpcFuture<'a, Result<BotConnectorListResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_CONNECTOR_LIST, params)
    }

    fn bot_connector_upsert<'a>(
        &'a self,
        params: &'a BotConnectorUpsertParams,
    ) -> ClientRpcFuture<'a, Result<BotConnectorUpsertResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_CONNECTOR_UPSERT, params)
    }

    fn bot_connector_delete<'a>(
        &'a self,
        params: &'a BotConnectorDeleteParams,
    ) -> ClientRpcFuture<'a, Result<BotConnectorDeleteResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_CONNECTOR_DELETE, params)
    }

    fn bot_connector_test<'a>(
        &'a self,
        params: &'a BotConnectorTestParams,
    ) -> ClientRpcFuture<'a, Result<BotConnectorTestResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_CONNECTOR_TEST, params)
    }

    fn bot_connector_events<'a>(
        &'a self,
        params: &'a BotConnectorEventsParams,
    ) -> ClientRpcFuture<'a, Result<BotConnectorEventsResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_CONNECTOR_EVENTS, params)
    }

    fn bot_connector_dispatch_inbound<'a>(
        &'a self,
        params: &'a BotConnectorDispatchInboundParams,
    ) -> ClientRpcFuture<'a, Result<BotConnectorDispatchInboundResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_CONNECTOR_DISPATCH_INBOUND, params)
    }

    fn bot_connector_pairing_list<'a>(
        &'a self,
        params: &'a BotConnectorPairingListParams,
    ) -> ClientRpcFuture<'a, Result<BotConnectorPairingListResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_CONNECTOR_PAIRING_LIST, params)
    }

    fn bot_connector_pairing_resolve<'a>(
        &'a self,
        params: &'a BotConnectorPairingResolveParams,
    ) -> ClientRpcFuture<'a, Result<BotConnectorPairingResolveResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_CONNECTOR_PAIRING_RESOLVE, params)
    }

    fn bot_channel_list<'a>(
        &'a self,
        params: &'a BotChannelListParams,
    ) -> ClientRpcFuture<'a, Result<BotChannelListResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_CHANNEL_LIST, params)
    }

    fn bot_channel_create<'a>(
        &'a self,
        params: &'a BotChannelCreateParams,
    ) -> ClientRpcFuture<'a, Result<BotChannelCreateResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_CHANNEL_CREATE, params)
    }

    fn bot_channel_update<'a>(
        &'a self,
        params: &'a BotChannelUpdateParams,
    ) -> ClientRpcFuture<'a, Result<BotChannelUpdateResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_CHANNEL_UPDATE, params)
    }

    fn bot_channel_delete<'a>(
        &'a self,
        params: &'a BotChannelDeleteParams,
    ) -> ClientRpcFuture<'a, Result<BotChannelDeleteResult, Self::Error>> {
        self.call_bot_typed(desktop_only::BOT_CHANNEL_DELETE, params)
    }

    fn bot_channel_messages<'a>(
        &'a self,
        params: &'a BotChannelMessagesParams,
    ) -> ClientRpcFuture<'a, Result<BotChannelMessagesResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_CHANNEL_MESSAGES, params)
    }

    fn bot_channel_send<'a>(
        &'a self,
        params: &'a BotChannelSendParams,
    ) -> ClientRpcFuture<'a, Result<BotChannelSendResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_CHANNEL_SEND, params)
    }

    fn bot_channel_retry<'a>(
        &'a self,
        params: &'a BotChannelRetryParams,
    ) -> ClientRpcFuture<'a, Result<BotChannelRetryResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_CHANNEL_RETRY, params)
    }

    fn bot_topic_new<'a>(
        &'a self,
        params: &'a BotTopicNewParams,
    ) -> ClientRpcFuture<'a, Result<BotTopicNewResult, Self::Error>> {
        self.call_bot_typed(shared::BOT_TOPIC_NEW, params)
    }
}

fn should_replace_dispatch(existing: &BotChannelDispatch, incoming: &BotChannelDispatch) -> bool {
    if let Some((existing_attempt, incoming_attempt)) = existing.attempt.zip(incoming.attempt)
        && existing_attempt != incoming_attempt
    {
        return incoming_attempt > existing_attempt;
    }
    if (existing.attempt.is_some() && existing.attempt == incoming.attempt)
        || (existing.run_id.is_some() && existing.run_id == incoming.run_id)
    {
        if existing.status.is_terminal() && !incoming.status.is_terminal() {
            return false;
        }
        if !existing.status.is_terminal() && incoming.status.is_terminal() {
            return true;
        }
    }
    !is_timestamp_newer(&existing.updated_at, &incoming.updated_at)
}

fn merge_dispatch_into_vec(list: &mut Vec<BotChannelDispatch>, incoming: BotChannelDispatch) {
    if let Some(existing) = list.iter_mut().find(|d| d.bot_id == incoming.bot_id) {
        if should_replace_dispatch(existing, &incoming) {
            *existing = incoming;
        }
    } else {
        list.push(incoming);
    }
}

impl<T: HostRpcCaller + ?Sized> BotRpcExt for T {}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Mutex;

    use pigcode_protocol::bots::{
        BotAvatarConfig, BotCodeWorktreeMode, BotExternalActionPolicy, BotItemQuestion,
        BotMemoryMode, BotNotifyPolicy, BotPermissionLevel, BotRoutineId, BotRoutineMissedPolicy,
        BotRoutineRunId, BotRoutineRunStatus, BotRoutineSessionMode, BotRoutineTriggerKind,
        BotTaskState, BotUnattendedPolicy,
    };
    use pigcode_protocol::{HostSummary, PROTOCOL_VERSION, ThreadId};
    use serde_json::{Value, json};

    use crate::ClientStore;

    fn sample_bot(host_id: &HostId, bot_id: &str, name: &str, needs_you: u32) -> BotSummary {
        BotSummary {
            id: BotId(bot_id.to_owned()),
            host_id: host_id.clone(),
            slug: name.to_ascii_lowercase().replace(' ', "-"),
            name: name.to_owned(),
            title: "Ops".to_owned(),
            description: "Autonomous assistant".to_owned(),
            avatar: BotAvatarConfig::default(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            default_model_id: None,
            home_thread_id: Some(ThreadId(format!("th_home_{bot_id}"))),
            permission_level: BotPermissionLevel::Workspace,
            paused: false,
            needs_you_count: needs_you,
            active_task_count: 0,
            main_unread: false,
            side_unread_dot: false,
            last_preview: None,
            updated_at: "2026-12-05T10:00:00.000Z".to_owned(),
        }
    }

    fn sample_detail(summary: BotSummary) -> BotDetail {
        BotDetail {
            summary,
            default_effort: None,
            backup_models: Vec::new(),
            linked_project_ids: Vec::new(),
            excluded_folders: vec!["/secret".to_owned()],
            external_action_policy: BotExternalActionPolicy::Ask,
            unattended_policy: BotUnattendedPolicy::ParkNeedsYou,
            code_task_worktree_mode: BotCodeWorktreeMode::Auto,
            max_concurrent_tasks: 4,
            memory_mode: BotMemoryMode::Auto,
            tool_grants: None,
            notify_policy: BotNotifyPolicy::default(),
            created_at: "2026-12-05T09:00:00.000Z".to_owned(),
        }
    }

    fn sample_item(
        host_id: &HostId,
        bot_id: &str,
        item_id: &str,
        number: u32,
        status: BotItemStatus,
        snoozed_until: Option<&str>,
    ) -> BotItemSummary {
        BotItemSummary {
            id: BotItemId(item_id.to_owned()),
            bot_id: BotId(bot_id.to_owned()),
            host_id: host_id.clone(),
            number,
            title: format!("Item #{number}"),
            description: String::new(),
            status,
            source: "bot".to_owned(),
            thread_id: None,
            question: Some(BotItemQuestion {
                prompt: "Approve deploy?".to_owned(),
                options: vec!["Yes".to_owned(), "No".to_owned()],
                recommended_index: Some(0),
                allow_free_text: true,
            }),
            wait_reason: None,
            close_note: None,
            snoozed_until: snoozed_until.map(ToOwned::to_owned),
            version: 1,
            created_at: "2026-12-05T10:00:00.000Z".to_owned(),
            updated_at: "2026-12-05T10:05:00.000Z".to_owned(),
        }
    }

    fn sample_task(
        host_id: &HostId,
        bot_id: &str,
        thread_id: &str,
        state: BotTaskState,
        updated_at: &str,
    ) -> BotTaskSummary {
        BotTaskSummary {
            thread_id: ThreadId(thread_id.to_owned()),
            bot_id: BotId(bot_id.to_owned()),
            host_id: host_id.clone(),
            title: format!("Task {thread_id}"),
            state,
            hold_reason: None,
            project_id: None,
            worktree_id: None,
            routine_id: None,
            is_archived_topic: false,
            has_conversation: Some(true),
            unread: false,
            updated_at: updated_at.to_owned(),
        }
    }

    fn sample_routine_run(run_id: &str, started_at: &str) -> BotRoutineRunSummary {
        BotRoutineRunSummary {
            id: BotRoutineRunId(run_id.to_owned()),
            routine_id: BotRoutineId("rtn_1".to_owned()),
            scheduled_instant: started_at.to_owned(),
            run_id: None,
            status: BotRoutineRunStatus::QuietOk,
            summary: Some("all clear".to_owned()),
            started_at: started_at.to_owned(),
            finished_at: Some(started_at.to_owned()),
        }
    }

    #[test]
    fn multi_host_identical_bot_ids_never_collide_and_remove_host_cleans_up() {
        let local = HostId("local".to_owned());
        let remote = HostId("remote_nas".to_owned());
        let shared_bot_id = BotId("bot_shared".to_owned());

        let mut store = ClientStore::new();
        store.register_host(HostSummary {
            id: local.clone(),
            name: "Mac Studio".to_owned(),
            is_local: true,
            protocol_version: PROTOCOL_VERSION,
        });
        store.register_host(HostSummary {
            id: remote.clone(),
            name: "Remote NAS".to_owned(),
            is_local: false,
            protocol_version: PROTOCOL_VERSION,
        });

        store.bots_mut().set_host_bots(
            &local,
            BotListResult {
                bots: vec![sample_bot(&local, "bot_shared", "Local Watcher", 2)],
                estop: BotEstopStatus {
                    engaged: false,
                    reason: None,
                    updated_at: None,
                },
            },
        );
        store.bots_mut().set_host_bots(
            &remote,
            BotListResult {
                bots: vec![sample_bot(&remote, "bot_shared", "NAS Watcher", 3)],
                estop: BotEstopStatus {
                    engaged: true,
                    reason: Some("maintenance".to_owned()),
                    updated_at: Some("2026-12-05T11:00:00.000Z".to_owned()),
                },
            },
        );

        assert_eq!(store.bots().all_bots().len(), 2);
        assert_eq!(
            store.bots().bot(&local, &shared_bot_id).unwrap().name,
            "Local Watcher"
        );
        assert_eq!(
            store.bots().bot(&remote, &shared_bot_id).unwrap().name,
            "NAS Watcher"
        );
        assert_eq!(store.bots().bots_for_host(&local).len(), 1);
        assert_eq!(store.bots().bots_for_host(&remote).len(), 1);
        assert!(store.bots().any_host_estop_engaged());
        assert_eq!(store.bots().total_needs_you_count(), 5);

        // Removing remote host purges ONLY remote Bots, ESTOP, and items while keeping local intact.
        store.remove_host(&remote);
        assert_eq!(store.bots().all_bots().len(), 1);
        assert!(store.bots().bot(&remote, &shared_bot_id).is_none());
        assert!(store.bots().bot(&local, &shared_bot_id).is_some());
        assert!(!store.bots().any_host_estop_engaged());
        assert_eq!(store.bots().total_needs_you_count(), 2);

        // `set_host_bots` with an updated list prunes stale details/tasks/items/routines for removed bots.
        store.bots_mut().set_bot_detail(
            &local,
            sample_detail(sample_bot(&local, "bot_shared", "Local Watcher", 2)),
        );
        store.bots_mut().set_bot_tasks(
            &local,
            &shared_bot_id,
            vec![sample_task(
                &local,
                "bot_shared",
                "th_1",
                BotTaskState::Idle,
                "2026-12-05T10:00:00.000Z",
            )],
        );
        store.bots_mut().set_host_items(
            &local,
            Some(&shared_bot_id),
            vec![sample_item(
                &local,
                "bot_shared",
                "item_1",
                1,
                BotItemStatus::NeedsYou,
                None,
            )],
        );
        store.bots_mut().set_host_bots(
            &local,
            BotListResult {
                bots: Vec::new(),
                estop: BotEstopStatus::default(),
            },
        );
        assert!(store.bots().bot_detail(&local, &shared_bot_id).is_none());
        assert!(
            store
                .bots()
                .tasks_for_bot(&local, &shared_bot_id)
                .is_empty()
        );
        assert!(
            store
                .bots()
                .items_for_bot(&local, &shared_bot_id)
                .is_empty()
        );
        assert_eq!(store.bots().total_needs_you_count(), 0);
    }

    #[test]
    fn needs_you_count_aggregates_hydrated_snoozed_fallback_and_transitions() {
        let local = HostId("local".to_owned());
        let remote = HostId("remote_nas".to_owned());
        let now_ms = parse_rfc3339_millis("2026-12-05T12:00:00.000Z").expect("now_ms");

        let mut state = BotsState::new();
        state.set_host_bots(
            &local,
            BotListResult {
                bots: vec![
                    sample_bot(&local, "bot_a", "Alpha", 2),
                    sample_bot(&local, "bot_b", "Beta", 1),
                ],
                estop: BotEstopStatus::default(),
            },
        );
        state.set_host_bots(
            &remote,
            BotListResult {
                bots: vec![sample_bot(&remote, "bot_r", "Remote", 4)],
                estop: BotEstopStatus::default(),
            },
        );

        // Before `bot.item.list` hydration, fallback sums `BotSummary::needs_you_count` (2 + 1 + 4 = 7).
        assert_eq!(state.total_needs_you_count_at(now_ms), 7);

        // Hydrate items for `bot_a` on `local`: 1 active, 1 snoozed in future, 1 expired snooze -> 2 active.
        state.set_host_items(
            &local,
            Some(&BotId("bot_a".to_owned())),
            vec![
                sample_item(&local, "bot_a", "item_1", 1, BotItemStatus::NeedsYou, None),
                sample_item(
                    &local,
                    "bot_a",
                    "item_2",
                    2,
                    BotItemStatus::NeedsYou,
                    Some("2026-12-05T13:00:00.000Z"),
                ),
                sample_item(
                    &local,
                    "bot_a",
                    "item_3",
                    3,
                    BotItemStatus::NeedsYou,
                    Some("2026-12-05T11:30:00.000Z"),
                ),
                sample_item(&local, "bot_a", "item_4", 4, BotItemStatus::Working, None),
            ],
        );
        assert_eq!(state.all_needs_you_items_at(now_ms).len(), 2);
        // local bot_a (hydrated = 2) + local bot_b (fallback = 1) + remote bot_r (fallback = 4) = 7.
        assert_eq!(state.total_needs_you_count_at(now_ms), 7);

        // Transition item_1 NeedsYou -> Working via event -> hydrated bot_a drops to 1 (total = 6).
        let mut answered = sample_item(&local, "bot_a", "item_1", 1, BotItemStatus::Working, None);
        answered.version = 2;
        state.apply_event_at(
            &local,
            &HostEvent::BotItemChanged { item: answered },
            now_ms,
        );
        assert_eq!(state.all_needs_you_items_at(now_ms).len(), 1);
        assert_eq!(state.total_needs_you_count_at(now_ms), 6);

        // Hydrate `bot_b` with an empty item list -> overrides stale `bot_b.needs_you_count = 1` to 0 (total = 5).
        state.set_host_items(&local, Some(&BotId("bot_b".to_owned())), Vec::new());
        assert_eq!(state.total_needs_you_count_at(now_ms), 5);

        // Deleting `bot_r` on remote via `BotChanged { removed: true }` cascades and drops total to 1.
        state.apply_event_at(
            &remote,
            &HostEvent::BotChanged {
                bot: sample_bot(&remote, "bot_r", "Remote", 4),
                removed: true,
            },
            now_ms,
        );
        assert_eq!(state.total_needs_you_count_at(now_ms), 1);

        // Once snooze expires (13:05), item_2 becomes active again -> count rises to 2!
        let after_snooze_ms = parse_rfc3339_millis("2026-12-05T13:05:00.000Z").expect("after");
        assert_eq!(state.all_needs_you_items_at(after_snooze_ms).len(), 2);
        assert_eq!(state.total_needs_you_count_at(after_snooze_ms), 2);
    }

    #[test]
    fn client_store_apply_event_for_host_reduces_all_five_bot_events() {
        let host = HostId("local".to_owned());
        let bot_id = BotId("bot_1".to_owned());
        let mut store = ClientStore::new();
        store.register_host(HostSummary {
            id: host.clone(),
            name: "Local".to_owned(),
            is_local: true,
            protocol_version: PROTOCOL_VERSION,
        });

        let summary = sample_bot(&host, "bot_1", "Builder", 0);
        store
            .bots_mut()
            .set_bot_detail(&host, sample_detail(summary.clone()));

        // 1. BotChanged updates summary and synced detail.summary
        let mut updated_summary = summary;
        updated_summary.paused = true;
        updated_summary.needs_you_count = 1;
        store.apply_event_for_host(
            &host,
            HostEvent::BotChanged {
                bot: updated_summary.clone(),
                removed: false,
            },
        );
        assert!(store.bots().bot(&host, &bot_id).unwrap().paused);
        assert!(
            store
                .bots()
                .bot_detail(&host, &bot_id)
                .unwrap()
                .summary
                .paused
        );

        // 2. BotTaskChanged upserts & sorts by updated_at DESC, thread_id ASC
        store.apply_event_for_host(
            &host,
            HostEvent::BotTaskChanged {
                task: sample_task(
                    &host,
                    "bot_1",
                    "th_old",
                    BotTaskState::Idle,
                    "2026-12-05T09:00:00.000Z",
                ),
            },
        );
        store.apply_event_for_host(
            &host,
            HostEvent::BotTaskChanged {
                task: sample_task(
                    &host,
                    "bot_1",
                    "th_new",
                    BotTaskState::Running,
                    "2026-12-05T10:00:00.000Z",
                ),
            },
        );
        let tasks = store.bots().tasks_for_bot(&host, &bot_id);
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].thread_id, ThreadId("th_new".to_owned()));
        assert_eq!(tasks[1].thread_id, ThreadId("th_old".to_owned()));

        // Update existing task in place
        store.apply_event_for_host(
            &host,
            HostEvent::BotTaskChanged {
                task: sample_task(
                    &host,
                    "bot_1",
                    "th_new",
                    BotTaskState::Idle,
                    "2026-12-05T10:05:00.000Z",
                ),
            },
        );
        assert_eq!(store.bots().tasks_for_bot(&host, &bot_id).len(), 2);
        assert_eq!(
            store.bots().tasks_for_bot(&host, &bot_id)[0].state,
            BotTaskState::Idle
        );

        // 3. BotItemChanged upserts item
        let item = sample_item(&host, "bot_1", "item_9", 9, BotItemStatus::NeedsYou, None);
        store.apply_event_for_host(&host, HostEvent::BotItemChanged { item: item.clone() });
        assert_eq!(store.bots().items_for_bot(&host, &bot_id).len(), 1);
        assert_eq!(store.bots().items_for_bot(&host, &bot_id)[0].id, item.id);

        // 4. BotRoutineRunChanged upserts, sorts by started_at DESC, and caps at 50
        for idx in 0..55u32 {
            let minute = idx % 60;
            let ts = format!("2026-12-05T10:{minute:02}:00.000Z");
            store.apply_event_for_host(
                &host,
                HostEvent::BotRoutineRunChanged {
                    bot_id: bot_id.clone(),
                    run: sample_routine_run(&format!("rrun_{idx:02}"), &ts),
                },
            );
        }
        let runs = store.bots().routine_runs_for_bot(&host, &bot_id);
        assert_eq!(runs.len(), MAX_CACHED_ROUTINE_RUNS_PER_BOT);
        assert_eq!(runs[0].id, BotRoutineRunId("rrun_54".to_owned()));

        // 5. BotEstopChanged updates estop
        assert!(!store.bots().any_host_estop_engaged());
        store.apply_event_for_host(
            &host,
            HostEvent::BotEstopChanged {
                estop: BotEstopStatus {
                    engaged: true,
                    reason: Some("emergency".to_owned()),
                    updated_at: Some("2026-12-05T11:00:00.000Z".to_owned()),
                },
            },
        );
        assert!(store.bots().any_host_estop_engaged());
        assert_eq!(
            store
                .bots()
                .estop_for_host(&host)
                .and_then(|e| e.reason.as_deref()),
            Some("emergency")
        );

        // 6. BotChanged { removed: true } cascades all cached collections for that Bot
        store.apply_event_for_host(
            &host,
            HostEvent::BotChanged {
                bot: updated_summary,
                removed: true,
            },
        );
        assert!(store.bots().bot(&host, &bot_id).is_none());
        assert!(store.bots().bot_detail(&host, &bot_id).is_none());
        assert!(store.bots().tasks_for_bot(&host, &bot_id).is_empty());
        assert!(store.bots().items_for_bot(&host, &bot_id).is_empty());
        assert!(store.bots().routine_runs_for_bot(&host, &bot_id).is_empty());
    }

    #[tokio::test]
    async fn bot_rpc_ext_dispatches_all_23_canonical_methods() {
        struct MockBotCaller {
            calls: Mutex<Vec<String>>,
        }

        impl HostRpcCaller for MockBotCaller {
            type Error = serde_json::Error;

            fn call_json_rpc<'a>(
                &'a self,
                method: &'a str,
                _params: Option<Value>,
            ) -> ClientRpcFuture<'a, Result<Value, Self::Error>> {
                let method = method.to_owned();
                Box::pin(async move {
                    self.calls.lock().expect("lock calls").push(method.clone());
                    let host = HostId("local".to_owned());
                    let bot_summary = sample_bot(&host, "bot_1", "Ops", 0);
                    let detail = sample_detail(bot_summary.clone());
                    let task = sample_task(
                        &host,
                        "bot_1",
                        "th_side",
                        BotTaskState::Running,
                        "2026-12-05T10:00:00.000Z",
                    );
                    let item =
                        sample_item(&host, "bot_1", "item_1", 1, BotItemStatus::NeedsYou, None);
                    let routine = BotRoutineSummary {
                        id: BotRoutineId("rtn_1".to_owned()),
                        bot_id: BotId("bot_1".to_owned()),
                        host_id: host,
                        name: "Check".to_owned(),
                        enabled: true,
                        trigger_kind: BotRoutineTriggerKind::Interval,
                        schedule_spec: Some("300".to_owned()),
                        timezone: "UTC".to_owned(),
                        precheck_cmd: None,
                        session_mode: BotRoutineSessionMode::Isolated,
                        target_project_id: None,
                        unattended_override: None,
                        agent_id: None,
                        instance_id: None,
                        model_id: None,
                        effort: None,
                        prompt: "Check health".to_owned(),
                        skill_refs: Vec::new(),
                        missed_run_policy: BotRoutineMissedPolicy::Skip,
                        next_run_at: Some("2026-12-05T10:05:00.000Z".to_owned()),
                        quota_hold_until: None,
                        consecutive_failures: 0,
                        auto_paused_reason: None,
                        updated_at: "2026-12-05T10:00:00.000Z".to_owned(),
                    };
                    let run = sample_routine_run("rrun_1", "2026-12-05T10:00:00.000Z");

                    let resp = match method.as_str() {
                        shared::BOT_LIST => serde_json::to_value(BotListResult {
                            bots: vec![bot_summary],
                            estop: BotEstopStatus::default(),
                        })?,
                        shared::BOT_GET => serde_json::to_value(BotGetResult { bot: detail })?,
                        desktop_only::BOT_CREATE => {
                            serde_json::to_value(BotCreateResult { bot: detail })?
                        }
                        desktop_only::BOT_UPDATE => {
                            serde_json::to_value(BotUpdateResult { bot: detail })?
                        }
                        desktop_only::BOT_DELETE => json!({ "deleted": true }),
                        desktop_only::BOT_SOUL_READ | desktop_only::BOT_MEMORY_READ => {
                            json!({ "content": "# Doc", "updatedAt": "2026-12-05T10:00:00.000Z" })
                        }
                        desktop_only::BOT_SOUL_WRITE | desktop_only::BOT_MEMORY_WRITE => {
                            json!({ "updatedAt": "2026-12-05T10:01:00.000Z" })
                        }
                        shared::BOT_TASK_LIST => {
                            serde_json::to_value(BotTaskListResult { tasks: vec![task] })?
                        }
                        shared::BOT_TASK_CREATE => {
                            serde_json::to_value(BotTaskCreateResult { task })?
                        }
                        shared::BOT_TASK_ARCHIVE => {
                            serde_json::to_value(BotTaskArchiveResult { task })?
                        }
                        shared::BOT_ITEM_LIST => {
                            serde_json::to_value(BotItemListResult { items: vec![item] })?
                        }
                        shared::BOT_ITEM_ANSWER => {
                            serde_json::to_value(BotItemAnswerResult { item })?
                        }
                        shared::BOT_ITEM_SNOOZE => {
                            serde_json::to_value(BotItemSnoozeResult { item })?
                        }
                        shared::BOT_ROUTINE_LIST => serde_json::to_value(BotRoutineListResult {
                            routines: vec![routine],
                            recent_runs: vec![run],
                        })?,
                        desktop_only::BOT_ROUTINE_UPSERT => {
                            serde_json::to_value(BotRoutineUpsertResult { routine })?
                        }
                        shared::BOT_ROUTINE_TOGGLE => {
                            serde_json::to_value(BotRoutineToggleResult { routine })?
                        }
                        shared::BOT_ROUTINE_RUN_NOW => {
                            serde_json::to_value(BotRoutineRunNowResult { run })?
                        }
                        desktop_only::BOT_ROUTINE_DELETE => json!({ "deleted": true }),
                        shared::BOT_ESTOP_GET | shared::BOT_ESTOP_SET => {
                            serde_json::to_value(BotEstopStatus::default())?
                        }
                        desktop_only::HOST_DESKTOP_ACTIVITY => json!({ "recorded": true }),
                        other => panic!("unexpected RPC method: {other}"),
                    };
                    Ok(resp)
                })
            }
        }

        let caller = MockBotCaller {
            calls: Mutex::new(Vec::new()),
        };

        let _ = caller.bot_list(&BotListParams::default()).await.unwrap();
        let _ = caller
            .bot_get(&BotGetParams {
                bot_id: BotId("bot_1".to_owned()),
            })
            .await
            .unwrap();
        let _ = caller
            .bot_create(&BotCreateParams {
                request_id: None,
                name: "Ops".to_owned(),
                slug: None,
                title: String::new(),
                description: String::new(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "claude".to_owned(),
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                permission_level: BotPermissionLevel::Workspace,
                linked_project_ids: Vec::new(),
            })
            .await
            .unwrap();
        let _ = caller
            .bot_update(&BotUpdateParams {
                bot_id: BotId("bot_1".to_owned()),
                name: None,
                title: None,
                description: None,
                avatar: None,
                default_agent_id: None,
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                backup_models: None,
                linked_project_ids: None,
                excluded_folders: None,
                permission_level: None,
                external_action_policy: None,
                unattended_policy: None,
                code_task_worktree_mode: None,
                max_concurrent_tasks: None,
                memory_mode: None,
                tool_grants: None,
                notify_policy: None,
                paused: Some(false),
            })
            .await
            .unwrap();
        let _ = caller
            .bot_delete(&BotDeleteParams {
                bot_id: BotId("bot_1".to_owned()),
                purge_files: false,
            })
            .await
            .unwrap();
        let _ = caller
            .bot_soul_read(&BotDocReadParams {
                bot_id: BotId("bot_1".to_owned()),
                topic: None,
            })
            .await
            .unwrap();
        let _ = caller
            .bot_soul_write(&BotDocWriteParams {
                bot_id: BotId("bot_1".to_owned()),
                topic: None,
                content: "# Soul".to_owned(),
            })
            .await
            .unwrap();
        let _ = caller
            .bot_memory_read(&BotDocReadParams {
                bot_id: BotId("bot_1".to_owned()),
                topic: None,
            })
            .await
            .unwrap();
        let _ = caller
            .bot_memory_write(&BotDocWriteParams {
                bot_id: BotId("bot_1".to_owned()),
                topic: None,
                content: "# Memory".to_owned(),
            })
            .await
            .unwrap();
        let _ = caller
            .bot_task_list(&BotTaskListParams {
                draft_thread_ids: Vec::new(),
                bot_id: BotId("bot_1".to_owned()),
                include_archived: false,
            })
            .await
            .unwrap();
        let _ = caller
            .bot_task_create(&BotTaskCreateParams {
                bot_id: BotId("bot_1".to_owned()),
                title: "Side".to_owned(),
                prompt: "Do work".to_owned(),
                project_id: None,
                use_worktree: None,
            })
            .await
            .unwrap();
        let _ = caller
            .bot_task_archive(&BotTaskArchiveParams {
                bot_id: BotId("bot_1".to_owned()),
                thread_id: ThreadId("th_side".to_owned()),
                archived: true,
            })
            .await
            .unwrap();
        let _ = caller
            .bot_item_list(&BotItemListParams::default())
            .await
            .unwrap();
        let _ = caller
            .bot_item_answer(&BotItemAnswerParams {
                item_id: BotItemId("item_1".to_owned()),
                selected_option_index: Some(0),
                text: None,
                expected_version: None,
            })
            .await
            .unwrap();
        let _ = caller
            .bot_item_snooze(&BotItemSnoozeParams {
                item_id: BotItemId("item_1".to_owned()),
                snooze_minutes: 30,
            })
            .await
            .unwrap();
        let _ = caller
            .bot_routine_list(&BotRoutineListParams {
                bot_id: BotId("bot_1".to_owned()),
            })
            .await
            .unwrap();
        let _ = caller
            .bot_routine_upsert(&BotRoutineUpsertParams {
                id: None,
                bot_id: BotId("bot_1".to_owned()),
                name: "Check".to_owned(),
                enabled: true,
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("300".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Check".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
            })
            .await
            .unwrap();
        let _ = caller
            .bot_routine_toggle(&BotRoutineToggleParams {
                routine_id: BotRoutineId("rtn_1".to_owned()),
                enabled: false,
            })
            .await
            .unwrap();
        let _ = caller
            .bot_routine_run_now(&BotRoutineIdParams {
                routine_id: BotRoutineId("rtn_1".to_owned()),
            })
            .await
            .unwrap();
        let _ = caller
            .bot_routine_delete(&BotRoutineIdParams {
                routine_id: BotRoutineId("rtn_1".to_owned()),
            })
            .await
            .unwrap();
        let _ = caller.bot_estop_get().await.unwrap();
        let _ = caller
            .bot_estop_set(&BotEstopSetParams {
                engaged: false,
                reason: None,
            })
            .await
            .unwrap();
        let activity = caller
            .host_desktop_activity(&HostDesktopActivityParams {
                idle_secs: 2,
                window_focused: true,
            })
            .await
            .unwrap();
        assert!(activity.recorded);

        let recorded = caller.calls.lock().expect("lock calls").clone();
        assert_eq!(recorded.len(), 23);
        assert_eq!(
            recorded,
            vec![
                shared::BOT_LIST,
                shared::BOT_GET,
                desktop_only::BOT_CREATE,
                desktop_only::BOT_UPDATE,
                desktop_only::BOT_DELETE,
                desktop_only::BOT_SOUL_READ,
                desktop_only::BOT_SOUL_WRITE,
                desktop_only::BOT_MEMORY_READ,
                desktop_only::BOT_MEMORY_WRITE,
                shared::BOT_TASK_LIST,
                shared::BOT_TASK_CREATE,
                shared::BOT_TASK_ARCHIVE,
                shared::BOT_ITEM_LIST,
                shared::BOT_ITEM_ANSWER,
                shared::BOT_ITEM_SNOOZE,
                shared::BOT_ROUTINE_LIST,
                desktop_only::BOT_ROUTINE_UPSERT,
                shared::BOT_ROUTINE_TOGGLE,
                shared::BOT_ROUTINE_RUN_NOW,
                desktop_only::BOT_ROUTINE_DELETE,
                shared::BOT_ESTOP_GET,
                shared::BOT_ESTOP_SET,
                desktop_only::HOST_DESKTOP_ACTIVITY,
            ]
        );
    }

    #[test]
    fn client_store_apply_event_routes_bot_events_by_embedded_host_id() {
        let host_a = HostId("host_a".to_owned());
        let host_b = HostId("host_b".to_owned());
        let mut store = ClientStore::new();
        store.register_host(HostSummary {
            id: host_a.clone(),
            name: "Host A".to_owned(),
            is_local: true,
            protocol_version: PROTOCOL_VERSION,
        });
        store.register_host(HostSummary {
            id: host_b.clone(),
            name: "Host B".to_owned(),
            is_local: false,
            protocol_version: PROTOCOL_VERSION,
        });

        let bot_b = sample_bot(&host_b, "bot_1", "Remote Bot B", 1);
        let task_b = sample_task(
            &host_b,
            "bot_1",
            "th_b",
            BotTaskState::Running,
            "2026-12-05T10:00:00.000Z",
        );
        let item_b = sample_item(&host_b, "bot_1", "item_b", 1, BotItemStatus::NeedsYou, None);

        store.apply_event(HostEvent::BotChanged {
            bot: bot_b,
            removed: false,
        });
        store.apply_event(HostEvent::BotTaskChanged { task: task_b });
        store.apply_event(HostEvent::BotItemChanged { item: item_b });

        let bot_id = BotId("bot_1".to_owned());
        assert!(
            store.bots().bots_for_host(&host_a).is_empty(),
            "host_b BotChanged must not be misrouted to host_a"
        );
        assert!(store.bots().tasks_for_bot(&host_a, &bot_id).is_empty());
        assert!(store.bots().items_for_bot(&host_a, &bot_id).is_empty());

        assert_eq!(
            store.bots().bot(&host_b, &bot_id).expect("host_b bot").name,
            "Remote Bot B"
        );
        assert_eq!(store.bots().tasks_for_bot(&host_b, &bot_id).len(), 1);
        assert_eq!(store.bots().items_for_bot(&host_b, &bot_id).len(), 1);
    }

    #[test]
    fn bots_state_merge_needs_you_version_guard_detail_sync_and_reconnect_freshness() {
        let host = HostId("local".to_owned());
        let bot_a = BotId("bot_a".to_owned());
        let bot_b = BotId("bot_b".to_owned());
        let now_ms = parse_rfc3339_millis("2026-12-05T12:00:00.000Z").expect("now_ms");

        let mut state = BotsState::new();
        let mut summary_a = sample_bot(&host, "bot_a", "Alpha", 1);
        summary_a.updated_at = "2026-12-05T11:00:00.000Z".to_owned();
        let summary_b = sample_bot(&host, "bot_b", "Beta", 0);
        state.set_host_bots(
            &host,
            BotListResult {
                bots: vec![summary_a.clone(), summary_b],
                estop: BotEstopStatus::default(),
            },
        );
        state.set_bot_detail(&host, sample_detail(summary_a));

        // 1. Scoped `set_host_items` filters out items belonging to other bots.
        state.set_host_items(
            &host,
            Some(&bot_a),
            vec![
                sample_item(
                    &host,
                    "bot_a",
                    "item_working",
                    1,
                    BotItemStatus::Working,
                    None,
                ),
                sample_item(
                    &host,
                    "bot_a",
                    "item_snoozed",
                    2,
                    BotItemStatus::NeedsYou,
                    Some("2026-12-05T13:00:00.000Z"),
                ),
                sample_item(
                    &host,
                    "bot_a",
                    "item_old_ny",
                    3,
                    BotItemStatus::NeedsYou,
                    None,
                ),
                sample_item(
                    &host,
                    "bot_b",
                    "item_wrong_bot",
                    9,
                    BotItemStatus::NeedsYou,
                    None,
                ),
            ],
        );
        assert!(state.items_for_bot(&host, &bot_b).is_empty());
        assert_eq!(state.items_for_bot(&host, &bot_a).len(), 3);
        assert_eq!(state.total_needs_you_count_at(now_ms), 1);

        // 2. `merge_needs_you_items_at` preserves Working & snoozed items, prunes omitted active
        //    `NeedsYou` (`item_old_ny`), inserts newly returned `item_new_ny`, and syncs counts!
        let new_ny = sample_item(
            &host,
            "bot_a",
            "item_new_ny",
            4,
            BotItemStatus::NeedsYou,
            None,
        );
        state.merge_needs_you_items_at(&host, Some(&bot_a), vec![new_ny.clone()], now_ms);
        let a_items = state.items_for_bot(&host, &bot_a);
        assert_eq!(a_items.len(), 3);
        assert!(a_items.iter().any(|i| i.id.0 == "item_working"));
        assert!(a_items.iter().any(|i| i.id.0 == "item_snoozed"));
        assert!(a_items.iter().any(|i| i.id.0 == "item_new_ny"));
        assert!(!a_items.iter().any(|i| i.id.0 == "item_old_ny"));
        assert_eq!(state.total_needs_you_count_at(now_ms), 1);

        // 3. Reconnect `set_host_bots` resets hydration so fresh server `needs_you_count = 0`
        //    immediately wins over stale pre-disconnect cached `item_new_ny`!
        let mut refreshed_a = sample_bot(&host, "bot_a", "Alpha", 0);
        refreshed_a.updated_at = "2026-12-05T12:10:00.000Z".to_owned();
        state.set_host_bots(
            &host,
            BotListResult {
                bots: vec![refreshed_a],
                estop: BotEstopStatus::default(),
            },
        );
        assert_eq!(
            state.total_needs_you_count_at(now_ms),
            0,
            "fresh reconnect bot.list count (0) must not be overridden by stale cached items"
        );

        // 4. Delayed `BotItemChanged` older than `bot.updated_at` (12:05 <= 12:10) does NOT
        //    double-decrement `needs_you_count`, while a strictly newer event (12:15 > 12:10)
        //    updates BOTH `bot.needs_you_count` AND `detail.summary.needs_you_count`.
        let mut delayed_working = new_ny.clone();
        delayed_working.status = BotItemStatus::Working;
        delayed_working.version = 2;
        delayed_working.updated_at = "2026-12-05T12:05:00.000Z".to_owned();
        state.apply_event_at(
            &host,
            &HostEvent::BotItemChanged {
                item: delayed_working,
            },
            now_ms,
        );
        assert_eq!(state.bot(&host, &bot_a).unwrap().needs_you_count, 0);

        let mut fresh_ny = sample_item(
            &host,
            "bot_a",
            "item_fresh_ny",
            5,
            BotItemStatus::NeedsYou,
            None,
        );
        fresh_ny.version = 2;
        fresh_ny.updated_at = "2026-12-05T12:15:00.000Z".to_owned();
        state.apply_event_at(
            &host,
            &HostEvent::BotItemChanged {
                item: fresh_ny.clone(),
            },
            now_ms,
        );
        assert_eq!(state.bot(&host, &bot_a).unwrap().needs_you_count, 1);
        assert_eq!(
            state
                .bot_detail(&host, &bot_a)
                .unwrap()
                .summary
                .needs_you_count,
            1
        );

        // 5. Out-of-order `BotItemChanged` with older `version` (1 < 2) MUST be ignored!
        let mut stale_v1 = fresh_ny;
        stale_v1.status = BotItemStatus::Done;
        stale_v1.version = 1;
        stale_v1.updated_at = "2026-12-05T12:20:00.000Z".to_owned();
        state.apply_event_at(&host, &HostEvent::BotItemChanged { item: stale_v1 }, now_ms);
        let kept = state
            .items_for_bot(&host, &bot_a)
            .into_iter()
            .find(|i| i.id.0 == "item_fresh_ny")
            .expect("fresh_ny still present");
        assert_eq!(kept.version, 2);
        assert_eq!(kept.status, BotItemStatus::NeedsYou);
        assert_eq!(state.bot(&host, &bot_a).unwrap().needs_you_count, 1);
    }

    #[test]
    fn bot_needs_you_count_reflects_hydrated_answer_and_snooze_without_bot_changed() {
        let now_ms = parse_rfc3339_millis("2026-12-05T12:00:00.000Z").expect("now_ms");
        let host = HostId("host_single_count".into());
        let bot_id = BotId("bot_a".into());
        let mut state = BotsState::new();

        // 1. Before item hydration, falls back to summary `needs_you_count`.
        state.set_host_bots(
            &host,
            BotListResult {
                bots: vec![sample_bot(&host, "bot_a", "Alpha", 2)],
                estop: BotEstopStatus::default(),
            },
        );
        assert_eq!(state.bot_needs_you_count_at(&host, &bot_id, now_ms), 2);

        // 2. After item hydration, computes strictly from unsnoozed hydrated NeedsYou items.
        let active_item = sample_item(&host, "bot_a", "item_1", 1, BotItemStatus::NeedsYou, None);
        state.set_host_items(&host, Some(&bot_id), vec![active_item.clone()]);
        assert_eq!(state.bot_needs_you_count_at(&host, &bot_id, now_ms), 1);

        // 3. Snoozing via `BotItemChanged` (WITHOUT any `BotChanged`) immediately drops count to 0.
        let mut snoozed = active_item.clone();
        snoozed.version = 2;
        snoozed.snoozed_until = Some("2026-12-05T13:00:00.000Z".to_owned());
        state.apply_event_at(
            &host,
            &HostEvent::BotItemChanged {
                item: snoozed.clone(),
            },
            now_ms,
        );
        assert_eq!(state.bot_needs_you_count_at(&host, &bot_id, now_ms), 0);

        // 4. After snooze expires (13:05), count rises back to 1; answering immediately drops to 0.
        let after_snooze_ms = parse_rfc3339_millis("2026-12-05T13:05:00.000Z").expect("after");
        assert_eq!(
            state.bot_needs_you_count_at(&host, &bot_id, after_snooze_ms),
            1
        );
        let mut answered = snoozed;
        answered.version = 3;
        answered.status = BotItemStatus::Working;
        answered.snoozed_until = None;
        state.apply_event_at(
            &host,
            &HostEvent::BotItemChanged { item: answered },
            after_snooze_ms,
        );
        assert_eq!(
            state.bot_needs_you_count_at(&host, &bot_id, after_snooze_ms),
            0
        );
    }

    #[test]
    fn hydrated_channels_merge_preserves_live_create_update_delete_and_cleans_offline_stale() {
        let host = HostId("host_ch_hydrate".into());
        let mut state = BotsState::new();

        let make_ch = |id: &str, name: &str, updated_at: &str, msg_count: u32| BotChannelSummary {
            id: BotChannelId(id.to_owned()),
            host_id: host.clone(),
            name: name.to_owned(),
            topic: String::new(),
            member_bot_ids: vec![BotId("bot_a".into())],
            default_bot_id: Some(BotId("bot_a".into())),
            needs_attention: Some(false),
            message_count: msg_count,
            last_message_at: None,
            last_message_preview: None,
            created_at: "2026-12-07T00:00:00.000Z".into(),
            updated_at: updated_at.to_owned(),
        };

        // Startup pre-hydration window: live events arrive BEFORE `HostHydrated`:
        // 1. Live create of `ch_live_new` + live message appended
        let live_new = make_ch("ch_live_new", "实时新建频道", "2026-12-07T00:02:00.000Z", 1);
        state.apply_event(
            &host,
            &HostEvent::BotChannelChanged {
                channel: live_new.clone(),
                removed: false,
            },
        );
        state.apply_event(
            &host,
            &HostEvent::BotChannelMessageAppended {
                message: BotChannelMessage {
                    id: pigcode_protocol::BotChannelMessageId("cmsg_live_1".into()),
                    channel_id: live_new.id.clone(),
                    host_id: host.clone(),
                    author_kind: pigcode_protocol::BotChannelAuthorKind::User,
                    author_bot_id: None,
                    author_name: "我".into(),
                    text: "实时首条消息".into(),
                    mentioned_bot_ids: Vec::new(),
                    handoff_depth: 0,
                    run_id: None,
                    dispatches: Vec::new(),
                    seq: Some(1),
                    created_at: "2026-12-07T00:02:00.000Z".into(),
                },
            },
        );

        // 2. Live update of `ch_updated` (newer name & timestamp than stale snapshot)
        let live_updated = make_ch("ch_updated", "最新改名", "2026-12-07T00:03:00.000Z", 3);
        state.apply_event(
            &host,
            &HostEvent::BotChannelChanged {
                channel: live_updated,
                removed: false,
            },
        );

        // 3. Live delete of `ch_deleted` (still present in stale snapshot!)
        let live_deleted = make_ch("ch_deleted", "已删频道", "2026-12-07T00:03:00.000Z", 0);
        state.apply_event(
            &host,
            &HostEvent::BotChannelChanged {
                channel: live_deleted,
                removed: true,
            },
        );

        // Now older `HostHydrated` snapshot arrives:
        let snap = vec![
            make_ch("ch_existing", "已有频道", "2026-12-07T00:01:00.000Z", 2),
            make_ch("ch_updated", "旧名称", "2026-12-07T00:01:00.000Z", 1),
            make_ch("ch_deleted", "已删频道", "2026-12-07T00:01:00.000Z", 0),
        ];
        state.merge_hydrated_host_channels(&host, snap);

        assert!(
            state
                .channel(&host, &BotChannelId("ch_existing".into()))
                .is_some()
        );
        assert_eq!(
            state
                .channel(&host, &BotChannelId("ch_updated".into()))
                .map(|c| c.name.as_str()),
            Some("最新改名"),
            "Round-8 P2-2: stale HostHydrated snapshot must not regress live-updated channel"
        );
        assert!(
            state
                .channel(&host, &BotChannelId("ch_deleted".into()))
                .is_none(),
            "Round-8 P2-2: stale HostHydrated snapshot must never resurrect live-deleted channel"
        );
        assert!(
            state
                .channel(&host, &BotChannelId("ch_live_new".into()))
                .is_some(),
            "Round-8 P2-2: stale HostHydrated snapshot must not drop live-created channel"
        );
        assert_eq!(
            state
                .channel_messages(&host, &BotChannelId("ch_live_new".into()))
                .len(),
            1,
            "Round-8 P2-2: live-appended message on newly created channel must survive HostHydrated"
        );

        // 4. Simulate disconnect -> reconnect where `ch_existing` was deleted while offline:
        state.mark_host_channels_pending_hydration(&host);
        state.merge_hydrated_host_channels(
            &host,
            vec![make_ch(
                "ch_live_new",
                "实时新建频道",
                "2026-12-07T00:02:00.000Z",
                1,
            )],
        );
        assert!(
            state
                .channel(&host, &BotChannelId("ch_existing".into()))
                .is_none(),
            "Round-8 P2-2: channels deleted while offline must be removed on reconnect hydration"
        );
        assert!(
            state
                .channel(&host, &BotChannelId("ch_live_new".into()))
                .is_some()
        );
    }

    #[test]
    fn late_channel_list_never_resurrects_deleted_and_late_item_list_preserves_newer_state() {
        let host = HostId("host_r9_late".into());
        let bot_id = BotId("bot_a".into());
        let mut state = BotsState::new();

        let make_ch = |id: &str, name: &str, updated_at: &str| BotChannelSummary {
            id: BotChannelId(id.to_owned()),
            host_id: host.clone(),
            name: name.to_owned(),
            topic: String::new(),
            member_bot_ids: vec![bot_id.clone()],
            default_bot_id: Some(bot_id.clone()),
            needs_attention: Some(false),
            message_count: 1,
            last_message_at: None,
            last_message_preview: None,
            created_at: "2026-12-07T00:00:00.000Z".into(),
            updated_at: updated_at.to_owned(),
        };

        // P2-2: channel exists, gets deleted after hydration, then a LATE `set_host_channels`
        // still containing the deleted channel arrives -> MUST NOT resurrect it!
        let ch_del = make_ch(
            "ch_deleted_post_hydrate",
            "待删群",
            "2026-12-07T00:01:00.000Z",
        );
        let ch_keep = make_ch("ch_keep", "保留群", "2026-12-07T00:01:00.000Z");
        state.set_host_channels(&host, vec![ch_del.clone(), ch_keep.clone()]);
        state.apply_event(
            &host,
            &HostEvent::BotChannelChanged {
                channel: ch_del.clone(),
                removed: true,
            },
        );
        assert!(state.channel(&host, &ch_del.id).is_none());

        // Late explicit `set_host_channels` still carrying `ch_del` and older `ch_keep`:
        let mut ch_keep_newer = ch_keep.clone();
        ch_keep_newer.name = "最新名称".into();
        ch_keep_newer.updated_at = "2026-12-07T00:05:00.000Z".into();
        state.apply_event(
            &host,
            &HostEvent::BotChannelChanged {
                channel: ch_keep_newer,
                removed: false,
            },
        );
        state.set_host_channels(&host, vec![ch_del.clone(), ch_keep]);
        assert!(
            state.channel(&host, &ch_del.id).is_none(),
            "Round-9 P2-2: late set_host_channels must never resurrect a deleted channel"
        );
        assert_eq!(
            state
                .channel(&host, &BotChannelId("ch_keep".into()))
                .map(|c| c.name.as_str()),
            Some("最新名称"),
            "Round-9 P2-2: late set_host_channels must not regress a newer channel"
        );

        // P2-3: `begin_host_items_fetch` starts, live `BotItemChanged` updates `item_1` v1 -> v2
        // AND creates brand-new `item_new`, then stale `set_host_items` returns only `item_1` v1:
        let item1_v1 = sample_item(&host, "bot_a", "item_1", 1, BotItemStatus::NeedsYou, None);
        state.set_host_items(&host, None, vec![item1_v1.clone()]);
        state.begin_host_items_fetch(&host, None);

        let mut item1_v2 = item1_v1.clone();
        item1_v2.version = 2;
        item1_v2.status = BotItemStatus::Working;
        state.apply_event(&host, &HostEvent::BotItemChanged { item: item1_v2 });

        let item_new = sample_item(&host, "bot_a", "item_new", 1, BotItemStatus::NeedsYou, None);
        state.apply_event(
            &host,
            &HostEvent::BotItemChanged {
                item: item_new.clone(),
            },
        );

        state.set_host_items(&host, None, vec![item1_v1]);
        assert_eq!(
            state
                .items_for_bot(&host, &bot_id)
                .iter()
                .find(|i| i.id == BotItemId("item_1".into()))
                .map(|i| (i.version, i.status)),
            Some((2, BotItemStatus::Working)),
            "Round-9 P2-3: older BotItemList snapshot must never regress newer item version/status"
        );
        assert!(
            state.has_item(&host, &item_new.id),
            "Round-9 P2-3: in-flight BotItemList snapshot must preserve newly arrived live item"
        );
    }

    #[test]
    fn single_bot_refresh_never_lets_stale_host_item_list_delete_live_item() {
        let host = HostId("host_r10_scope_watermarks".into());
        let bot_a = BotId("bot_a".into());
        let mut state = BotsState::new();

        // Seed existing item on bot_b so host snapshot is non-empty.
        let item_b = sample_item(&host, "bot_b", "item_b1", 1, BotItemStatus::NeedsYou, None);
        state.set_host_items(&host, None, vec![item_b.clone()]);

        // 1. Host-wide refresh begins (captures host-scope watermark W_host).
        state.begin_host_items_fetch(&host, None);

        // 2. Live `BotItemChanged` arrives for `bot_a` (seq > W_host).
        let item_live = sample_item(
            &host,
            "bot_a",
            "item_live",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        state.apply_event(
            &host,
            &HostEvent::BotItemChanged {
                item: item_live.clone(),
            },
        );

        // 3. Single-Bot refresh starts for `bot_a` (captures bot-scope watermark W_bot_a,
        //    MUST NOT clear host-scope watermark or `item_live`'s live mutation seq!).
        let bot_a_fetch_1 = state.begin_host_items_fetch(&host, Some(&bot_a));

        // 4. Stale host-wide `set_host_items(host, None, ...)` returns WITHOUT `item_live`.
        state.set_host_items(&host, None, vec![item_b.clone()]);
        assert!(
            state.has_item(&host, &item_live.id),
            "Round-10 P2-3: single-Bot refresh must not let a stale host-wide snapshot delete a live item"
        );
        // Complete Step 3's single-Bot fetch so its watermark is not orphaned in the FIFO queue
        // when Step 5 starts a fresh overlapping host-wide + single-Bot refresh pair.
        state.set_host_items_for_fetch(
            &host,
            Some(&bot_a),
            vec![item_live.clone()],
            Some(bot_a_fetch_1),
        );

        // 5. Also verify: single-Bot refresh completes with a brand-new `item_fresh_from_bot_list`
        //    WHILE an older host-wide fetch is still in flight -> when that older host-wide fetch
        //    returns without `item_fresh_from_bot_list`, it MUST STILL survive!
        state.begin_host_items_fetch(&host, None);
        state.begin_host_items_fetch(&host, Some(&bot_a));
        let item_fresh = sample_item(
            &host,
            "bot_a",
            "item_fresh_single_bot",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        state.set_host_items(
            &host,
            Some(&bot_a),
            vec![item_live.clone(), item_fresh.clone()],
        );
        state.set_host_items(&host, None, vec![item_b]);
        assert!(
            state.has_item(&host, &item_fresh.id),
            "Round-10 P2-3: stale host-wide snapshot must not delete items freshly returned by a newer single-Bot fetch"
        );
        assert!(state.has_item(&host, &item_live.id));
    }

    #[test]
    fn bot_removal_prunes_learning_connectors_pairings_and_clears_webhook_base_url() {
        use pigcode_protocol::bots::{
            BotConnectorConnectionState, BotConnectorKind, BotConnectorListResult,
            BotConnectorPairingStatus, BotConnectorPairingSummary, BotConnectorSummary,
            BotConnectorTransport,
        };
        let host = HostId("host_prune_clean".into());
        let bot = sample_bot(&host, "bot_p", "Bot P", 1);
        let bot_id = bot.id.clone();
        let mut state = BotsState::new();
        state.set_host_bots(
            &host,
            BotListResult {
                bots: vec![bot.clone()],
                estop: BotEstopStatus::default(),
            },
        );

        let conn_id = BotConnectorId("conn_p".into());
        state.set_bot_connectors(
            &host,
            &bot_id,
            BotConnectorListResult {
                connectors: vec![BotConnectorSummary {
                    id: conn_id.clone(),
                    host_id: host.clone(),
                    bot_id: bot_id.clone(),
                    kind: BotConnectorKind::Telegram,
                    transport: BotConnectorTransport::Outbound,
                    name: "TG".into(),
                    enabled: true,
                    route_token: Some("rt".into()),
                    inbound_url: None,
                    outbound_url_preview: None,
                    app_id: None,
                    chat_target: None,
                    allowed_senders: Vec::new(),
                    group_mention_only: true,
                    has_signing_secret: false,
                    has_bot_token: true,
                    has_app_secret: false,
                    has_app_token: false,
                    mcp_command: None,
                    mcp_args: Vec::new(),
                    auto_reply: true,
                    connection_state: BotConnectorConnectionState::Connected,
                    connection_error: None,
                    pending_pairing_count: 1,
                    last_event_at: None,
                    last_error: None,
                    created_at: "2026-12-07T00:00:00Z".into(),
                    updated_at: "2026-12-07T00:00:00Z".into(),
                }],
                webhook_base_url: Some("http://127.0.0.1:9999".into()),
            },
        );
        assert_eq!(
            state.webhook_base_url_for_host(&host),
            Some("http://127.0.0.1:9999")
        );

        // Passing `None` must clear stale webhook_base_urls.
        state.set_bot_connectors(
            &host,
            &bot_id,
            BotConnectorListResult {
                connectors: Vec::new(),
                webhook_base_url: None,
            },
        );
        assert_eq!(state.webhook_base_url_for_host(&host), None);

        // Track pairing + live BotConnectorPairingChanged reduction.
        let pairing = BotConnectorPairingSummary {
            code: "ABCDEFGH".into(),
            connector_id: conn_id.clone(),
            bot_id: bot_id.clone(),
            host_id: host.clone(),
            kind: BotConnectorKind::Telegram,
            connector_name: "TG".into(),
            sender_id: "u_99".into(),
            sender_label: "Alice".into(),
            chat_id: Some("chat_99".into()),
            status: BotConnectorPairingStatus::Pending,
            expires_at: "2099-12-07T01:00:00Z".into(),
            created_at: "2026-12-07T00:00:00Z".into(),
            resolved_at: None,
        };
        let expired_pairing = BotConnectorPairingSummary {
            code: "EXPIRED1".into(),
            connector_id: conn_id.clone(),
            bot_id: bot_id.clone(),
            host_id: host.clone(),
            kind: BotConnectorKind::Telegram,
            connector_name: "TG".into(),
            sender_id: "u_old".into(),
            sender_label: "Old".into(),
            chat_id: Some("chat_old".into()),
            status: BotConnectorPairingStatus::Pending,
            expires_at: "2020-01-01T00:00:00Z".into(),
            created_at: "2020-01-01T00:00:00Z".into(),
            resolved_at: None,
        };
        state.apply_event(
            &host,
            &HostEvent::BotConnectorPairingChanged { request: pairing },
        );
        state.apply_event(
            &host,
            &HostEvent::BotConnectorPairingChanged {
                request: expired_pairing,
            },
        );
        assert_eq!(state.total_pending_pairing_count(), 1);
        assert_eq!(state.pending_pairings_for_bot(&host, &bot_id).len(), 1);

        // Removing the Bot via BotChanged { removed: true } must prune pairings & connectors.
        state.apply_event(&host, &HostEvent::BotChanged { bot, removed: true });
        assert_eq!(state.total_pending_pairing_count(), 0);
        assert!(state.pending_pairings_for_bot(&host, &bot_id).is_empty());
        assert!(state.connectors_for_bot(&host, &bot_id).is_empty());
    }

    #[test]
    fn channel_messages_merge_preserves_live_ignores_tombstone_and_caps() {
        use pigcode_protocol::bots::{
            BotChannelAuthorKind, BotChannelMessage, BotChannelMessageId, BotChannelSummary,
        };
        let host = HostId("host_ch_merge".into());
        let ch_id = BotChannelId("ch_m1".into());
        let mut state = BotsState::new();
        let ch = BotChannelSummary {
            id: ch_id.clone(),
            host_id: host.clone(),
            name: "群聊".into(),
            topic: String::new(),
            member_bot_ids: vec![BotId("bot_1".into())],
            default_bot_id: Some(BotId("bot_1".into())),
            last_message_preview: None,
            last_message_at: None,
            needs_attention: Some(false),
            message_count: 1,
            created_at: "2026-12-07T00:00:00Z".into(),
            updated_at: "2026-12-07T00:00:00Z".into(),
        };
        state.set_host_channels(&host, vec![ch.clone()]);

        let mk_msg = |id: &str, created_at: &str| BotChannelMessage {
            id: BotChannelMessageId(id.into()),
            channel_id: ch_id.clone(),
            host_id: host.clone(),
            author_kind: BotChannelAuthorKind::User,
            author_bot_id: None,
            author_name: "Owner".into(),
            text: format!("msg {id}"),
            mentioned_bot_ids: Vec::new(),
            handoff_depth: 0,
            run_id: None,
            dispatches: Vec::new(),
            seq: None,
            created_at: created_at.into(),
        };

        // Live message arrives while initial fetch is in flight.
        state.apply_event(
            &host,
            &HostEvent::BotChannelMessageAppended {
                message: mk_msg("m_live", "2026-12-07T00:00:02Z"),
            },
        );
        state.set_channel_messages(&host, &ch_id, vec![mk_msg("m_old", "2026-12-07T00:00:01Z")]);
        let msgs = state.channel_messages(&host, &ch_id);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].id.0, "m_old");
        assert_eq!(msgs[1].id.0, "m_live");

        // Deleting channel tombstones it so late set_channel_messages is ignored.
        state.apply_event(
            &host,
            &HostEvent::BotChannelChanged {
                channel: ch,
                removed: true,
            },
        );
        state.set_channel_messages(
            &host,
            &ch_id,
            vec![mk_msg("m_resurrect", "2026-12-07T00:00:03Z")],
        );
        assert!(state.channel_messages(&host, &ch_id).is_empty());
    }

    #[test]
    fn round2_set_host_items_capacity_preserves_inflight_live_items_and_blocks_deleted_bot_setters()
    {
        let host = HostId("host_r2".into());
        let bot = sample_bot(&host, "bot_alive", "Alive Bot", 0);
        let bot_id = bot.id.clone();
        let deleted_bot_id = BotId("bot_deleted".into());
        let mut state = BotsState::new();
        state.set_host_bots(
            &host,
            BotListResult {
                bots: vec![bot],
                estop: BotEstopStatus::default(),
            },
        );

        // 1. Begin a host-wide items fetch, then receive a live BotItemChanged in flight,
        //    then deliver a huge snapshot exceeding MAX_LIVE_ITEM_SEQ_ENTRIES (2048).
        state.begin_host_items_fetch(&host, None);
        let live_item = sample_item(
            &host,
            &bot_id.0,
            "item_live_inflight",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        state.apply_event(&host, &HostEvent::BotItemChanged { item: live_item });

        let large_batch: Vec<BotItemSummary> = (0..2100)
            .map(|i| {
                sample_item(
                    &host,
                    &bot_id.0,
                    &format!("item_batch_{i:04}"),
                    1,
                    BotItemStatus::Done,
                    None,
                )
            })
            .collect();
        state.set_host_items(&host, None, large_batch);
        assert!(
            state
                .items
                .contains_key(&(host.clone(), BotItemId("item_live_inflight".into()))),
            "in-flight live item must survive set_host_items even when batch exceeds 2048 entries"
        );

        // 2. Per-Bot setters MUST ignore deleted/unknown Bots instead of resurrecting phantom badges.
        state.set_bot_learnings(
            &host,
            &deleted_bot_id,
            BotLearningListResult {
                proposals: vec![BotLearningProposal {
                    id: pigcode_protocol::BotLearningId("lp_ghost".into()),
                    host_id: host.clone(),
                    bot_id: deleted_bot_id.clone(),
                    kind: pigcode_protocol::BotLearningKind::MemoryReplace,
                    status: BotLearningStatus::Pending,
                    target_doc: "MEMORY.md".into(),
                    title: "Ghost".into(),
                    summary: "Should not resurrect".into(),
                    old_text: None,
                    proposed_text: "ghost".into(),
                    skill_slug: None,
                    skill_description: None,
                    fact_hash: "fh_ghost".into(),
                    source_thread_id: None,
                    decision_note: None,
                    created_at: "2026-12-07T00:00:00Z".into(),
                    updated_at: "2026-12-07T00:00:00Z".into(),
                    decided_at: None,
                }],
                forgotten_count: 3,
                last_reviewed_at: Some("2026-12-07T00:00:00Z".into()),
            },
        );
        assert_eq!(state.total_pending_learning_count(), 0);
        assert!(state.learnings_for_bot(&host, &deleted_bot_id).is_empty());

        state.set_bot_tasks(
            &host,
            &deleted_bot_id,
            vec![sample_task(
                &host,
                &deleted_bot_id.0,
                "th_ghost",
                BotTaskState::Running,
                "2026-12-07T00:00:00Z",
            )],
        );
        assert!(state.tasks_for_bot(&host, &deleted_bot_id).is_empty());

        state.set_bot_skills(
            &host,
            &deleted_bot_id,
            vec![BotSkillSummary {
                slug: "sk_ghost".into(),
                name: "ghost".into(),
                description: "ghost".into(),
                revision: 1,
                instructions: "ghost".into(),
                updated_at: "2026-12-07T00:00:00Z".into(),
            }],
        );
        assert!(state.skills_for_bot(&host, &deleted_bot_id).is_empty());
    }

    #[test]
    fn round3_concurrent_large_item_snapshots_never_evict_live_items_and_deleted_bots_never_resurrect()
     {
        let mut state = BotsState::new();
        let host_a = HostId("host_a".into());
        let host_b = HostId("host_b".into());
        let bot_live = BotId("bot_live".into());
        let bot_del = BotId("bot_del".into());

        state.set_host_bots(
            &host_a,
            BotListResult {
                bots: vec![
                    sample_bot(&host_a, &bot_live.0, "Live", 0),
                    sample_bot(&host_a, &bot_del.0, "ToDelete", 0),
                ],
                estop: BotEstopStatus::default(),
            },
        );
        state.set_host_bots(
            &host_b,
            BotListResult {
                bots: vec![sample_bot(&host_b, "bot_b", "PeerHost", 0)],
                estop: BotEstopStatus::default(),
            },
        );

        // 1. Overlapping host-wide + single-Bot fetches on host_a while a live item arrives,
        //    AND a 2100-item bulk snapshot lands on BOTH host_a and host_b before the single-Bot
        //    stale snapshot completes. `item_live_dual` must NEVER be evicted from `live_item_seq`!
        state.begin_host_items_fetch(&host_a, None);
        state.begin_host_items_fetch(&host_a, Some(&bot_live));
        let live_item = sample_item(
            &host_a,
            &bot_live.0,
            "item_live_dual",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        state.apply_event(&host_a, &HostEvent::BotItemChanged { item: live_item });

        let huge_a: Vec<BotItemSummary> = (0..2100)
            .map(|i| {
                sample_item(
                    &host_a,
                    &bot_live.0,
                    &format!("item_ha_{i:04}"),
                    1,
                    BotItemStatus::Done,
                    None,
                )
            })
            .collect();
        let huge_b: Vec<BotItemSummary> = (0..2100)
            .map(|i| {
                sample_item(
                    &host_b,
                    "bot_b",
                    &format!("item_hb_{i:04}"),
                    1,
                    BotItemStatus::Done,
                    None,
                )
            })
            .collect();
        state.set_host_items(&host_a, None, huge_a);
        state.set_host_items(&host_b, None, huge_b);
        // Now the stale single-Bot snapshot (started before `item_live_dual`) returns empty.
        state.set_host_items(&host_a, Some(&bot_live), Vec::new());
        assert!(
            state.has_item(&host_a, &BotItemId("item_live_dual".into())),
            "in-flight live item must survive overlapping 2100-item snapshots across hosts"
        );

        // 2. Delete `bot_del` -> tombstoned so late `set_bot_detail`, `set_host_items`,
        //    `merge_needs_you_items_at`, `set_host_pairings`, and stale events NEVER resurrect it.
        let del_summary = sample_bot(&host_a, &bot_del.0, "ToDelete", 0);
        state.apply_event(
            &host_a,
            &HostEvent::BotChanged {
                bot: del_summary.clone(),
                removed: true,
            },
        );
        assert!(state.bot(&host_a, &bot_del).is_none());

        state.set_bot_detail(&host_a, sample_detail(del_summary));
        assert!(
            state.bot(&host_a, &bot_del).is_none(),
            "late set_bot_detail must not resurrect deleted Bot"
        );

        let ghost_item = sample_item(
            &host_a,
            &bot_del.0,
            "item_ghost_del",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        state.set_host_items(&host_a, Some(&bot_del), vec![ghost_item.clone()]);
        state.merge_needs_you_items_at(
            &host_a,
            Some(&bot_del),
            vec![ghost_item],
            1_765_100_000_000,
        );
        assert!(!state.has_item(&host_a, &BotItemId("item_ghost_del".into())));

        state.set_host_pairings(
            &host_a,
            Some(&bot_del),
            vec![BotConnectorPairingSummary {
                code: "GHOST123".into(),
                connector_id: BotConnectorId("conn_del".into()),
                bot_id: bot_del.clone(),
                host_id: host_a.clone(),
                kind: pigcode_protocol::BotConnectorKind::Telegram,
                connector_name: "TG".into(),
                sender_id: "u1".into(),
                sender_label: "U1".into(),
                chat_id: None,
                status: BotConnectorPairingStatus::Pending,
                expires_at: "2099-01-01T00:00:00Z".into(),
                created_at: "2026-12-07T00:00:00Z".into(),
                resolved_at: None,
            }],
        );
        assert_eq!(state.total_pending_pairing_count(), 0);
    }

    #[test]
    fn round4_item_snapshot_watermarks_allow_deletions_block_resurrection_and_reset_on_reconnect() {
        let mut state = BotsState::new();
        let host = HostId("host_r4".into());
        let bot_a = BotId("bot_a".into());
        state.set_host_bots(
            &host,
            BotListResult {
                bots: vec![sample_bot(&host, &bot_a.0, "Alpha", 0)],
                estop: BotEstopStatus::default(),
            },
        );

        // 1. Seed two items via an authoritative host snapshot.
        let item_keep = sample_item(
            &host,
            &bot_a.0,
            "item_keep",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        let item_deleted = sample_item(
            &host,
            &bot_a.0,
            "item_deleted",
            2,
            BotItemStatus::NeedsYou,
            None,
        );
        state.begin_host_items_fetch(&host, None);
        state.set_host_items(&host, None, vec![item_keep.clone(), item_deleted.clone()]);
        assert!(state.has_item(&host, &BotItemId("item_keep".into())));
        assert!(state.has_item(&host, &BotItemId("item_deleted".into())));

        // 2. Start a second host snapshot while `item_deleted` is deleted on the Host and a new
        //    live `item_fresh` arrives concurrently via `BotItemChanged`.
        state.begin_host_items_fetch(&host, None);
        let item_fresh = sample_item(
            &host,
            &bot_a.0,
            "item_fresh",
            3,
            BotItemStatus::NeedsYou,
            None,
        );
        state.apply_event(
            &host,
            &HostEvent::BotItemChanged {
                item: item_fresh.clone(),
            },
        );
        // The snapshot contains only `item_keep` (omitting `item_deleted` AND predating `item_fresh`).
        state.set_host_items(&host, None, vec![item_keep.clone()]);
        assert!(
            state.has_item(&host, &BotItemId("item_keep".into())),
            "snapshot item must stay"
        );
        assert!(
            !state.has_item(&host, &BotItemId("item_deleted".into())),
            "item deleted on Host before snapshot started must be pruned"
        );
        assert!(
            state.has_item(&host, &BotItemId("item_fresh".into())),
            "live item arriving after snapshot started must survive"
        );

        // 3. After `mark_host_channels_pending_hydration` (offline/reconnect), watermarks reset so
        //    an authoritative post-reconnect snapshot cleanly drops items deleted while offline.
        state.mark_host_channels_pending_hydration(&host);
        state.begin_host_items_fetch(&host, None);
        state.set_host_items(&host, None, vec![item_keep]);
        assert!(
            !state.has_item(&host, &BotItemId("item_fresh".into())),
            "post-reconnect snapshot must drop items deleted while offline"
        );
    }

    #[test]
    fn round5_online_set_host_bots_preserves_item_seqs_overlapping_fetches_and_needs_you_isolation()
    {
        let mut state = BotsState::new();
        let host = HostId("host_r5".into());
        let bot_a = BotId("bot_a".into());
        let bot_list = BotListResult {
            bots: vec![sample_bot(&host, &bot_a.0, "Alpha", 0)],
            estop: BotEstopStatus::default(),
        };
        state.set_host_bots(&host, bot_list.clone());

        let item_keep = sample_item(
            &host,
            &bot_a.0,
            "item_keep",
            1,
            BotItemStatus::Working,
            None,
        );
        let tok_seed = state.begin_host_items_fetch(&host, None);
        state.set_host_items_for_fetch(&host, None, vec![item_keep.clone()], Some(tok_seed));

        // 1. Online `bot.list` refresh arrives while a full `bot.item.list` fetch is in flight and
        //    a live `BotItemChanged` card arrives concurrently: online `set_host_bots` must NOT
        //    destroy `host_items_fetch_seqs` or `item_seqs` for retained Bots.
        let tok_a = state.begin_host_items_fetch(&host, None);
        let item_live_1 = sample_item(
            &host,
            &bot_a.0,
            "item_live_1",
            2,
            BotItemStatus::NeedsYou,
            None,
        );
        state.apply_event(
            &host,
            &HostEvent::BotItemChanged {
                item: item_live_1.clone(),
            },
        );
        state.set_host_bots(&host, bot_list.clone());

        // 2. A concurrent filtered `merge_needs_you_items_at` and a second overlapping full fetch
        //    start before fetch A finishes: neither may steal fetch A's watermark.
        let _tok_ny = state.begin_needs_you_items_fetch(&host, None);
        state.merge_needs_you_items_at(&host, None, vec![item_live_1.clone()], 1_700_000_000_000);
        let tok_b = state.begin_host_items_fetch(&host, None);
        let item_live_2 = sample_item(
            &host,
            &bot_a.0,
            "item_live_2",
            3,
            BotItemStatus::NeedsYou,
            None,
        );
        state.apply_event(
            &host,
            &HostEvent::BotItemChanged {
                item: item_live_2.clone(),
            },
        );

        // Fetch A returns stale `[item_keep]`: BOTH `item_live_1` and `item_live_2` must survive.
        state.set_host_items_for_fetch(&host, None, vec![item_keep.clone()], Some(tok_a));
        assert!(state.has_item(&host, &BotItemId("item_live_1".into())));
        assert!(state.has_item(&host, &BotItemId("item_live_2".into())));

        // Fetch B (which started AFTER `item_live_1` and BEFORE `item_live_2`) returns `[item_keep]`:
        // `item_live_1` (deleted before B started) is pruned, while `item_live_2` survives.
        state.set_host_items_for_fetch(&host, None, vec![item_keep], Some(tok_b));
        assert!(!state.has_item(&host, &BotItemId("item_live_1".into())));
        assert!(state.has_item(&host, &BotItemId("item_live_2".into())));
    }

    #[test]
    fn round6_overlapping_fifo_fetches_do_not_retain_deleted_items_and_needs_you_token_matching() {
        let mut state = BotsState::new();
        let host = HostId("host_r6".into());
        let bot_a = BotId("bot_a".into());
        state.set_host_bots(
            &host,
            BotListResult {
                bots: vec![sample_bot(&host, &bot_a.0, "Alpha", 1)],
                estop: BotEstopStatus::default(),
            },
        );

        // 1. P1-4: Normal FIFO overlapping full fetches where `item_x` is deleted between Fetch A
        //    and Fetch B MUST prune `item_x` when Fetch B finishes (Fetch A must NOT stamp
        //    `item_x` with an arrival-time `batch_seq` exceeding Fetch B's start seq).
        let item_x = sample_item(&host, &bot_a.0, "item_x", 1, BotItemStatus::NeedsYou, None);
        let tok_seed = state.begin_host_items_fetch(&host, None);
        state.set_host_items_for_fetch(&host, None, vec![item_x.clone()], Some(tok_seed));
        assert!(state.has_item(&host, &BotItemId("item_x".into())));

        let tok_a = state.begin_host_items_fetch(&host, None);
        // `item_x` is deleted on Host before Fetch B starts.
        let tok_b = state.begin_host_items_fetch(&host, None);
        // Fetch A arrives FIRST with stale `[item_x]`.
        state.set_host_items_for_fetch(&host, None, vec![item_x.clone()], Some(tok_a));
        assert!(state.has_item(&host, &BotItemId("item_x".into())));
        // Fetch B arrives SECOND with `[]`: `item_x` MUST be pruned!
        state.set_host_items_for_fetch(&host, None, Vec::new(), Some(tok_b));
        assert!(
            !state.has_item(&host, &BotItemId("item_x".into())),
            "Round 6 P1-4: Fetch B must prune item_x deleted before Fetch B started"
        );

        // 2. P2-3: Out-of-order filtered `needs-you` fetches with explicit tokens + cancellation
        //    must NEVER misalign FIFO watermarks or prune a live card arriving between fetches.
        let ny_abandoned = state.begin_needs_you_items_fetch(&host, None);
        state.cancel_needs_you_items_fetch(&host, None, ny_abandoned);
        let ny_1 = state.begin_needs_you_items_fetch(&host, None);
        let item_live = sample_item(
            &host,
            &bot_a.0,
            "item_live_ny",
            2,
            BotItemStatus::NeedsYou,
            None,
        );
        state.apply_event(
            &host,
            &HostEvent::BotItemChanged {
                item: item_live.clone(),
            },
        );
        let ny_2 = state.begin_needs_you_items_fetch(&host, None);
        // Newer filtered fetch `ny_2` completes FIRST (containing `item_live`).
        state.merge_needs_you_items_at_for_fetch(
            &host,
            None,
            vec![item_live.clone()],
            1_700_000_000_000,
            Some(ny_2),
        );
        // Older filtered fetch `ny_1` completes SECOND (omitting `item_live`): explicit token
        // matching preserves `item_live` and keeps `needs_you_count == 1`.
        state.merge_needs_you_items_at_for_fetch(
            &host,
            None,
            Vec::new(),
            1_700_000_000_000,
            Some(ny_1),
        );
        assert!(
            state.has_item(&host, &BotItemId("item_live_ny".into())),
            "Round 6 P2-3: out-of-order older filtered fetch must not prune live item"
        );
        assert_eq!(state.bot_needs_you_count(&host, &bot_a), 1);
    }

    #[test]
    fn round7_hydrated_items_preserve_live_events_and_needs_you_completed_watermark_blocks_resurrection()
     {
        let mut state = BotsState::new();
        let host = HostId("host_r7".into());
        let bot_a = BotId("bot_a".into());
        state.set_host_bots(
            &host,
            BotListResult {
                bots: vec![sample_bot(&host, &bot_a.0, "Alpha", 1)],
                estop: BotEstopStatus::default(),
            },
        );

        // 1. P1-5: Seed cached item before disconnect, disconnect (clears `item_seqs` to 0),
        //    start an in-flight `begin_host_items_fetch`, receive a live `BotItemChanged` during
        //    the hydration window, then apply `merge_hydrated_host_items`:
        //    - stale offline item (`seq == 0`) is pruned;
        //    - live item (`seq >= 1`) survives;
        //    - in-flight `begin_host_items_fetch` token is NOT stolen!
        let stale_offline = sample_item(
            &host,
            &bot_a.0,
            "item_stale_offline",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        let baseline = sample_item(
            &host,
            &bot_a.0,
            "item_baseline",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        state.set_host_items(&host, None, vec![stale_offline, baseline.clone()]);
        state.mark_host_channels_pending_hydration(&host);

        let inflight_tok = state.begin_host_items_fetch(&host, None);
        let live_during_hydration = sample_item(
            &host,
            &bot_a.0,
            "item_live_hydration",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        state.apply_event(
            &host,
            &HostEvent::BotItemChanged {
                item: live_during_hydration.clone(),
            },
        );

        state.merge_hydrated_host_items(&host, vec![baseline.clone()]);
        assert!(
            !state.has_item(&host, &BotItemId("item_stale_offline".into())),
            "merge_hydrated_host_items must prune pre-disconnect items omitted from snapshot"
        );
        assert!(
            state.has_item(&host, &BotItemId("item_live_hydration".into())),
            "merge_hydrated_host_items must preserve live BotItemChanged arriving during hydration"
        );
        assert!(state.has_item(&host, &BotItemId("item_baseline".into())));
        // Now complete the in-flight fetch started BEFORE `live_during_hydration`: because
        // `merge_hydrated_host_items` did not steal `inflight_tok`, matching `inflight_tok`
        // STILL preserves `live_during_hydration`!
        state.set_host_items_for_fetch(&host, None, vec![baseline], Some(inflight_tok));
        assert!(
            state.has_item(&host, &BotItemId("item_live_hydration".into())),
            "in-flight fetch token must remain intact after merge_hydrated_host_items"
        );

        // 2. P2-6: Out-of-order filtered `needs-you` fetches (`ny_2` empty completes first ->
        //    `ny_1` stale containing deleted item completes second) MUST NOT resurrect deleted item!
        let item_x = sample_item(
            &host,
            &bot_a.0,
            "item_x_ny",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        let tok_seed = state.begin_host_items_fetch(&host, None);
        state.set_host_items_for_fetch(&host, None, vec![item_x.clone()], Some(tok_seed));
        assert_eq!(state.bot_needs_you_count(&host, &bot_a), 1);

        let ny_1 = state.begin_needs_you_items_fetch(&host, None);
        let ny_2 = state.begin_needs_you_items_fetch(&host, None);
        state.merge_needs_you_items_at_for_fetch(
            &host,
            None,
            Vec::new(),
            1_700_000_000_000,
            Some(ny_2),
        );
        assert!(!state.has_item(&host, &BotItemId("item_x_ny".into())));
        assert_eq!(state.bot_needs_you_count(&host, &bot_a), 0);

        state.merge_needs_you_items_at_for_fetch(
            &host,
            None,
            vec![item_x],
            1_700_000_000_000,
            Some(ny_1),
        );
        assert!(
            !state.has_item(&host, &BotItemId("item_x_ny".into())),
            "older out-of-order filtered fetch must not resurrect pruned NeedsYou item"
        );
        assert_eq!(state.bot_needs_you_count(&host, &bot_a), 0);
    }

    #[test]
    fn round8_full_fetch_respects_needs_you_watermark_and_invalidation_demotes_watermarks() {
        let mut state = BotsState::default();
        let host = HostId("host_r8_client".into());
        let bot_a = BotId("bot_r8_a".into());
        let bot_b = BotId("bot_r8_b".into());
        state.set_host_bots(
            &host,
            BotListResult {
                bots: vec![
                    sample_bot(&host, &bot_a.0, "Alpha", 1),
                    sample_bot(&host, &bot_b.0, "Beta", 1),
                ],
                estop: BotEstopStatus::default(),
            },
        );
        let item_x = sample_item(
            &host,
            &bot_a.0,
            "item_r8_x",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        let item_b = sample_item(
            &host,
            &bot_b.0,
            "item_r8_b",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        let tok_seed = state.begin_host_items_fetch(&host, None);
        state.set_host_items_for_fetch(
            &host,
            None,
            vec![item_x.clone(), item_b.clone()],
            Some(tok_seed),
        );

        // 1. R8-P1-13: Start full fetch BEFORE filtered NeedsYou fetch; filtered fetch completes
        //    empty (pruning `item_x`) -> older full fetch MUST NOT resurrect `item_x`!
        let full_1 = state.begin_host_items_fetch(&host, None);
        let ny_2 = state.begin_needs_you_items_fetch(&host, None);
        state.merge_needs_you_items_at_for_fetch(
            &host,
            None,
            vec![item_b.clone()],
            1_700_000_000_000,
            Some(ny_2),
        );
        assert!(!state.has_item(&host, &BotItemId("item_r8_x".into())));
        assert_eq!(state.bot_needs_you_count(&host, &bot_a), 0);

        state.set_host_items_for_fetch(
            &host,
            None,
            vec![item_x.clone(), item_b.clone()],
            Some(full_1),
        );
        assert!(
            !state.has_item(&host, &BotItemId("item_r8_x".into())),
            "older full fetch completing after newer NeedsYou prune must not resurrect pruned NeedsYou item"
        );
        assert_eq!(state.bot_needs_you_count(&host, &bot_a), 0);

        // 2. R8-P2-6: Partial `invalidate_items_for_bots(&host, &[bot_a])` must demote host-wide
        //    completed watermarks so subsequent `merge_hydrated_host_items` keeps surviving items
        //    for `bot_a` instead of silently dropping them under the stale host watermark!
        let item_home_a = sample_item(
            &host,
            &bot_a.0,
            "item_r8_home_a",
            2,
            BotItemStatus::NeedsYou,
            None,
        );
        state.invalidate_items_for_bots(&host, std::slice::from_ref(&bot_a));
        state.merge_hydrated_host_items(&host, vec![item_home_a.clone(), item_b.clone()]);
        assert!(
            state.has_item(&host, &BotItemId("item_r8_home_a".into())),
            "surviving bot_a item must not be dropped by stale host completed watermark after partial invalidation"
        );
        assert!(state.has_item(&host, &BotItemId("item_r8_b".into())));

        // 3. `set_host_bots` must prune orphaned `bot_needs_you_completed_start_seq` for removed bots.
        let ny_b = state.begin_needs_you_items_fetch(&host, Some(&bot_b));
        state.merge_needs_you_items_at_for_fetch(
            &host,
            Some(&bot_b),
            Vec::new(),
            1_700_000_000_000,
            Some(ny_b),
        );
        assert!(
            state
                .bot_needs_you_completed_start_seq
                .contains_key(&(host.clone(), bot_b.clone()))
        );
        state.set_host_bots(
            &host,
            BotListResult {
                bots: vec![sample_bot(&host, &bot_a.0, "Alpha", 1)],
                estop: BotEstopStatus::default(),
            },
        );
        assert!(
            !state
                .bot_needs_you_completed_start_seq
                .contains_key(&(host, bot_b)),
            "set_host_bots must prune bot_needs_you_completed_start_seq for removed bots"
        );
    }

    #[test]
    fn round9_set_host_bots_demotes_host_watermarks_when_new_bots_appear() {
        let mut state = BotsState::default();
        let host = HostId("host_r9_new_bot".into());
        let bot_a = BotId("bot_r9_a".into());
        let bot_b = BotId("bot_r9_b".into());

        // Host starts with `[bot_a]` and completes a host-wide fetch (sets host completed seq = 1).
        state.set_host_bots(
            &host,
            BotListResult {
                bots: vec![sample_bot(&host, &bot_a.0, "Alpha", 0)],
                estop: BotEstopStatus::default(),
            },
        );
        let full_1 = state.begin_host_items_fetch(&host, None);
        let item_a1 = sample_item(
            &host,
            &bot_a.0,
            "item_r9_a1",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        state.set_host_items_for_fetch(&host, None, vec![item_a1.clone()], Some(full_1));

        // Now a brand-new `bot_b` appears on the same host (without a disconnect reset) and
        // `merge_hydrated_host_items` delivers `bot_b`'s item (`fetch_start_seq = 0`).
        state.set_host_bots(
            &host,
            BotListResult {
                bots: vec![
                    sample_bot(&host, &bot_a.0, "Alpha", 1),
                    sample_bot(&host, &bot_b.0, "Beta", 1),
                ],
                estop: BotEstopStatus::default(),
            },
        );
        let item_b1 = sample_item(
            &host,
            &bot_b.0,
            "item_r9_b1",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        state.merge_hydrated_host_items(&host, vec![item_a1, item_b1]);
        assert!(
            state.has_item(&host, &BotItemId("item_r9_b1".into())),
            "R9-P2-5: items for newly discovered Bot must not be dropped by prior host watermark"
        );
        assert_eq!(state.bot_needs_you_count(&host, &bot_b), 1);
    }

    #[test]
    fn round10_new_bot_via_bot_changed_and_set_bot_detail_demotes_host_watermarks_and_hydration() {
        let mut state = BotsState::default();
        let host = HostId("host_r10_demote".into());
        let bot_a = BotId("bot_r10_a".into());
        let bot_b = BotId("bot_r10_b".into());
        let bot_c = BotId("bot_r10_c".into());

        // Hydrate `[bot_a]` with a host-wide fetch (sets `hydrated_item_hosts` + host completed seq).
        state.set_host_bots(
            &host,
            BotListResult {
                bots: vec![sample_bot(&host, &bot_a.0, "Alpha", 0)],
                estop: BotEstopStatus::default(),
            },
        );
        let full_1 = state.begin_host_items_fetch(&host, None);
        let item_a1 = sample_item(
            &host,
            &bot_a.0,
            "item_r10_a1",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        state.set_host_items_for_fetch(&host, None, vec![item_a1.clone()], Some(full_1));

        // 1. Live `HostEvent::BotChanged` inserts `bot_b` (`needs_you_count = 1`) BEFORE `set_host_bots`.
        let b_summary = sample_bot(&host, &bot_b.0, "Beta", 1);
        state.apply_event_at(
            &host,
            &HostEvent::BotChanged {
                bot: b_summary.clone(),
                removed: false,
            },
            1_000,
        );
        assert_eq!(
            state.bot_needs_you_count(&host, &bot_b),
            1,
            "R10-P2-5: brand-new Bot inserted via BotChanged must fall back to server needs_you_count"
        );
        // Subsequent `set_host_bots` + `merge_hydrated_host_items(fetch_start_seq = 0)` must NOT drop `item_b1`.
        state.set_host_bots(
            &host,
            BotListResult {
                bots: vec![sample_bot(&host, &bot_a.0, "Alpha", 1), b_summary],
                estop: BotEstopStatus::default(),
            },
        );
        let item_b1 = sample_item(
            &host,
            &bot_b.0,
            "item_r10_b1",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        state.merge_hydrated_host_items(&host, vec![item_a1.clone(), item_b1.clone()]);
        assert!(
            state.has_item(&host, &BotItemId("item_r10_b1".into())),
            "R10-P2-5: merge_hydrated_host_items must NOT drop item_b1 after BotChanged pre-inserted bot_b"
        );

        // 2. Re-hydrate host-wide items, then insert `bot_c` via `set_bot_detail`.
        let full_2 = state.begin_host_items_fetch(&host, None);
        state.set_host_items_for_fetch(
            &host,
            None,
            vec![item_a1.clone(), item_b1.clone()],
            Some(full_2),
        );
        let c_summary = sample_bot(&host, &bot_c.0, "Gamma", 2);
        let c_detail = sample_detail(c_summary);
        state.set_bot_detail(&host, c_detail);
        assert_eq!(
            state.bot_needs_you_count(&host, &bot_c),
            2,
            "R10-P2-5: brand-new Bot inserted via set_bot_detail must demote hydrated_item_hosts"
        );
        let item_c1 = sample_item(
            &host,
            &bot_c.0,
            "item_r10_c1",
            1,
            BotItemStatus::NeedsYou,
            None,
        );
        state.merge_hydrated_host_items(&host, vec![item_a1, item_b1, item_c1]);
        assert!(
            state.has_item(&host, &BotItemId("item_r10_c1".into())),
            "R10-P2-5: merge_hydrated_host_items must NOT drop item_c1 after set_bot_detail pre-inserted bot_c"
        );
    }

    #[test]
    fn bot05_and_bot07_dispatch_precedence_and_315_message_backward_pagination() {
        use pigcode_protocol::{BotChannelAuthorKind, RunId};

        let host = HostId("local".to_owned());
        let ch_id = BotChannelId("chn_page_01".to_owned());
        let bot_a = BotId("bot_a".to_owned());
        let bot_b = BotId("bot_b".to_owned());
        let mut state = BotsState::new();

        // Seed channel + 315 synthetic messages split into 4 pages (newest 100, then 100, 100, 15).
        let make_msg = |idx: usize| BotChannelMessage {
            id: BotChannelMessageId(format!("cmsg_{idx:04}")),
            channel_id: ch_id.clone(),
            host_id: host.clone(),
            author_kind: BotChannelAuthorKind::User,
            author_bot_id: None,
            author_name: "你".into(),
            text: format!("message #{idx}"),
            mentioned_bot_ids: Vec::new(),
            handoff_depth: 0,
            run_id: None,
            dispatches: Vec::new(),
            seq: Some(idx as u64),
            created_at: format!(
                "2026-12-10T{:02}:{:02}:{:02}.000Z",
                idx / 3600,
                (idx % 3600) / 60,
                idx % 60
            ),
        };
        let all: Vec<BotChannelMessage> = (1..=315).map(make_msg).collect();

        // Page 1 (latest 100: 216..=315)
        state.merge_channel_messages_page(
            &host,
            &ch_id,
            all[215..315].to_vec(),
            true,
            Some(BotChannelMessageId("cmsg_0216".into())),
            false,
        );
        assert_eq!(state.channel_messages(&host, &ch_id).len(), 100);
        assert!(state.channel_has_more(&host, &ch_id));
        assert_eq!(
            state.channel_next_before_message_id(&host, &ch_id),
            Some(&BotChannelMessageId("cmsg_0216".into()))
        );

        // Page 2 (116..=215)
        state.merge_channel_messages_page(
            &host,
            &ch_id,
            all[115..215].to_vec(),
            true,
            Some(BotChannelMessageId("cmsg_0116".into())),
            true,
        );
        // Page 3 (16..=115)
        state.merge_channel_messages_page(
            &host,
            &ch_id,
            all[15..115].to_vec(),
            true,
            Some(BotChannelMessageId("cmsg_0016".into())),
            true,
        );
        // Page 4 (1..=15)
        state.merge_channel_messages_page(&host, &ch_id, all[0..15].to_vec(), false, None, true);

        let loaded = state.channel_messages(&host, &ch_id);
        assert_eq!(
            loaded.len(),
            315,
            "all 315 paginated messages must be retained"
        );
        assert_eq!(loaded.first().unwrap().id.0, "cmsg_0001");
        assert_eq!(loaded.last().unwrap().id.0, "cmsg_0315");
        assert!(!state.channel_has_more(&host, &ch_id));

        // Pull-to-refresh latest page must NOT wipe out older loaded messages or cursor state!
        state.merge_channel_messages_page(
            &host,
            &ch_id,
            all[215..315].to_vec(),
            true,
            Some(BotChannelMessageId("cmsg_0216".into())),
            false,
        );
        assert_eq!(state.channel_messages(&host, &ch_id).len(), 315);
        assert!(!state.channel_has_more(&host, &ch_id));

        // BOT-05: Dispatch lifecycle precedence via BotChannelDispatchChanged events.
        let src_id = BotChannelMessageId("cmsg_0315".into());
        let make_dispatch =
            |bot: &BotId, status: BotChannelDispatchStatus, ts: &str, reason: Option<&str>| {
                BotChannelDispatch {
                    id: format!("disp_{}_{}", src_id.0, bot.0),
                    host_id: host.clone(),
                    channel_id: ch_id.clone(),
                    source_message_id: src_id.clone(),
                    bot_id: bot.clone(),
                    bot_name: bot.0.clone(),
                    run_id: Some(RunId("run_1".into())),
                    thread_id: Some(ThreadId("th_1".into())),
                    reply_message_id: None,
                    status,
                    reason: reason.map(ToOwned::to_owned),
                    attempt: Some(1),
                    created_at: "2026-12-10T10:00:00.000Z".into(),
                    updated_at: ts.into(),
                }
            };

        // Bot A queued -> completed; stale running must NOT regress completed.
        state.apply_event_at(
            &host,
            &HostEvent::BotChannelDispatchChanged {
                dispatch: make_dispatch(
                    &bot_a,
                    BotChannelDispatchStatus::Queued,
                    "2026-12-10T10:00:01Z",
                    None,
                ),
            },
            1_000,
        );
        assert_eq!(state.active_channel_dispatches(&host, &ch_id).len(), 1);
        state.apply_event_at(
            &host,
            &HostEvent::BotChannelDispatchChanged {
                dispatch: make_dispatch(
                    &bot_a,
                    BotChannelDispatchStatus::Completed,
                    "2026-12-10T10:00:05Z",
                    None,
                ),
            },
            1_005,
        );
        state.apply_event_at(
            &host,
            &HostEvent::BotChannelDispatchChanged {
                dispatch: make_dispatch(
                    &bot_a,
                    BotChannelDispatchStatus::Running,
                    "2026-12-10T10:00:03Z",
                    None,
                ),
            },
            1_006,
        );
        assert!(state.active_channel_dispatches(&host, &ch_id).is_empty());

        // The old failure and new attempt can share the same timestamp.
        let old_failure = HostEvent::BotChannelDispatchChanged {
            dispatch: make_dispatch(
                &bot_b,
                BotChannelDispatchStatus::Failed,
                "2026-12-10T10:00:04Z",
                Some("Agent 启动失败"),
            ),
        };
        state.apply_event_at(&host, &old_failure, 1_004);
        let mut retry_dispatch = make_dispatch(
            &bot_b,
            BotChannelDispatchStatus::Queued,
            "2026-12-10T10:00:04Z",
            None,
        );
        retry_dispatch.run_id = Some(RunId("run_retry_2".into()));
        retry_dispatch.attempt = Some(2);
        state.apply_event_at(
            &host,
            &HostEvent::BotChannelDispatchChanged {
                dispatch: retry_dispatch,
            },
            1_010,
        );
        state.apply_event_at(&host, &old_failure, 1_011);
        let active = state.active_channel_dispatches(&host, &ch_id);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].bot_id, bot_b);
        assert_eq!(active[0].status, BotChannelDispatchStatus::Queued);
        assert_eq!(active[0].attempt, Some(2));
    }

    #[test]
    fn p2_5_channel_disjoint_reconnect_large_history_no_shrink_and_same_ms_seq_order() {
        use pigcode_protocol::BotChannelAuthorKind;

        let host = HostId("local".to_owned());
        let ch_id = BotChannelId("chn_p2_5".to_owned());
        let make_msg = |seq: u64, id: String, created_at: &str| BotChannelMessage {
            id: BotChannelMessageId(id),
            channel_id: ch_id.clone(),
            host_id: host.clone(),
            author_kind: BotChannelAuthorKind::User,
            author_bot_id: None,
            author_name: "你".into(),
            text: format!("msg #{seq}"),
            mentioned_bot_ids: Vec::new(),
            handoff_depth: 0,
            run_id: None,
            dispatches: Vec::new(),
            seq: Some(seq),
            created_at: created_at.to_owned(),
        };

        // 1. Disjoint reconnect gap: 50 cached (1..=50), 150 added offline (51..=200), reconnect
        //    fetches latest 100 (101..=200, has_more=true, next_before=101).
        let mut state = BotsState::new();
        let all_200: Vec<BotChannelMessage> = (1..=200u64)
            .map(|i| make_msg(i, format!("cmsg_{i:04}"), "2026-12-11T00:00:00.000Z"))
            .collect();
        state.merge_channel_messages_page(
            &host,
            &ch_id,
            all_200[0..50].to_vec(),
            false,
            None,
            false,
        );
        assert_eq!(state.channel_messages(&host, &ch_id).len(), 50);
        assert!(!state.channel_has_more(&host, &ch_id));

        // Reconnect returns latest 100 (101..=200), disjoint from 1..=50.
        state.merge_channel_messages_page(
            &host,
            &ch_id,
            all_200[100..200].to_vec(),
            true,
            Some(BotChannelMessageId("cmsg_0101".into())),
            false,
        );
        assert_eq!(
            state.channel_messages(&host, &ch_id).len(),
            100,
            "disjoint older island 1..=50 must be dropped so no middle gap exists"
        );
        assert!(state.channel_has_more(&host, &ch_id));
        assert_eq!(
            state.channel_next_before_message_id(&host, &ch_id),
            Some(&BotChannelMessageId("cmsg_0101".into()))
        );
        // Load older page (1..=100) recovers ALL 200 contiguous messages with zero gaps/dups!
        state.merge_channel_messages_page(
            &host,
            &ch_id,
            all_200[0..100].to_vec(),
            false,
            None,
            true,
        );
        let recovered = state.channel_messages(&host, &ch_id);
        assert_eq!(recovered.len(), 200);
        for (idx, msg) in recovered.iter().enumerate() {
            assert_eq!(msg.seq, Some((idx + 1) as u64));
        }

        // 2. Large history (> 500 AND > 2,500): loading older pages past 2,500 must NEVER crop
        //    freshly loaded older messages, AND live append after cursor exhaustion must NEVER
        //    shrink expanded history back down to 500!
        let mut big = BotsState::new();
        let total = 2_650u64;
        let all_big: Vec<BotChannelMessage> = (1..=total)
            .map(|i| {
                // Reverse lexicographical IDs sharing the exact same millisecond timestamp to also
                // prove `seq` (Host rowid) keeps strict chronological order over random UUIDs!
                let rev_id = format!("cmsg_{:06}", 999_999 - i);
                make_msg(i, rev_id, "2026-12-11T01:00:00.000Z")
            })
            .collect();
        let mut end = total as usize;
        let mut first_page = true;
        while end > 0 {
            let start = end.saturating_sub(100);
            let page = all_big[start..end].to_vec();
            let has_more = start > 0;
            let next_cursor = has_more.then(|| page[0].id.clone());
            big.merge_channel_messages_page(
                &host,
                &ch_id,
                page,
                has_more,
                next_cursor,
                !first_page,
            );
            first_page = false;
            end = start;
        }
        assert_eq!(
            big.channel_messages(&host, &ch_id).len(),
            total as usize,
            "all 2,650 paginated messages must be retained without cropping older pages"
        );
        assert!(!big.channel_has_more(&host, &ch_id));

        // Now receive a live message after pagination cursor is exhausted (`has_more == false`):
        // must NOT shrink expanded history back to 500!
        big.apply_event(
            &host,
            &HostEvent::BotChannelMessageAppended {
                message: make_msg(
                    total + 1,
                    "cmsg_000001_live".into(),
                    "2026-12-11T01:00:00.000Z",
                ),
            },
        );
        let after_live = big.channel_messages(&host, &ch_id);
        assert_eq!(
            after_live.len(),
            (total + 1) as usize,
            "live append after cursor exhaustion must NOT shrink expanded history back to 500"
        );
        for (idx, msg) in after_live.iter().enumerate() {
            assert_eq!(
                msg.seq,
                Some((idx + 1) as u64),
                "same-ms messages must preserve exact Host rowid/seq order at index {idx}"
            );
        }

        // 3. P2-2: Reconnect where early live event `#200` (and `#201`) arrive BEFORE latest page
        //    `101..=200` on cached `1..=50`. Single-item overlap at `#200` MUST NOT trick the
        //    reducer into retaining disconnected `1..=50` with frozen `has_more = false`!
        let mut live_first = BotsState::new();
        live_first.merge_channel_messages_page(
            &host,
            &ch_id,
            all_200[0..50].to_vec(),
            false,
            None,
            false,
        );
        // Live #200 and #201 arrive before the latest-page hydration RPC completes!
        let msg_201 = make_msg(201, "cmsg_0201".into(), "2026-12-11T00:00:00.000Z");
        live_first.apply_event(
            &host,
            &HostEvent::BotChannelMessageAppended {
                message: all_200[199].clone(),
            },
        );
        live_first.apply_event(
            &host,
            &HostEvent::BotChannelMessageAppended {
                message: msg_201.clone(),
            },
        );
        assert_eq!(live_first.channel_messages(&host, &ch_id).len(), 52);
        // Latest page 101..=200 arrives with `has_more = true, next_before = cmsg_0101`.
        live_first.merge_channel_messages_page(
            &host,
            &ch_id,
            all_200[100..200].to_vec(),
            true,
            Some(BotChannelMessageId("cmsg_0101".into())),
            false,
        );
        assert_eq!(
            live_first.channel_messages(&host, &ch_id).len(),
            101,
            "P2-2: disconnected 1..=50 must be dropped while keeping 101..=200 + live #201"
        );
        assert!(
            live_first.channel_has_more(&host, &ch_id),
            "P2-2: has_more must reset to true so 51..=100 remain reachable"
        );
        assert_eq!(
            live_first.channel_next_before_message_id(&host, &ch_id),
            Some(&BotChannelMessageId("cmsg_0101".into()))
        );
        // Loading older page 1..=100 recovers ALL 201 contiguous messages!
        live_first.merge_channel_messages_page(
            &host,
            &ch_id,
            all_200[0..100].to_vec(),
            false,
            None,
            true,
        );
        let all_recovered = live_first.channel_messages(&host, &ch_id);
        assert_eq!(all_recovered.len(), 201);
        for (idx, msg) in all_recovered.iter().enumerate() {
            assert_eq!(msg.seq, Some((idx + 1) as u64));
        }

        // Interleaved rowids still form a continuous channel history when fetched pages overlap.
        let sparse: Vec<_> = all_200
            .iter()
            .cloned()
            .map(|mut message| {
                message.seq = message.seq.map(|seq| seq * 2);
                message
            })
            .collect();
        let mut state = BotsState::new();
        let cursor = Some(sparse[100].id.clone());
        state.merge_channel_messages_page(
            &host,
            &ch_id,
            sparse[100..].to_vec(),
            true,
            cursor.clone(),
            false,
        );
        state.merge_channel_messages_page(&host, &ch_id, sparse[..100].to_vec(), false, None, true);
        state.merge_channel_messages_page(
            &host,
            &ch_id,
            sparse[100..].to_vec(),
            true,
            cursor,
            false,
        );
        assert_eq!(state.channel_messages(&host, &ch_id).len(), 200);
        assert!(!state.channel_has_more(&host, &ch_id));

        // 4. P2-2: Strict total order across mixed legacy (`seq: None`) and sequenced (`seq: Some`)
        //    messages sharing the exact same millisecond timestamp — verify reflexivity,
        //    antisymmetry, and transitivity across every triple!
        let mixed = vec![
            BotChannelMessage {
                seq: Some(10),
                ..make_msg(10, "a_id".into(), "2026-12-11T02:00:00.000Z")
            },
            BotChannelMessage {
                seq: None,
                ..make_msg(0, "b_id".into(), "2026-12-11T02:00:00.000Z")
            },
            BotChannelMessage {
                seq: Some(5),
                ..make_msg(5, "c_id".into(), "2026-12-11T02:00:00.000Z")
            },
            BotChannelMessage {
                seq: None,
                ..make_msg(0, "a_id_legacy".into(), "2026-12-11T02:00:00.000Z")
            },
            BotChannelMessage {
                seq: Some(1),
                ..make_msg(1, "z_id".into(), "2026-12-11T02:00:01.000Z")
            },
        ];
        for a in &mixed {
            assert_eq!(compare_channel_messages(a, a), std::cmp::Ordering::Equal);
            for b in &mixed {
                assert_eq!(
                    compare_channel_messages(a, b),
                    compare_channel_messages(b, a).reverse()
                );
                for c in &mixed {
                    let ab = compare_channel_messages(a, b);
                    let bc = compare_channel_messages(b, c);
                    let ac = compare_channel_messages(a, c);
                    if ab != std::cmp::Ordering::Greater && bc != std::cmp::Ordering::Greater {
                        assert_ne!(
                            ac,
                            std::cmp::Ordering::Greater,
                            "P2-2: comparator violated transitivity on ({:?}, {:?}, {:?})",
                            a.id,
                            b.id,
                            c.id
                        );
                    }
                }
            }
        }
    }
}
