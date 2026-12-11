import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../core/formatters.dart';
import 'providers.dart';

/// Maximum number of recent routine runs retained per Bot in client memory.
const int _maxCachedRoutineRunsPerBot = 50;

/// Maximum concurrent `bot.task.list` requests dispatched during `refresh()`.
const int _activeTaskHydrationChunkSize = 4;

extension BotTopicHistory on BotTaskSummary {
  bool get _needsEvidence =>
      hasConversation == null &&
      title == '新话题' &&
      state == BotTaskState.idle &&
      projectId == null &&
      worktreeId == null &&
      routineId == null &&
      !isArchivedTopic;

  bool get visibleInHistory => hasConversation ?? !_needsEvidence;

  BotTaskSummary _withEvidence(bool started) =>
      BotTaskSummary.fromJson({...toJson(), 'hasConversation': started});
}

/// Returns `true` when [item] carries a non-empty `snoozedUntil` timestamp
/// strictly after [now], failing closed (`true`) on unparseable timestamps to
/// stay aligned with Rust `pigcode-client`.
bool isBotItemSnoozed(BotItemSummary item, DateTime now) {
  final raw = item.snoozedUntil?.trim();
  if (raw == null || raw.isEmpty) {
    return false;
  }
  final until = DateTime.tryParse(raw);
  if (until == null) {
    return true;
  }
  return until.toUtc().isAfter(now.toUtc());
}

/// Cached per-host Bots snapshot enabling fast host switching while preserving
/// strict active-host isolation.
final class HostBotsSnapshot {
  const HostBotsSnapshot({
    required this.hostId,
    this.bots = const <BotSummary>[],
    this.detailsByBot = const <BotId, BotDetail>{},
    this.items = const <BotItemSummary>[],
    this.tasksByBot = const <BotId, List<BotTaskSummary>>{},
    this.routinesByBot = const <BotId, BotRoutineListResult>{},
    this.learningsByBot = const <BotId, List<BotLearningProposal>>{},
    this.pairings = const <BotConnectorPairingSummary>[],
    this.channels = const <BotChannelSummary>[],
    this.channelMessagesById = const <BotChannelId, List<BotChannelMessage>>{},
    this.channelHasMoreById = const <BotChannelId, bool>{},
    this.channelNextBeforeById = const <BotChannelId, BotChannelMessageId>{},
    this.channelFetchedTailById = const <BotChannelId, BotChannelMessageId>{},
    this.estop = const BotEstopStatus(engaged: false),
    this.hasLoadedItems = false,
    this.hasLoadedChannels = false,
  });

  final HostId hostId;
  final List<BotSummary> bots;
  final Map<BotId, BotDetail> detailsByBot;
  final List<BotItemSummary> items;
  final Map<BotId, List<BotTaskSummary>> tasksByBot;
  final Map<BotId, BotRoutineListResult> routinesByBot;
  final Map<BotId, List<BotLearningProposal>> learningsByBot;
  final List<BotConnectorPairingSummary> pairings;
  final List<BotChannelSummary> channels;
  final Map<BotChannelId, List<BotChannelMessage>> channelMessagesById;
  final Map<BotChannelId, bool> channelHasMoreById;
  final Map<BotChannelId, BotChannelMessageId> channelNextBeforeById;
  final Map<BotChannelId, BotChannelMessageId> channelFetchedTailById;
  final BotEstopStatus estop;
  final bool hasLoadedItems;
  final bool hasLoadedChannels;
}

/// Immutable state for Mobile Bots fleet, `待你处理` (`NeedsYou`) decision inbox,
/// side tasks, routines, learning review, 8-digit DM pairings, group channels,
/// and global fail-safe `ESTOP`.
final class BotsState {
  const BotsState({
    this.hostId,
    this.bots = const <BotSummary>[],
    this.detailsByBot = const <BotId, BotDetail>{},
    this.items = const <BotItemSummary>[],
    this.tasksByBot = const <BotId, List<BotTaskSummary>>{},
    this.routinesByBot = const <BotId, BotRoutineListResult>{},
    this.learningsByBot = const <BotId, List<BotLearningProposal>>{},
    this.pairings = const <BotConnectorPairingSummary>[],
    this.channels = const <BotChannelSummary>[],
    this.channelMessagesById = const <BotChannelId, List<BotChannelMessage>>{},
    this.channelHasMoreById = const <BotChannelId, bool>{},
    this.channelNextBeforeById = const <BotChannelId, BotChannelMessageId>{},
    this.channelFetchedTailById = const <BotChannelId, BotChannelMessageId>{},
    this.estop = const BotEstopStatus(engaged: false),
    this.focusedItemId,
    this.hasLoadedItems = false,
    this.hasLoadedChannels = false,
    this.snoozeTick = 0,
    this.isLoading = false,
    this.isSubmittingEstop = false,
    this.submittingItemIds = const <BotItemId>{},
    this.togglingRoutineIds = const <BotRoutineId>{},
    this.runningRoutineIds = const <BotRoutineId>{},
    this.loadingBotIds = const <BotId>{},
    this.creatingTaskBotIds = const <BotId>{},
    this.startingTopicBotIds = const <BotId>{},
    this.compactingThreadIds = const <ThreadId>{},
    this.archivingThreadIds = const <ThreadId>{},
    this.decidingLearningIds = const <BotLearningId>{},
    this.resolvingPairingCodes = const <String>{},
    this.loadingChannelIds = const <BotChannelId>{},
    this.loadingOlderChannelIds = const <BotChannelId>{},
    this.sendingChannelIds = const <BotChannelId>{},
    this.retryingChannelMessageKeys = const <String>{},
    this.errorMessage,
    this.cachedByHost = const <HostId, HostBotsSnapshot>{},
  });

  final HostId? hostId;
  final List<BotSummary> bots;
  final Map<BotId, BotDetail> detailsByBot;
  final List<BotItemSummary> items;
  final Map<BotId, List<BotTaskSummary>> tasksByBot;
  final Map<BotId, BotRoutineListResult> routinesByBot;
  final Map<BotId, List<BotLearningProposal>> learningsByBot;
  final List<BotConnectorPairingSummary> pairings;
  final List<BotChannelSummary> channels;
  final Map<BotChannelId, List<BotChannelMessage>> channelMessagesById;
  final Map<BotChannelId, bool> channelHasMoreById;
  final Map<BotChannelId, BotChannelMessageId> channelNextBeforeById;

  /// Newest message covered by the last server page, excluding live appends.
  final Map<BotChannelId, BotChannelMessageId> channelFetchedTailById;
  final BotEstopStatus estop;
  final BotItemId? focusedItemId;
  final bool hasLoadedItems;
  final bool hasLoadedChannels;

  /// Monotonic counter incremented when a snoozed `NeedsYou` item expires so
  /// watchers rebuild and resurface expired items without polling.
  final int snoozeTick;
  final bool isLoading;
  final bool isSubmittingEstop;
  final Set<BotItemId> submittingItemIds;
  final Set<BotRoutineId> togglingRoutineIds;
  final Set<BotRoutineId> runningRoutineIds;
  final Set<BotId> loadingBotIds;
  final Set<BotId> creatingTaskBotIds;
  final Set<BotId> startingTopicBotIds;
  final Set<ThreadId> compactingThreadIds;
  final Set<ThreadId> archivingThreadIds;
  final Set<BotLearningId> decidingLearningIds;
  final Set<String> resolvingPairingCodes;
  final Set<BotChannelId> loadingChannelIds;
  final Set<BotChannelId> loadingOlderChannelIds;
  final Set<BotChannelId> sendingChannelIds;
  final Set<String> retryingChannelMessageKeys;
  final String? errorMessage;
  final Map<HostId, HostBotsSnapshot> cachedByHost;

  /// Active unsnoozed `NeedsYou` items for the active Host, placing
  /// [focusedItemId] first (if present) and sorting remaining items newest-first.
  List<BotItemSummary> activeNeedsYouItems(DateTime now) {
    final active = items
        .where(
          (item) =>
              item.status == BotItemStatus.needsYou &&
              !isBotItemSnoozed(item, now),
        )
        .toList(growable: false);
    active.sort((a, b) => _compareNeedsYouItems(a, b, focusedItemId));
    return active;
  }

  /// Live count of active unsnoozed `NeedsYou` items for the active Host.
  ///
  /// Falls back to summing each Bot's `needsYouCount` when `bot.item.list` has
  /// not yet hydrated (never letting a single partial `bot.item.changed` zero
  /// out other Bots' counts).
  int needsYouCount(DateTime now) {
    if (hasLoadedItems) {
      return activeNeedsYouItems(now).length;
    }
    var total = 0;
    final hydratedBotIds = <BotId>{};
    for (final item in items) {
      hydratedBotIds.add(item.botId);
      if (item.status == BotItemStatus.needsYou &&
          !isBotItemSnoozed(item, now)) {
        total += 1;
      }
    }
    for (final bot in bots) {
      if (!hydratedBotIds.contains(bot.id)) {
        total += bot.needsYouCount;
      }
    }
    return total;
  }

  /// Live unsnoozed `NeedsYou` item count for a specific [botId].
  int botNeedsYouCount(BotId botId, DateTime now) {
    if (hasLoadedItems || items.any((item) => item.botId == botId)) {
      var count = 0;
      for (final item in items) {
        if (item.botId == botId &&
            item.status == BotItemStatus.needsYou &&
            !isBotItemSnoozed(item, now)) {
          count += 1;
        }
      }
      return count;
    }
    return findBot(botId)?.needsYouCount ?? 0;
  }

  /// Pending learning proposals for a specific [botId].
  List<BotLearningProposal> pendingLearningsForBot(BotId botId) =>
      (learningsByBot[botId] ?? const <BotLearningProposal>[])
          .where((p) => p.status == BotLearningStatus.pending)
          .toList(growable: false);

  /// All pending learning proposals across every Bot on this Host.
  List<BotLearningProposal> get allPendingLearnings {
    final out = <BotLearningProposal>[];
    for (final list in learningsByBot.values) {
      for (final prop in list) {
        if (prop.status == BotLearningStatus.pending) {
          out.add(prop);
        }
      }
    }
    out.sort((a, b) => b.updatedAt.compareTo(a.updatedAt));
    return List<BotLearningProposal>.unmodifiable(out);
  }

  int get pendingLearningCount => allPendingLearnings.length;

  /// Returns `true` when [req] is expired or has an empty/unparseable
  /// `expiresAt` timestamp (fail-closed, matching Host/Rust validation).
  static bool isPairingExpired(BotConnectorPairingSummary req, DateTime now) {
    final raw = req.expiresAt.trim();
    if (raw.isEmpty) {
      return true;
    }
    final parsed = DateTime.tryParse(raw)?.toUtc();
    if (parsed == null) {
      return true;
    }
    return !parsed.isAfter(now.toUtc());
  }

  /// Active (non-expired) pending 8-digit external IM DM pairing requests on
  /// this Host evaluated at [now].
  List<BotConnectorPairingSummary> activePendingPairings(DateTime now) {
    final out = pairings
        .where(
          (req) =>
              req.status == BotConnectorPairingStatus.pending &&
              !isPairingExpired(req, now),
        )
        .toList(growable: false);
    return List<BotConnectorPairingSummary>.unmodifiable(out);
  }

  int activePendingPairingCount(DateTime now) =>
      activePendingPairings(now).length;

  /// Pending 8-digit external IM DM pairing requests currently held in state
  /// (already pruned against [clockProvider] on hydration/update/expiry; use
  /// [activePendingPairings] in UI code to evaluate dynamically at `now`).
  List<BotConnectorPairingSummary> get pendingPairings {
    final out = pairings
        .where((req) => req.status == BotConnectorPairingStatus.pending)
        .toList(growable: false);
    return List<BotConnectorPairingSummary>.unmodifiable(out);
  }

  int get pendingPairingCount => pendingPairings.length;

  BotChannelSummary? findChannel(BotChannelId channelId) {
    for (final channel in channels) {
      if (channel.id == channelId) {
        return channel;
      }
    }
    return null;
  }

  List<BotChannelMessage> channelMessages(BotChannelId channelId) =>
      channelMessagesById[channelId] ?? const <BotChannelMessage>[];

  bool channelHasMore(BotChannelId channelId) =>
      channelHasMoreById[channelId] ?? false;

  BotChannelMessageId? channelNextBeforeMessageId(BotChannelId channelId) =>
      channelNextBeforeById[channelId];

  List<BotChannelDispatch> activeChannelDispatches(BotChannelId channelId) {
    final active = <BotChannelDispatch>[];
    for (final msg in channelMessages(channelId)) {
      for (final d in msg.dispatches) {
        if (d.status == BotChannelDispatchStatus.queued ||
            d.status == BotChannelDispatchStatus.running) {
          active.add(d);
        }
      }
    }
    return List<BotChannelDispatch>.unmodifiable(active);
  }

  bool isDecidingLearning(BotLearningId proposalId) =>
      decidingLearningIds.contains(proposalId);

  bool isResolvingPairing(String code) => resolvingPairingCodes.contains(code);

  bool isLoadingChannel(BotChannelId channelId) =>
      loadingChannelIds.contains(channelId);

  bool isLoadingOlderChannel(BotChannelId channelId) =>
      loadingOlderChannelIds.contains(channelId);

  bool isSendingChannel(BotChannelId channelId) =>
      sendingChannelIds.contains(channelId);

  bool isRetryingChannelMessage(
    BotChannelId channelId,
    BotChannelMessageId messageId,
  ) => retryingChannelMessageKeys.contains('$channelId:$messageId');

  bool isStartingNewTopic(BotId botId) => startingTopicBotIds.contains(botId);

  bool isCompactingThread(ThreadId threadId) =>
      compactingThreadIds.contains(threadId);

  BotSummary? findBot(BotId botId) {
    for (final bot in bots) {
      if (bot.id == botId) {
        return bot;
      }
    }
    return null;
  }

  BotItemSummary? findItem(BotItemId itemId) {
    for (final item in items) {
      if (item.id == itemId) {
        return item;
      }
    }
    return null;
  }

  BotDetail? detailForBot(BotId botId) => detailsByBot[botId];

  List<BotTaskSummary> tasksForBot(BotId botId) =>
      tasksByBot[botId] ?? const <BotTaskSummary>[];

  BotRoutineListResult? routinesForBot(BotId botId) => routinesByBot[botId];

  /// Returns `true` if [threadId] belongs to any known Bot home thread, side
  /// task thread, or tracked Bot item thread on the active Host.
  bool isBotThread(ThreadId threadId) {
    for (final bot in bots) {
      if (bot.homeThreadId == threadId) {
        return true;
      }
    }
    for (final tasks in tasksByBot.values) {
      for (final task in tasks) {
        if (task.threadId == threadId) {
          return true;
        }
      }
    }
    for (final item in items) {
      if (item.threadId == threadId) {
        return true;
      }
    }
    for (final proposals in learningsByBot.values) {
      for (final proposal in proposals) {
        if (proposal.sourceThreadId == threadId) {
          return true;
        }
      }
    }
    return false;
  }

  /// Resolves the owning [BotSummary] for a Bot thread ID when known.
  BotSummary? findBotByThreadId(ThreadId threadId) {
    for (final bot in bots) {
      if (bot.homeThreadId == threadId) {
        return bot;
      }
    }
    for (final entry in tasksByBot.entries) {
      for (final task in entry.value) {
        if (task.threadId == threadId) {
          return findBot(entry.key);
        }
      }
    }
    for (final item in items) {
      if (item.threadId == threadId) {
        return findBot(item.botId);
      }
    }
    for (final entry in learningsByBot.entries) {
      for (final proposal in entry.value) {
        if (proposal.sourceThreadId == threadId) {
          return findBot(entry.key);
        }
      }
    }
    return null;
  }

  bool isSubmittingItem(BotItemId itemId) => submittingItemIds.contains(itemId);

  bool isTogglingRoutine(BotRoutineId routineId) =>
      togglingRoutineIds.contains(routineId);

  bool isRunningRoutine(BotRoutineId routineId) =>
      runningRoutineIds.contains(routineId);

  bool isLoadingBot(BotId botId) => loadingBotIds.contains(botId);

  bool isCreatingTask(BotId botId) => creatingTaskBotIds.contains(botId);

  bool isArchivingThread(ThreadId threadId) =>
      archivingThreadIds.contains(threadId);

  BotsState copyWith({
    HostId? hostId,
    bool clearHostId = false,
    List<BotSummary>? bots,
    Map<BotId, BotDetail>? detailsByBot,
    List<BotItemSummary>? items,
    Map<BotId, List<BotTaskSummary>>? tasksByBot,
    Map<BotId, BotRoutineListResult>? routinesByBot,
    Map<BotId, List<BotLearningProposal>>? learningsByBot,
    List<BotConnectorPairingSummary>? pairings,
    List<BotChannelSummary>? channels,
    Map<BotChannelId, List<BotChannelMessage>>? channelMessagesById,
    Map<BotChannelId, bool>? channelHasMoreById,
    Map<BotChannelId, BotChannelMessageId>? channelNextBeforeById,
    Map<BotChannelId, BotChannelMessageId>? channelFetchedTailById,
    BotEstopStatus? estop,
    BotItemId? focusedItemId,
    bool clearFocusedItemId = false,
    bool? hasLoadedItems,
    bool? hasLoadedChannels,
    int? snoozeTick,
    bool? isLoading,
    bool? isSubmittingEstop,
    Set<BotItemId>? submittingItemIds,
    Set<BotRoutineId>? togglingRoutineIds,
    Set<BotRoutineId>? runningRoutineIds,
    Set<BotId>? loadingBotIds,
    Set<BotId>? creatingTaskBotIds,
    Set<BotId>? startingTopicBotIds,
    Set<ThreadId>? compactingThreadIds,
    Set<ThreadId>? archivingThreadIds,
    Set<BotLearningId>? decidingLearningIds,
    Set<String>? resolvingPairingCodes,
    Set<BotChannelId>? loadingChannelIds,
    Set<BotChannelId>? loadingOlderChannelIds,
    Set<BotChannelId>? sendingChannelIds,
    Set<String>? retryingChannelMessageKeys,
    String? errorMessage,
    bool clearErrorMessage = false,
    Map<HostId, HostBotsSnapshot>? cachedByHost,
  }) {
    return BotsState(
      hostId: clearHostId ? null : (hostId ?? this.hostId),
      bots: bots ?? this.bots,
      detailsByBot: detailsByBot ?? this.detailsByBot,
      items: items ?? this.items,
      tasksByBot: tasksByBot ?? this.tasksByBot,
      routinesByBot: routinesByBot ?? this.routinesByBot,
      learningsByBot: learningsByBot ?? this.learningsByBot,
      pairings: pairings ?? this.pairings,
      channels: channels ?? this.channels,
      channelMessagesById: channelMessagesById ?? this.channelMessagesById,
      channelHasMoreById: channelHasMoreById ?? this.channelHasMoreById,
      channelNextBeforeById:
          channelNextBeforeById ?? this.channelNextBeforeById,
      channelFetchedTailById:
          channelFetchedTailById ?? this.channelFetchedTailById,
      estop: estop ?? this.estop,
      focusedItemId: clearFocusedItemId
          ? null
          : (focusedItemId ?? this.focusedItemId),
      hasLoadedItems: hasLoadedItems ?? this.hasLoadedItems,
      hasLoadedChannels: hasLoadedChannels ?? this.hasLoadedChannels,
      snoozeTick: snoozeTick ?? this.snoozeTick,
      isLoading: isLoading ?? this.isLoading,
      isSubmittingEstop: isSubmittingEstop ?? this.isSubmittingEstop,
      submittingItemIds: submittingItemIds ?? this.submittingItemIds,
      togglingRoutineIds: togglingRoutineIds ?? this.togglingRoutineIds,
      runningRoutineIds: runningRoutineIds ?? this.runningRoutineIds,
      loadingBotIds: loadingBotIds ?? this.loadingBotIds,
      creatingTaskBotIds: creatingTaskBotIds ?? this.creatingTaskBotIds,
      startingTopicBotIds: startingTopicBotIds ?? this.startingTopicBotIds,
      compactingThreadIds: compactingThreadIds ?? this.compactingThreadIds,
      archivingThreadIds: archivingThreadIds ?? this.archivingThreadIds,
      decidingLearningIds: decidingLearningIds ?? this.decidingLearningIds,
      resolvingPairingCodes:
          resolvingPairingCodes ?? this.resolvingPairingCodes,
      loadingChannelIds: loadingChannelIds ?? this.loadingChannelIds,
      loadingOlderChannelIds:
          loadingOlderChannelIds ?? this.loadingOlderChannelIds,
      sendingChannelIds: sendingChannelIds ?? this.sendingChannelIds,
      retryingChannelMessageKeys:
          retryingChannelMessageKeys ?? this.retryingChannelMessageKeys,
      errorMessage: clearErrorMessage
          ? null
          : (errorMessage ?? this.errorMessage),
      cachedByHost: cachedByHost ?? this.cachedByHost,
    );
  }
}

int _compareNeedsYouItems(
  BotItemSummary a,
  BotItemSummary b,
  BotItemId? focusedItemId,
) {
  if (focusedItemId != null) {
    final aFocused = a.id == focusedItemId;
    final bFocused = b.id == focusedItemId;
    if (aFocused != bFocused) {
      return aFocused ? -1 : 1;
    }
  }
  final byUpdated = b.updatedAt.compareTo(a.updatedAt);
  if (byUpdated != 0) {
    return byUpdated;
  }
  final byNumber = b.number.compareTo(a.number);
  if (byNumber != 0) {
    return byNumber;
  }
  return a.id.compareTo(b.id);
}

int _compareBots(BotSummary a, BotSummary b) {
  final byUpdated = b.updatedAt.compareTo(a.updatedAt);
  if (byUpdated != 0) {
    return byUpdated;
  }
  final byName = a.name.compareTo(b.name);
  if (byName != 0) {
    return byName;
  }
  return a.id.compareTo(b.id);
}

int _compareTasks(BotTaskSummary a, BotTaskSummary b) {
  final aArchived = a.state == BotTaskState.archived;
  final bArchived = b.state == BotTaskState.archived;
  if (aArchived != bArchived) {
    return aArchived ? 1 : -1;
  }
  final byUpdated = b.updatedAt.compareTo(a.updatedAt);
  if (byUpdated != 0) {
    return byUpdated;
  }
  return a.threadId.compareTo(b.threadId);
}

int _compareRoutineRuns(BotRoutineRunSummary a, BotRoutineRunSummary b) {
  final byStarted = b.startedAt.compareTo(a.startedAt);
  if (byStarted != 0) {
    return byStarted;
  }
  return b.id.compareTo(a.id);
}

/// Riverpod notifier orchestrating Mobile Bot fleet state, `待你处理` decisions,
/// side tasks, routines, global `ESTOP`, and real-time Bot RPC notifications.
///
/// Strictly invokes ONLY Mobile-allowed `RpcMethods.bot*` methods (never
/// `DesktopOnlyRpcMethods`).
final class BotsNotifier extends Notifier<BotsState> {
  StreamSubscription<RpcNotification>? _notificationsSub;
  final _pendingChannelDispatches =
      <(BotChannelId, BotChannelMessageId), List<BotChannelDispatch>>{};
  RpcCancelToken? _refreshToken;
  RpcCancelToken? _extensionsToken;
  final Map<BotId, RpcCancelToken> _detailLearningTokens =
      <BotId, RpcCancelToken>{};
  Timer? _snoozeTimer;
  final Map<BotId, int> _botDetailGenerations = <BotId, int>{};
  int _boundSessionId = 0;
  int _attachedRefreshSessionId = 0;
  int _refreshGeneration = 0;
  int _activeRefreshSessionId = 0;
  Future<void>? _activeRefreshFuture;
  int _pairingsGen = 0;
  int _channelsGen = 0;
  int _learningsGen = 0;
  int _itemsLiveGen = 0;
  final Map<BotItemId, int> _itemLiveMutationGens = <BotItemId, int>{};
  int _tasksLiveGen = 0;
  final Map<ThreadId, int> _taskLiveMutationGens = <ThreadId, int>{};
  int _botsLiveGen = 0;
  final Map<BotId, int> _botLiveMutationGens = <BotId, int>{};
  final Map<BotId, int> _deletedBotGens = <BotId, int>{};
  bool _disposed = false;

  /// Canonical sort order matching Host SQL (`COALESCE(last_message_at, updated_at) DESC, name ASC`).
  static int compareChannels(BotChannelSummary a, BotChannelSummary b) {
    final aTs = (a.lastMessageAt != null && a.lastMessageAt!.isNotEmpty)
        ? a.lastMessageAt!
        : a.updatedAt;
    final bTs = (b.lastMessageAt != null && b.lastMessageAt!.isNotEmpty)
        ? b.lastMessageAt!
        : b.updatedAt;
    final byTime = bTs.compareTo(aTs);
    if (byTime != 0) {
      return byTime;
    }
    final byName = a.name.compareTo(b.name);
    if (byName != 0) {
      return byName;
    }
    return a.id.compareTo(b.id);
  }

  /// Canonical chronological sort for channel messages matching Host SQLite `rowid` order
  /// via monotonic `seq` when present, falling back to `(createdAt, id)` for older Hosts.
  static int compareChannelMessages(BotChannelMessage a, BotChannelMessage b) {
    // Strict total order across both legacy (`seq == null`) and sequenced (`seq != null`)
    // messages: lexicographic `(createdAt, seq [null < non-null], id)`.
    final byTime = a.createdAt.compareTo(b.createdAt);
    if (byTime != 0) {
      return byTime;
    }
    final aSeq = a.seq;
    final bSeq = b.seq;
    if (aSeq != bSeq) {
      if (aSeq == null) {
        return -1;
      }
      if (bSeq == null) {
        return 1;
      }
      final bySeq = aSeq.compareTo(bSeq);
      if (bySeq != 0) {
        return bySeq;
      }
    }
    return a.id.compareTo(b.id);
  }

  /// Pre-seeds the per-host snapshot cache from an already hydrated auxiliary
  /// [BotInboxHost] before switching the primary connection to [hostId] so
  /// destination pages (`BotDetailPage` / `BotChannelPage`) never flash an
  /// empty "not found" state while `bot.list` is still in flight (P1 #31).
  void seedHostSnapshot(HostId hostId, BotsState snapshot) {
    if (_disposed) {
      return;
    }
    final existing = state.cachedByHost[hostId];
    if (!snapshot.hasLoadedItems && (existing?.hasLoadedItems ?? false)) {
      return;
    }
    final validBotIds = snapshot.bots.map((bot) => bot.id).toSet();
    final filterBots =
        snapshot.bots.isNotEmpty ||
        (existing != null &&
            existing.bots.isNotEmpty &&
            snapshot.hasLoadedItems);
    final validChannelIds = snapshot.channels.map((ch) => ch.id).toSet();
    final authoritativeChannels = snapshot.hasLoadedChannels;
    final List<BotChannelSummary> mergedChannels;
    if (authoritativeChannels) {
      mergedChannels = snapshot.channels;
    } else if (existing == null || existing.channels.isEmpty) {
      mergedChannels = snapshot.channels;
    } else if (snapshot.channels.isEmpty) {
      mergedChannels = existing.channels;
    } else {
      final byId = <BotChannelId, BotChannelSummary>{
        for (final ch in existing.channels) ch.id: ch,
        for (final ch in snapshot.channels) ch.id: ch,
      };
      mergedChannels = List<BotChannelSummary>.unmodifiable(
        byId.values.toList()..sort(compareChannels),
      );
    }
    final mergedTasks = <BotId, List<BotTaskSummary>>{
      if (existing != null)
        for (final entry in existing.tasksByBot.entries)
          if (!filterBots || validBotIds.contains(entry.key))
            entry.key: entry.value,
      for (final entry in snapshot.tasksByBot.entries)
        if ((!filterBots || validBotIds.contains(entry.key)) &&
            (entry.value.isNotEmpty ||
                !((existing?.tasksByBot[entry.key]?.isNotEmpty) ?? false)))
          entry.key: entry.value,
    };
    final mergedRoutines = <BotId, BotRoutineListResult>{
      if (existing != null)
        for (final entry in existing.routinesByBot.entries)
          if (!filterBots || validBotIds.contains(entry.key))
            entry.key: entry.value,
      for (final entry in snapshot.routinesByBot.entries)
        if ((!filterBots || validBotIds.contains(entry.key)) &&
            (entry.value.routines.isNotEmpty ||
                !((existing?.routinesByBot[entry.key]?.routines.isNotEmpty) ??
                    false)))
          entry.key: entry.value,
    };
    final mergedLearnings = <BotId, List<BotLearningProposal>>{
      if (existing != null)
        for (final entry in existing.learningsByBot.entries)
          if (!filterBots || validBotIds.contains(entry.key))
            entry.key: entry.value,
      for (final entry in snapshot.learningsByBot.entries)
        if (!filterBots || validBotIds.contains(entry.key))
          entry.key: entry.value,
    };
    final mergedChannelMessages = <BotChannelId, List<BotChannelMessage>>{
      if (existing != null)
        for (final entry in existing.channelMessagesById.entries)
          if (!authoritativeChannels || validChannelIds.contains(entry.key))
            entry.key: entry.value,
      for (final entry in snapshot.channelMessagesById.entries)
        if ((!authoritativeChannels || validChannelIds.contains(entry.key)) &&
            (entry.value.isNotEmpty ||
                !((existing?.channelMessagesById[entry.key]?.isNotEmpty) ??
                    false)))
          entry.key: entry.value,
    };
    final entry = HostBotsSnapshot(
      hostId: hostId,
      bots: snapshot.bots,
      detailsByBot: Map<BotId, BotDetail>.unmodifiable(<BotId, BotDetail>{
        if (existing != null)
          for (final e in existing.detailsByBot.entries)
            if (validBotIds.contains(e.key)) e.key: e.value,
        for (final e in snapshot.detailsByBot.entries)
          if (validBotIds.contains(e.key)) e.key: e.value,
      }),
      items: snapshot.items,
      tasksByBot: Map<BotId, List<BotTaskSummary>>.unmodifiable(mergedTasks),
      routinesByBot: Map<BotId, BotRoutineListResult>.unmodifiable(
        mergedRoutines,
      ),
      learningsByBot: Map<BotId, List<BotLearningProposal>>.unmodifiable(
        mergedLearnings,
      ),
      pairings: snapshot.pairings,
      channels: mergedChannels,
      channelMessagesById:
          Map<BotChannelId, List<BotChannelMessage>>.unmodifiable(
            mergedChannelMessages,
          ),
      channelHasMoreById:
          Map<BotChannelId, bool>.unmodifiable(<BotChannelId, bool>{
            if (existing != null) ...existing.channelHasMoreById,
            ...snapshot.channelHasMoreById,
          }),
      channelNextBeforeById:
          Map<BotChannelId, BotChannelMessageId>.unmodifiable(
            <BotChannelId, BotChannelMessageId>{
              if (existing != null) ...existing.channelNextBeforeById,
              ...snapshot.channelNextBeforeById,
            },
          ),
      channelFetchedTailById:
          Map<BotChannelId, BotChannelMessageId>.unmodifiable(
            <BotChannelId, BotChannelMessageId>{
              if (existing != null) ...existing.channelFetchedTailById,
              ...snapshot.channelFetchedTailById,
            },
          ),
      estop: snapshot.estop,
      hasLoadedItems: snapshot.hasLoadedItems,
      hasLoadedChannels: authoritativeChannels
          ? true
          : (existing?.hasLoadedChannels ?? false),
    );
    final nextCache = Map<HostId, HostBotsSnapshot>.of(state.cachedByHost)
      ..[hostId] = entry;
    if (state.hostId == hostId &&
        !state.hasLoadedItems &&
        snapshot.hasLoadedItems) {
      state = state.copyWith(
        bots: entry.bots,
        detailsByBot: entry.detailsByBot,
        items: entry.items,
        tasksByBot: entry.tasksByBot,
        routinesByBot: entry.routinesByBot,
        learningsByBot: entry.learningsByBot,
        pairings: entry.pairings,
        channels: entry.channels,
        channelMessagesById: entry.channelMessagesById,
        channelHasMoreById: entry.channelHasMoreById,
        channelNextBeforeById: entry.channelNextBeforeById,
        channelFetchedTailById: entry.channelFetchedTailById,
        estop: entry.estop,
        hasLoadedItems: entry.hasLoadedItems,
        hasLoadedChannels: entry.hasLoadedChannels,
        cachedByHost: Map<HostId, HostBotsSnapshot>.unmodifiable(nextCache),
      );
      _rescheduleSnoozeTimer();
    } else {
      state = state.copyWith(
        cachedByHost: Map<HostId, HostBotsSnapshot>.unmodifiable(nextCache),
      );
    }
  }

  bool _isHostRevoked(HostId? hostId) {
    if (hostId == null) {
      return false;
    }
    final profiles = ref.read(hostProfilesProvider);
    if (!profiles.initialized) {
      return false;
    }
    return profiles.findById(hostId)?.revoked == true;
  }

  bool _isCurrentSession(HostId? requestHostId, int requestSessionId) {
    return !_disposed &&
        requestHostId != null &&
        requestSessionId > 0 &&
        state.hostId == requestHostId &&
        _boundSessionId == requestSessionId &&
        !_isHostRevoked(requestHostId);
  }

  @override
  BotsState build() {
    _disposed = false;

    ref.listen<HostProfilesState>(hostProfilesProvider, (previous, next) {
      if (_disposed || !next.initialized) {
        return;
      }
      final validHostIds = next.hosts
          .where((host) => !host.revoked)
          .map((host) => host.hostId)
          .toSet();
      final hasStale = state.cachedByHost.keys.any(
        (hostId) => !validHostIds.contains(hostId),
      );
      final currentHostInvalid =
          state.hostId != null && !validHostIds.contains(state.hostId);
      if (currentHostInvalid) {
        final pruned = <HostId, HostBotsSnapshot>{
          for (final entry in state.cachedByHost.entries)
            if (validHostIds.contains(entry.key)) entry.key: entry.value,
        };
        _refreshGeneration += 1;
        _botDetailGenerations.clear();
        _itemLiveMutationGens.clear();
        _taskLiveMutationGens.clear();
        _botLiveMutationGens.clear();
        _deletedBotGens.clear();
        _cancelPendingRefresh();
        _cancelDetailTokens();
        _cancelSnoozeTimer();
        unawaited(_detachNotifications());
        state = BotsState(
          hostId: state.hostId,
          cachedByHost: Map<HostId, HostBotsSnapshot>.unmodifiable(pruned),
        );
      } else if (hasStale) {
        final pruned = <HostId, HostBotsSnapshot>{
          for (final entry in state.cachedByHost.entries)
            if (validHostIds.contains(entry.key)) entry.key: entry.value,
        };
        state = state.copyWith(
          cachedByHost: Map<HostId, HostBotsSnapshot>.unmodifiable(pruned),
        );
      }
    });

    ref.listen<HostConnectionState>(connectionProvider, (previous, next) {
      if (_disposed) {
        return;
      }
      if (previous?.activeHostId != next.activeHostId) {
        _refreshGeneration += 1;
        _botDetailGenerations.clear();
        _itemLiveMutationGens.clear();
        _taskLiveMutationGens.clear();
        _botLiveMutationGens.clear();
        _deletedBotGens.clear();
        _cancelPendingRefresh();
        _cancelDetailTokens();
        _cancelSnoozeTimer();
        unawaited(_detachNotifications());
        final updatedCache = _withCurrentHostCached(state);
        final restored = next.activeHostId != null
            ? updatedCache[next.activeHostId!]
            : null;
        state = BotsState(
          hostId: next.activeHostId,
          bots: restored?.bots ?? const <BotSummary>[],
          detailsByBot: restored?.detailsByBot ?? const <BotId, BotDetail>{},
          items: restored?.items ?? const <BotItemSummary>[],
          tasksByBot:
              restored?.tasksByBot ?? const <BotId, List<BotTaskSummary>>{},
          routinesByBot:
              restored?.routinesByBot ?? const <BotId, BotRoutineListResult>{},
          learningsByBot:
              restored?.learningsByBot ??
              const <BotId, List<BotLearningProposal>>{},
          pairings: restored?.pairings ?? const <BotConnectorPairingSummary>[],
          channels: restored?.channels ?? const <BotChannelSummary>[],
          channelMessagesById:
              restored?.channelMessagesById ??
              const <BotChannelId, List<BotChannelMessage>>{},
          channelHasMoreById:
              restored?.channelHasMoreById ?? const <BotChannelId, bool>{},
          channelNextBeforeById:
              restored?.channelNextBeforeById ??
              const <BotChannelId, BotChannelMessageId>{},
          channelFetchedTailById:
              restored?.channelFetchedTailById ??
              const <BotChannelId, BotChannelMessageId>{},
          estop: restored?.estop ?? const BotEstopStatus(engaged: false),
          hasLoadedItems: restored?.hasLoadedItems ?? false,
          hasLoadedChannels: restored?.hasLoadedChannels ?? false,
          cachedByHost: updatedCache,
        );
        _rescheduleSnoozeTimer();
      }
      if (next.isReady && next.rpcSessionId != _attachedRefreshSessionId) {
        _attachAndRefresh(next);
      } else if (!next.isReady && _boundSessionId != 0) {
        _refreshGeneration += 1;
        _botDetailGenerations.clear();
        _itemLiveMutationGens.clear();
        _taskLiveMutationGens.clear();
        _botLiveMutationGens.clear();
        _deletedBotGens.clear();
        _cancelPendingRefresh();
        _cancelDetailTokens();
        unawaited(_detachNotifications());
        state = state.copyWith(
          isLoading: false,
          isSubmittingEstop: false,
          submittingItemIds: const <BotItemId>{},
          togglingRoutineIds: const <BotRoutineId>{},
          runningRoutineIds: const <BotRoutineId>{},
          loadingBotIds: const <BotId>{},
          creatingTaskBotIds: const <BotId>{},
          startingTopicBotIds: const <BotId>{},
          compactingThreadIds: const <ThreadId>{},
          archivingThreadIds: const <ThreadId>{},
          decidingLearningIds: const <BotLearningId>{},
          resolvingPairingCodes: const <String>{},
          loadingChannelIds: const <BotChannelId>{},
          loadingOlderChannelIds: const <BotChannelId>{},
          sendingChannelIds: const <BotChannelId>{},
          retryingChannelMessageKeys: const <String>{},
          clearErrorMessage: true,
        );
      }
    });

    ref.onDispose(() {
      _disposed = true;
      _refreshGeneration += 1;
      _botDetailGenerations.clear();
      _cancelPendingRefresh();
      _cancelDetailTokens();
      _cancelSnoozeTimer();
      unawaited(_detachNotifications());
    });

    final currentConnection = ref.read(connectionProvider);
    if (currentConnection.isReady) {
      Future<void>.microtask(() {
        if (!_disposed) {
          final latest = ref.read(connectionProvider);
          if (latest.isReady &&
              latest.rpcSessionId != _attachedRefreshSessionId) {
            _attachAndRefresh(latest);
          }
        }
      });
    }

    return BotsState(hostId: currentConnection.activeHostId);
  }

  void _attachSession(HostConnectionState connection, PigcodeRpcClient rpc) {
    final sessionId = connection.rpcSessionId;
    if (_boundSessionId == sessionId && _notificationsSub != null) {
      return;
    }
    _pendingChannelDispatches.clear();
    _boundSessionId = sessionId;
    unawaited(_notificationsSub?.cancel());
    _notificationsSub = rpc.notifications.listen((notification) {
      if (_disposed || _boundSessionId != sessionId) {
        return;
      }
      _handleRpcNotification(notification);
    });
  }

  void _attachAndRefresh(HostConnectionState connection) {
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    if (rpc == null ||
        !connection.isReady ||
        _isHostRevoked(connection.activeHostId)) {
      return;
    }
    _attachSession(connection, rpc);
    _attachedRefreshSessionId = connection.rpcSessionId;
    unawaited(refresh(coalesceInFlight: true));
  }

  Future<void> _detachNotifications() async {
    _boundSessionId = 0;
    _attachedRefreshSessionId = 0;
    _pendingChannelDispatches.clear();
    final sub = _notificationsSub;
    _notificationsSub = null;
    if (sub != null) {
      await sub.cancel();
    }
  }

  void _cancelPendingRefresh() {
    _refreshToken?.cancel('superseded');
    _refreshToken = null;
    _extensionsToken?.cancel('superseded');
    _extensionsToken = null;
    _activeRefreshFuture = null;
    _activeRefreshSessionId = 0;
  }

  void _cancelDetailTokens([BotId? botId]) {
    if (botId != null) {
      _detailLearningTokens.remove(botId)?.cancel('superseded');
      return;
    }
    for (final token in _detailLearningTokens.values) {
      token.cancel('superseded');
    }
    _detailLearningTokens.clear();
  }

  void _cancelSnoozeTimer() {
    _snoozeTimer?.cancel();
    _snoozeTimer = null;
  }

  void _rescheduleSnoozeTimer() {
    _cancelSnoozeTimer();
    if (_disposed) {
      return;
    }
    final nowUtc = ref.read(clockProvider)().toUtc();
    DateTime? nearestExpiry;
    for (final item in state.items) {
      if (item.status != BotItemStatus.needsYou) {
        continue;
      }
      final raw = item.snoozedUntil?.trim();
      if (raw == null || raw.isEmpty) {
        continue;
      }
      final parsed = DateTime.tryParse(raw)?.toUtc();
      if (parsed == null || !parsed.isAfter(nowUtc)) {
        continue;
      }
      if (nearestExpiry == null || parsed.isBefore(nearestExpiry)) {
        nearestExpiry = parsed;
      }
    }
    for (final req in state.pairings) {
      if (req.status != BotConnectorPairingStatus.pending) {
        continue;
      }
      final raw = req.expiresAt.trim();
      if (raw.isEmpty) {
        continue;
      }
      final parsed = DateTime.tryParse(raw)?.toUtc();
      if (parsed == null || !parsed.isAfter(nowUtc)) {
        continue;
      }
      if (nearestExpiry == null || parsed.isBefore(nearestExpiry)) {
        nearestExpiry = parsed;
      }
    }
    if (nearestExpiry == null) {
      return;
    }
    final delay = nearestExpiry.difference(nowUtc);
    const minDelay = Duration(milliseconds: 50);
    const maxSingleDelay = Duration(days: 1);
    final effectiveDelay = delay < minDelay
        ? minDelay
        : (delay > maxSingleDelay ? maxSingleDelay : delay);
    _snoozeTimer = Timer(effectiveDelay, () {
      _snoozeTimer = null;
      if (_disposed) {
        return;
      }
      final nowUtc = ref.read(clockProvider)().toUtc();
      final prunedPairings = state.pairings
          .where(
            (req) =>
                req.status == BotConnectorPairingStatus.pending &&
                !BotsState.isPairingExpired(req, nowUtc),
          )
          .toList(growable: false);
      _commitState(
        state.copyWith(
          snoozeTick: state.snoozeTick + 1,
          pairings: List<BotConnectorPairingSummary>.unmodifiable(
            prunedPairings,
          ),
        ),
        rescheduleSnooze: false,
      );
      _rescheduleSnoozeTimer();
    });
  }

  Map<HostId, HostBotsSnapshot> _withCurrentHostCached(BotsState current) {
    final hostId = current.hostId;
    if (hostId == null) {
      return current.cachedByHost;
    }
    final profiles = ref.read(hostProfilesProvider);
    final validIds = profiles.initialized
        ? profiles.hosts
              .where((host) => !host.revoked)
              .map((host) => host.hostId)
              .toSet()
        : null;
    final next = <HostId, HostBotsSnapshot>{
      for (final entry in current.cachedByHost.entries)
        if (validIds == null || validIds.contains(entry.key))
          entry.key: entry.value,
    };
    if (validIds == null || validIds.contains(hostId)) {
      next[hostId] = HostBotsSnapshot(
        hostId: hostId,
        bots: current.bots,
        detailsByBot: current.detailsByBot,
        items: current.items,
        tasksByBot: current.tasksByBot,
        routinesByBot: current.routinesByBot,
        learningsByBot: current.learningsByBot,
        pairings: current.pairings,
        channels: current.channels,
        channelMessagesById: current.channelMessagesById,
        channelHasMoreById: current.channelHasMoreById,
        channelNextBeforeById: current.channelNextBeforeById,
        channelFetchedTailById: current.channelFetchedTailById,
        estop: current.estop,
        hasLoadedItems: current.hasLoadedItems,
        hasLoadedChannels: current.hasLoadedChannels,
      );
    }
    return Map<HostId, HostBotsSnapshot>.unmodifiable(next);
  }

  void _commitState(BotsState next, {bool rescheduleSnooze = false}) {
    final withCache = next.copyWith(cachedByHost: _withCurrentHostCached(next));
    state = withCache;
    if (rescheduleSnooze) {
      _rescheduleSnoozeTimer();
    }
  }

  /// Refreshes the active Host's Bot list, global `ESTOP` status, open Bot
  /// items (`bot.list` + `bot.item.list`), and active side-task thread IDs for
  /// Bots with `activeTaskCount > 0`.
  ///
  /// When [coalesceInFlight] is `true` and a refresh is already running for the
  /// current ready session, awaits that in-flight refresh instead of cancelling
  /// and restarting it.
  Future<void> refresh({bool coalesceInFlight = false}) async {
    final connection = ref.read(connectionProvider);
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final hostId = connection.activeHostId;
    if (rpc == null ||
        hostId == null ||
        !connection.isReady ||
        _isHostRevoked(hostId)) {
      return;
    }
    if (_boundSessionId != connection.rpcSessionId) {
      _attachSession(connection, rpc);
    }
    _attachedRefreshSessionId = connection.rpcSessionId;
    final requestSessionId = _boundSessionId;
    if (requestSessionId <= 0) {
      return;
    }
    if (coalesceInFlight &&
        _activeRefreshFuture != null &&
        _activeRefreshSessionId == requestSessionId) {
      return _activeRefreshFuture!;
    }

    final generation = ++_refreshGeneration;
    _cancelPendingRefresh();
    final cancelToken = RpcCancelToken();
    _refreshToken = cancelToken;

    late final Future<void> runFuture;
    runFuture = _runRefresh(
      rpc: rpc,
      hostId: hostId,
      requestSessionId: requestSessionId,
      generation: generation,
      cancelToken: cancelToken,
    );
    _activeRefreshFuture = runFuture;
    _activeRefreshSessionId = requestSessionId;
    try {
      await runFuture;
    } finally {
      if (identical(_activeRefreshFuture, runFuture)) {
        _activeRefreshFuture = null;
        _activeRefreshSessionId = 0;
      }
    }
  }

  Future<void> _runRefresh({
    required PigcodeRpcClient rpc,
    required HostId hostId,
    required int requestSessionId,
    required int generation,
    required RpcCancelToken cancelToken,
  }) async {
    if (!_disposed) {
      state = state.copyWith(
        hostId: hostId,
        isLoading: true,
        clearErrorMessage: true,
      );
    }

    final startItemsGen = _itemsLiveGen;
    final startBotsGen = _botsLiveGen;
    try {
      final results = await Future.wait<Object>(<Future<Object>>[
        rpc.callTyped<BotListResult>(
          RpcMethods.botList,
          params: const BotListParams().toJson(),
          fromJson: BotListResult.fromJson,
          cancelToken: cancelToken,
        ),
        rpc.callTyped<BotItemListResult>(
          RpcMethods.botItemList,
          params: const BotItemListParams(
            onlyNeedsYou: false,
            includeClosed: false,
          ).toJson(),
          fromJson: BotItemListResult.fromJson,
          cancelToken: cancelToken,
        ),
      ]);
      if (!_isCurrentSession(hostId, requestSessionId) ||
          generation != _refreshGeneration) {
        return;
      }

      final botListResult = results[0] as BotListResult;
      final itemListResult = results[1] as BotItemListResult;

      // R8-P2-9: Guard `state.bots` against concurrent live `bot.changed`
      // deletions/updates arriving while `bot.list` was in flight.
      final botsById = <BotId, BotSummary>{
        for (final bot in botListResult.bots)
          if ((_deletedBotGens[bot.id] ?? 0) <= startBotsGen) bot.id: bot,
      };
      for (final current in state.bots) {
        if ((_deletedBotGens[current.id] ?? 0) > startBotsGen) {
          botsById.remove(current.id);
          continue;
        }
        if ((_botLiveMutationGens[current.id] ?? 0) > startBotsGen) {
          botsById[current.id] = current;
        }
      }
      final sortedBots = botsById.values.toList(growable: true)
        ..sort(_compareBots);
      final botIds = sortedBots.map((bot) => bot.id).toSet();
      _deletedBotGens.removeWhere((_, gen) => gen <= startBotsGen);
      _botLiveMutationGens.removeWhere(
        (botId, gen) => !botIds.contains(botId) || gen <= startBotsGen,
      );

      final mergedItems =
          _mergeRefreshedItems(
                existing: state.items,
                fetched: itemListResult.items
                    .where(
                      (item) =>
                          botIds.contains(item.botId) &&
                          (_deletedBotGens[item.botId] ?? 0) <= startBotsGen,
                    )
                    .toList(growable: false),
                startItemsGen: startItemsGen,
              )
              .where(
                (item) =>
                    botIds.contains(item.botId) &&
                    (_deletedBotGens[item.botId] ?? 0) <= startBotsGen,
              )
              .toList(growable: false);
      final retainedItemIds = mergedItems.map((item) => item.id).toSet();
      _itemLiveMutationGens.removeWhere(
        (itemId, gen) =>
            !retainedItemIds.contains(itemId) || gen <= startItemsGen,
      );

      // R8-P1-16: Only prune `tasksByBot` for deleted Bots (NEVER drop
      // non-archived `Idle` side threads or `bot-routine` threads whose
      // `activeTaskCount` is 0); re-hydrate any Bot that has active tasks,
      // unread side-thread dots, or previously loaded side threads so archived
      // tasks are still cleaned up cleanly.
      final prunedTasks = <BotId, List<BotTaskSummary>>{
        for (final entry in state.tasksByBot.entries)
          if (botIds.contains(entry.key)) entry.key: entry.value,
      };
      final prunedRoutines = <BotId, BotRoutineListResult>{
        for (final entry in state.routinesByBot.entries)
          if (botIds.contains(entry.key)) entry.key: entry.value,
      };
      final prunedLearnings = <BotId, List<BotLearningProposal>>{
        for (final entry in state.learningsByBot.entries)
          if (botIds.contains(entry.key)) entry.key: entry.value,
      };
      final prunedPairings = state.pairings
          .where((req) => botIds.contains(req.botId))
          .toList(growable: false);

      _commitState(
        state.copyWith(
          hostId: hostId,
          bots: List<BotSummary>.unmodifiable(sortedBots),
          items: List<BotItemSummary>.unmodifiable(mergedItems),
          tasksByBot: Map<BotId, List<BotTaskSummary>>.unmodifiable(
            prunedTasks,
          ),
          routinesByBot: Map<BotId, BotRoutineListResult>.unmodifiable(
            prunedRoutines,
          ),
          learningsByBot: Map<BotId, List<BotLearningProposal>>.unmodifiable(
            prunedLearnings,
          ),
          pairings: List<BotConnectorPairingSummary>.unmodifiable(
            prunedPairings,
          ),
          estop: botListResult.estop,
          hasLoadedItems: true,
          isLoading: false,
          clearErrorMessage: true,
        ),
        rescheduleSnooze: true,
      );

      final botsToHydrateTasks = sortedBots
          .where(
            (bot) =>
                bot.activeTaskCount > 0 ||
                bot.sideUnreadDot ||
                (prunedTasks[bot.id]?.isNotEmpty ?? false),
          )
          .toList(growable: false);
      final extensionsToken = RpcCancelToken();
      _extensionsToken?.cancel('superseded');
      _extensionsToken = extensionsToken;
      final pairingsGen = ++_pairingsGen;
      final channelsGen = ++_channelsGen;
      final learningsGen = ++_learningsGen;
      unawaited(
        _hydrateMobileSyncExtensionsBestEffort(
          rpc,
          sortedBots,
          generation: generation,
          pairingsGen: pairingsGen,
          channelsGen: channelsGen,
          learningsGen: learningsGen,
          hostId: hostId,
          sessionId: requestSessionId,
          cancelToken: extensionsToken,
        ).whenComplete(() {
          if (identical(_extensionsToken, extensionsToken)) {
            _extensionsToken = null;
          }
        }),
      );
      if (botsToHydrateTasks.isNotEmpty) {
        await _hydrateActiveSideTasksBestEffort(
          rpc,
          botsToHydrateTasks,
          generation: generation,
          hostId: hostId,
          sessionId: requestSessionId,
          cancelToken: cancelToken,
        );
      }
      // P1 #39: Hydrate unresolved pending approvals/questions across Bot
      // threads on primary connect/reconnect so they never stay hidden until
      // the user opens a thread manually.
      final botThreadIds = <ThreadId>{
        for (final bot in sortedBots)
          if (bot.homeThreadId != null && bot.homeThreadId!.isNotEmpty)
            bot.homeThreadId!,
        for (final tasks in state.tasksByBot.values)
          for (final task in tasks) task.threadId,
        for (final item in mergedItems)
          if (item.threadId != null && item.threadId!.isNotEmpty)
            item.threadId!,
      };
      if (botThreadIds.isNotEmpty &&
          _isCurrentSession(hostId, requestSessionId)) {
        unawaited(
          ref
              .read(approvalProvider.notifier)
              .hydratePendingForThreads(botThreadIds),
        );
      }
    } on RpcClientException catch (err) {
      if (err.code == RpcClientErrorCode.cancelled) {
        return;
      }
      if (_isCurrentSession(hostId, requestSessionId) &&
          generation == _refreshGeneration) {
        state = state.copyWith(
          isLoading: false,
          errorMessage: describeError(err),
        );
      }
    } on RpcRemoteException catch (err) {
      await _handleRpcFailure(err, requestHostId: hostId);
      if (_isCurrentSession(hostId, requestSessionId) &&
          generation == _refreshGeneration) {
        if (err.code == ErrorCode.methodNotFound) {
          // Graceful degradation when connected to an older Host without Bots.
          state = state.copyWith(
            isLoading: false,
            hasLoadedItems: true,
            clearErrorMessage: true,
          );
        } else {
          state = state.copyWith(
            isLoading: false,
            errorMessage: describeError(err),
          );
        }
      }
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: hostId);
      if (_isCurrentSession(hostId, requestSessionId) &&
          generation == _refreshGeneration) {
        state = state.copyWith(
          isLoading: false,
          errorMessage: describeError(err),
        );
      }
    } finally {
      if (identical(_refreshToken, cancelToken)) {
        _refreshToken = null;
      }
    }
  }

  Future<void> _hydrateActiveSideTasksBestEffort(
    PigcodeRpcClient rpc,
    List<BotSummary> botsWithActiveTasks, {
    required int generation,
    required HostId hostId,
    required int sessionId,
    required RpcCancelToken cancelToken,
  }) async {
    for (
      var start = 0;
      start < botsWithActiveTasks.length;
      start += _activeTaskHydrationChunkSize
    ) {
      if (!_isCurrentSession(hostId, sessionId) ||
          generation != _refreshGeneration ||
          cancelToken.isCancelled) {
        return;
      }
      final end =
          (start + _activeTaskHydrationChunkSize) > botsWithActiveTasks.length
          ? botsWithActiveTasks.length
          : start + _activeTaskHydrationChunkSize;
      final chunk = botsWithActiveTasks.sublist(start, end);
      final startTasksGen = _tasksLiveGen;
      final fetched =
          await Future.wait<({BotId botId, List<BotTaskSummary>? tasks})>(
            <Future<({BotId botId, List<BotTaskSummary>? tasks})>>[
              for (final bot in chunk)
                () async {
                  try {
                    final res = await _loadTopicList(
                      rpc,
                      bot.id,
                      includeArchived: false,
                      cancelToken: cancelToken,
                    );
                    final sorted = List<BotTaskSummary>.of(res.tasks)
                      ..sort(_compareTasks);
                    return (
                      botId: bot.id,
                      tasks: List<BotTaskSummary>.unmodifiable(sorted),
                    );
                  } on RpcRemoteException catch (err) {
                    if (err.code == ErrorCode.deviceRevoked) {
                      await _handleRpcFailure(err, requestHostId: hostId);
                    }
                    return (botId: bot.id, tasks: null);
                  } catch (_) {
                    return (botId: bot.id, tasks: null);
                  }
                }(),
            ],
          );
      if (!_isCurrentSession(hostId, sessionId) ||
          generation != _refreshGeneration) {
        return;
      }
      var changed = false;
      final nextTasks = Map<BotId, List<BotTaskSummary>>.of(state.tasksByBot);
      for (final entry in fetched) {
        if (entry.tasks != null &&
            state.findBot(entry.botId) != null &&
            !_deletedBotGens.containsKey(entry.botId)) {
          nextTasks[entry.botId] = _mergeRefreshedTasks(
            existing: state.tasksByBot[entry.botId] ?? const <BotTaskSummary>[],
            fetched: entry.tasks!,
            startTasksGen: startTasksGen,
          );
          changed = true;
        }
      }
      if (changed) {
        _commitState(
          state.copyWith(
            tasksByBot: Map<BotId, List<BotTaskSummary>>.unmodifiable(
              nextTasks,
            ),
          ),
        );
      }
    }
  }

  /// Best-effort hydration of synced Mobile extensions: pending 8-digit DM
  /// pairings, multi-Bot group channels, and pending learning proposals.
  /// Each subdomain commits independently as soon as its RPC finishes; if a
  /// live push bumped that subdomain while its snapshot was in flight, we skip
  /// the stale snapshot and run at most one bounded follow-up fetch so
  /// untouched siblings are recovered without losing the live update.
  Future<void> _hydrateMobileSyncExtensionsBestEffort(
    PigcodeRpcClient rpc,
    List<BotSummary> bots, {
    required int generation,
    required int pairingsGen,
    required int channelsGen,
    required int learningsGen,
    required HostId hostId,
    required int sessionId,
    required RpcCancelToken cancelToken,
  }) async {
    bool isStillActive() =>
        _isCurrentSession(hostId, sessionId) &&
        generation == _refreshGeneration &&
        !cancelToken.isCancelled;

    Future<void> hydratePairings(int expectedGen, {int retriesLeft = 1}) async {
      List<BotConnectorPairingSummary>? fetched;
      try {
        final res = await rpc.callTyped<BotConnectorPairingListResult>(
          RpcMethods.botConnectorPairingList,
          params: const BotConnectorPairingListParams(
            onlyPending: true,
          ).toJson(),
          fromJson: BotConnectorPairingListResult.fromJson,
          cancelToken: cancelToken,
        );
        fetched = List<BotConnectorPairingSummary>.unmodifiable(res.requests);
      } on RpcRemoteException catch (err) {
        if (err.code == ErrorCode.deviceRevoked) {
          await _handleRpcFailure(err, requestHostId: hostId);
        }
        return;
      } catch (_) {
        return;
      }
      if (!isStillActive()) {
        return;
      }
      if (_pairingsGen != expectedGen) {
        if (retriesLeft > 0) {
          await hydratePairings(_pairingsGen, retriesLeft: retriesLeft - 1);
        }
        return;
      }
      final nowUtc = ref.read(clockProvider)().toUtc();
      final validBotIds = state.bots.map((bot) => bot.id).toSet();
      final filtered = fetched
          .where(
            (req) =>
                req.status == BotConnectorPairingStatus.pending &&
                !BotsState.isPairingExpired(req, nowUtc) &&
                validBotIds.contains(req.botId) &&
                !_deletedBotGens.containsKey(req.botId),
          )
          .toList(growable: false);
      _commitState(
        state.copyWith(
          pairings: List<BotConnectorPairingSummary>.unmodifiable(filtered),
        ),
        rescheduleSnooze: true,
      );
    }

    Future<void> hydrateChannels(int expectedGen, {int retriesLeft = 1}) async {
      List<BotChannelSummary>? fetched;
      try {
        final res = await rpc.callTyped<BotChannelListResult>(
          RpcMethods.botChannelList,
          params: const BotChannelListParams().toJson(),
          fromJson: BotChannelListResult.fromJson,
          cancelToken: cancelToken,
        );
        final sorted = List<BotChannelSummary>.of(res.channels)
          ..sort(compareChannels);
        fetched = List<BotChannelSummary>.unmodifiable(sorted);
      } on RpcRemoteException catch (err) {
        if (err.code == ErrorCode.deviceRevoked) {
          await _handleRpcFailure(err, requestHostId: hostId);
        }
        return;
      } catch (_) {
        return;
      }
      if (!isStillActive()) {
        return;
      }
      if (_channelsGen != expectedGen) {
        if (retriesLeft > 0) {
          await hydrateChannels(_channelsGen, retriesLeft: retriesLeft - 1);
        }
        return;
      }
      final validChannelIds = fetched.map((ch) => ch.id).toSet();
      _pendingChannelDispatches.removeWhere(
        (key, _) => !validChannelIds.contains(key.$1),
      );
      final prunedMessages = <BotChannelId, List<BotChannelMessage>>{
        for (final entry in state.channelMessagesById.entries)
          if (validChannelIds.contains(entry.key)) entry.key: entry.value,
      };
      final prunedHasMore = <BotChannelId, bool>{
        for (final entry in state.channelHasMoreById.entries)
          if (validChannelIds.contains(entry.key)) entry.key: entry.value,
      };
      final prunedNextBefore = <BotChannelId, BotChannelMessageId>{
        for (final entry in state.channelNextBeforeById.entries)
          if (validChannelIds.contains(entry.key)) entry.key: entry.value,
      };
      final prunedFetchedTail = <BotChannelId, BotChannelMessageId>{
        for (final entry in state.channelFetchedTailById.entries)
          if (validChannelIds.contains(entry.key)) entry.key: entry.value,
      };
      _commitState(
        state.copyWith(
          channels: fetched,
          channelMessagesById:
              Map<BotChannelId, List<BotChannelMessage>>.unmodifiable(
                prunedMessages,
              ),
          channelHasMoreById: Map<BotChannelId, bool>.unmodifiable(
            prunedHasMore,
          ),
          channelNextBeforeById:
              Map<BotChannelId, BotChannelMessageId>.unmodifiable(
                prunedNextBefore,
              ),
          channelFetchedTailById:
              Map<BotChannelId, BotChannelMessageId>.unmodifiable(
                prunedFetchedTail,
              ),
          hasLoadedChannels: true,
        ),
      );
    }

    Future<void> hydrateLearnings(
      int expectedGen, {
      int retriesLeft = 1,
    }) async {
      final out = <BotId, List<BotLearningProposal>>{};
      var methodUnsupported = false;
      for (final bot in bots) {
        if (!isStillActive()) {
          return;
        }
        if (_learningsGen != expectedGen) {
          if (retriesLeft > 0) {
            await hydrateLearnings(_learningsGen, retriesLeft: retriesLeft - 1);
          }
          return;
        }
        try {
          final res = await rpc.callTyped<BotLearningListResult>(
            RpcMethods.botLearningList,
            params: BotLearningListParams(
              botId: bot.id,
              includeDecided: false,
            ).toJson(),
            fromJson: BotLearningListResult.fromJson,
            cancelToken: cancelToken,
          );
          out[bot.id] = List<BotLearningProposal>.unmodifiable(res.proposals);
        } on RpcRemoteException catch (err) {
          if (err.code == ErrorCode.deviceRevoked) {
            await _handleRpcFailure(err, requestHostId: hostId);
            return;
          }
          if (err.code == ErrorCode.methodNotFound) {
            methodUnsupported = true;
            break;
          }
        } catch (_) {
          // Ignore transient per-bot learning fetch failures.
        }
      }
      if (methodUnsupported || !isStillActive()) {
        return;
      }
      if (_learningsGen != expectedGen) {
        if (retriesLeft > 0) {
          await hydrateLearnings(_learningsGen, retriesLeft: retriesLeft - 1);
        }
        return;
      }
      final validBotIds = state.bots.map((bot) => bot.id).toSet();
      final nextLearnings = <BotId, List<BotLearningProposal>>{
        for (final entry in state.learningsByBot.entries)
          if (validBotIds.contains(entry.key)) entry.key: entry.value,
        for (final entry in out.entries)
          if (validBotIds.contains(entry.key)) entry.key: entry.value,
      };
      _commitState(
        state.copyWith(
          learningsByBot: Map<BotId, List<BotLearningProposal>>.unmodifiable(
            nextLearnings,
          ),
        ),
      );
    }

    await Future.wait<void>(<Future<void>>[
      hydratePairings(pairingsGen),
      hydrateChannels(channelsGen),
      hydrateLearnings(learningsGen),
    ]);
  }

  /// Approves or rejects a pending learning proposal via `bot.learning.decide`.
  Future<BotLearningProposal?> decideLearning({
    required BotId botId,
    required BotLearningId proposalId,
    required bool approve,
    bool recordReaddGuard = true,
    String? note,
  }) async {
    if (state.isDecidingLearning(proposalId)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }
    final nextBusy = <BotLearningId>{...state.decidingLearningIds, proposalId};
    state = state.copyWith(
      decidingLearningIds: Set<BotLearningId>.unmodifiable(nextBusy),
      clearErrorMessage: true,
    );
    try {
      final res = await rpc.callTyped<BotLearningDecideResult>(
        RpcMethods.botLearningDecide,
        params: BotLearningDecideParams(
          botId: botId,
          proposalId: proposalId,
          approve: approve,
          recordReaddGuard: recordReaddGuard,
          note: note?.trim().isEmpty ?? true ? null : note!.trim(),
        ).toJson(),
        fromJson: BotLearningDecideResult.fromJson,
      );
      if (!_isCurrentSession(requestHostId, requestSessionId)) {
        return null;
      }
      _upsertLearningProposal(res.proposal);
      return res.proposal;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        state = state.copyWith(errorMessage: describeError(err));
        if (err is RpcRemoteException &&
            (err.code == ErrorCode.conflict ||
                err.code == ErrorCode.notFound)) {
          final detailGen = (_botDetailGenerations[botId] ?? 0) + 1;
          _botDetailGenerations[botId] = detailGen;
          final token = RpcCancelToken();
          _cancelDetailTokens(botId);
          _detailLearningTokens[botId] = token;
          unawaited(
            _refreshBotLearningsBestEffort(
              rpc,
              botId,
              detailGen: detailGen,
              hostId: requestHostId,
              sessionId: requestSessionId,
              cancelToken: token,
            ).whenComplete(() {
              if (identical(_detailLearningTokens[botId], token)) {
                _detailLearningTokens.remove(botId);
              }
            }),
          );
        }
      }
      return null;
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        final cleared = Set<BotLearningId>.of(state.decidingLearningIds)
          ..remove(proposalId);
        state = state.copyWith(
          decidingLearningIds: Set<BotLearningId>.unmodifiable(cleared),
        );
      }
    }
  }

  /// Approves or rejects an 8-digit external IM DM pairing code via
  /// `bot.connector.pairingResolve`.
  Future<BotConnectorPairingSummary?> resolvePairing({
    required String code,
    required bool approve,
  }) async {
    if (state.isResolvingPairing(code)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }
    final nextBusy = <String>{...state.resolvingPairingCodes, code};
    state = state.copyWith(
      resolvingPairingCodes: Set<String>.unmodifiable(nextBusy),
      clearErrorMessage: true,
    );
    try {
      final res = await rpc.callTyped<BotConnectorPairingResolveResult>(
        RpcMethods.botConnectorPairingResolve,
        params: BotConnectorPairingResolveParams(
          code: code,
          approve: approve,
        ).toJson(),
        fromJson: BotConnectorPairingResolveResult.fromJson,
      );
      if (!_isCurrentSession(requestHostId, requestSessionId)) {
        return null;
      }
      _upsertPairing(res.request);
      return res.request;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        state = state.copyWith(errorMessage: describeError(err));
        if (err is RpcRemoteException &&
            (err.code == ErrorCode.notFound ||
                err.code == ErrorCode.conflict ||
                err.code == ErrorCode.invalidParams)) {
          unawaited(
            _refreshPairingsBestEffort(
              rpc,
              hostId: requestHostId,
              sessionId: requestSessionId,
            ),
          );
        }
      }
      return null;
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        final cleared = Set<String>.of(state.resolvingPairingCodes)
          ..remove(code);
        state = state.copyWith(
          resolvingPairingCodes: Set<String>.unmodifiable(cleared),
        );
      }
    }
  }

  static int _dispatchStatusRank(BotChannelDispatchStatus status) {
    return switch (status) {
      BotChannelDispatchStatus.queued => 0,
      BotChannelDispatchStatus.running => 1,
      BotChannelDispatchStatus.completed ||
      BotChannelDispatchStatus.failed ||
      BotChannelDispatchStatus.skipped ||
      BotChannelDispatchStatus.interrupted => 2,
      BotChannelDispatchStatus.unknown => 0,
    };
  }

  static bool _shouldReplaceDispatch(
    BotChannelDispatch existing,
    BotChannelDispatch incoming,
  ) {
    final oldAttempt = existing.attempt;
    final newAttempt = incoming.attempt;
    if (oldAttempt != null && newAttempt != null && oldAttempt != newAttempt) {
      return newAttempt > oldAttempt;
    }
    final oldRank = _dispatchStatusRank(existing.status);
    final newRank = _dispatchStatusRank(incoming.status);
    if ((oldAttempt != null && oldAttempt == newAttempt) ||
        (existing.runId != null && existing.runId == incoming.runId)) {
      if (newRank != oldRank && (oldRank == 2 || newRank == 2)) {
        return newRank > oldRank;
      }
    }
    final cmp = incoming.updatedAt.compareTo(existing.updatedAt);
    if (cmp != 0) {
      return cmp > 0;
    }
    return newRank >= oldRank;
  }

  static List<BotChannelDispatch> _mergeDispatches(
    List<BotChannelDispatch> existing,
    List<BotChannelDispatch> incoming,
  ) {
    if (incoming.isEmpty) {
      return existing;
    }
    if (existing.isEmpty) {
      return List<BotChannelDispatch>.unmodifiable(incoming);
    }
    final byKey = <String, BotChannelDispatch>{
      for (final d in existing) '${d.sourceMessageId}:${d.botId}': d,
    };
    for (final d in incoming) {
      final key = '${d.sourceMessageId}:${d.botId}';
      final cur = byKey[key];
      if (cur == null || _shouldReplaceDispatch(cur, d)) {
        byKey[key] = d;
      }
    }
    final merged = byKey.values.toList()
      ..sort((a, b) {
        final byCreated = a.createdAt.compareTo(b.createdAt);
        return byCreated != 0 ? byCreated : a.botId.compareTo(b.botId);
      });
    return List<BotChannelDispatch>.unmodifiable(merged);
  }

  static BotChannelMessage _copyChannelMessageWithDispatches(
    BotChannelMessage msg,
    List<BotChannelDispatch> dispatches,
  ) {
    return BotChannelMessage(
      authorBotId: msg.authorBotId,
      authorKind: msg.authorKind,
      authorName: msg.authorName,
      channelId: msg.channelId,
      createdAt: msg.createdAt,
      dispatches: dispatches,
      handoffDepth: msg.handoffDepth,
      hostId: msg.hostId,
      id: msg.id,
      mentionedBotIds: msg.mentionedBotIds,
      runId: msg.runId,
      seq: msg.seq,
      text: msg.text,
    );
  }

  /// Loads chronological messages for a multi-Bot group channel via
  /// `bot.channel.messages`. Supports cursor-based backward pagination via
  /// [beforeMessageId] without duplicating, reordering, or truncating older
  /// history. Returns `true` only when the RPC succeeded and committed.
  Future<bool> loadChannelMessages(
    BotChannelId channelId, {
    int limit = 100,
    BotChannelMessageId? beforeMessageId,
  }) async {
    final connection = ref.read(connectionProvider);
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId = state.hostId ?? connection.activeHostId;
    if (rpc == null ||
        requestHostId == null ||
        !connection.isReady ||
        _isHostRevoked(requestHostId)) {
      return false;
    }
    if (_boundSessionId != connection.rpcSessionId) {
      _attachSession(connection, rpc);
    }
    final requestSessionId = _boundSessionId;
    if (requestSessionId <= 0) {
      return false;
    }
    final cachedCursor = state.channelNextBeforeMessageId(channelId);
    if (beforeMessageId != null) {
      if (state.isLoadingOlderChannel(channelId)) {
        return false;
      }
      final nextLoadingOlder = <BotChannelId>{
        ...state.loadingOlderChannelIds,
        channelId,
      };
      state = state.copyWith(
        loadingOlderChannelIds: Set<BotChannelId>.unmodifiable(
          nextLoadingOlder,
        ),
        clearErrorMessage: true,
      );
    } else {
      if (state.isLoadingChannel(channelId)) {
        return false;
      }
      final nextLoading = <BotChannelId>{...state.loadingChannelIds, channelId};
      state = state.copyWith(
        loadingChannelIds: Set<BotChannelId>.unmodifiable(nextLoading),
        clearErrorMessage: true,
      );
    }
    try {
      final res = await rpc.callTyped<BotChannelMessagesResult>(
        RpcMethods.botChannelMessages,
        params: BotChannelMessagesParams(
          channelId: channelId,
          limit: limit,
          beforeMessageId: beforeMessageId,
        ).toJson(),
        fromJson: BotChannelMessagesResult.fromJson,
      );
      if (!_isCurrentSession(requestHostId, requestSessionId)) {
        return false;
      }
      if (beforeMessageId != null &&
          state.channelNextBeforeMessageId(channelId) != cachedCursor) {
        return false;
      }
      final existing =
          state.channelMessagesById[channelId] ?? const <BotChannelMessage>[];
      BotChannelMessage? incomingOldest;
      BotChannelMessage? incomingNewest;
      for (final m in res.messages) {
        if (incomingOldest == null ||
            compareChannelMessages(m, incomingOldest) < 0) {
          incomingOldest = m;
        }
        if (incomingNewest == null ||
            compareChannelMessages(m, incomingNewest) > 0) {
          incomingNewest = m;
        }
      }
      final hasOlderExisting =
          incomingOldest != null &&
          existing.any(
            (old) => compareChannelMessages(old, incomingOldest!) < 0,
          );
      final oldestInCache = existing
          .where((old) => old.id == incomingOldest?.id)
          .firstOrNull;
      final fetchedTail = existing
          .where((old) => old.id == state.channelFetchedTailById[channelId])
          .firstOrNull;
      // Live copies of the overlapping message do not prove a historical page was fetched.
      final olderIsContiguous =
          oldestInCache != null &&
          fetchedTail != null &&
          compareChannelMessages(oldestInCache, fetchedTail) <= 0;
      final disjointReconnectGap =
          beforeMessageId == null &&
          hasOlderExisting &&
          !olderIsContiguous &&
          res.hasMore;
      final keptExisting = disjointReconnectGap
          ? <BotChannelMessage>[
              for (final old in existing)
                if (compareChannelMessages(old, incomingOldest) >= 0) old,
            ]
          : existing;
      final byId = <BotChannelMessageId, BotChannelMessage>{
        for (final msg in keptExisting) msg.id: msg,
      };
      for (final message in res.messages) {
        final incoming = _withPendingChannelDispatches(message);
        final cur = byId[incoming.id];
        if (cur == null) {
          byId[incoming.id] = incoming;
        } else {
          final mergedDispatches = _mergeDispatches(
            cur.dispatches,
            incoming.dispatches,
          );
          byId[incoming.id] = _copyChannelMessageWithDispatches(
            incoming,
            mergedDispatches,
          );
        }
      }
      final merged = byId.values.toList()..sort(compareChannelMessages);
      final nextMap = Map<BotChannelId, List<BotChannelMessage>>.of(
        state.channelMessagesById,
      )..[channelId] = List<BotChannelMessage>.unmodifiable(merged);
      final nextHasMore = Map<BotChannelId, bool>.of(state.channelHasMoreById);
      final nextBefore = Map<BotChannelId, BotChannelMessageId>.of(
        state.channelNextBeforeById,
      );
      final nextFetchedTail = Map<BotChannelId, BotChannelMessageId>.of(
        state.channelFetchedTailById,
      );
      if (beforeMessageId == null) {
        if (incomingNewest == null) {
          nextFetchedTail.remove(channelId);
        } else {
          nextFetchedTail[channelId] = incomingNewest.id;
        }
      }
      final alreadyLoadedOlder =
          beforeMessageId == null &&
          !disjointReconnectGap &&
          hasOlderExisting &&
          olderIsContiguous;
      if (beforeMessageId != null ||
          disjointReconnectGap ||
          !alreadyLoadedOlder) {
        nextHasMore[channelId] = res.hasMore;
        final cursor = res.nextBeforeMessageId;
        if (res.hasMore && cursor != null && cursor.isNotEmpty) {
          nextBefore[channelId] = cursor;
        } else {
          nextBefore.remove(channelId);
        }
      }
      _commitState(
        state.copyWith(
          channelMessagesById:
              Map<BotChannelId, List<BotChannelMessage>>.unmodifiable(nextMap),
          channelHasMoreById: Map<BotChannelId, bool>.unmodifiable(nextHasMore),
          channelNextBeforeById:
              Map<BotChannelId, BotChannelMessageId>.unmodifiable(nextBefore),
          channelFetchedTailById:
              Map<BotChannelId, BotChannelMessageId>.unmodifiable(
                nextFetchedTail,
              ),
        ),
      );
      return true;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return false;
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        if (beforeMessageId != null) {
          final cleared = Set<BotChannelId>.of(state.loadingOlderChannelIds)
            ..remove(channelId);
          state = state.copyWith(
            loadingOlderChannelIds: Set<BotChannelId>.unmodifiable(cleared),
          );
        } else {
          final cleared = Set<BotChannelId>.of(state.loadingChannelIds)
            ..remove(channelId);
          state = state.copyWith(
            loadingChannelIds: Set<BotChannelId>.unmodifiable(cleared),
          );
        }
      }
    }
  }

  /// Loads the next older page of messages for [channelId] using the persisted
  /// `nextBeforeMessageId` cursor (or oldest loaded message id).
  Future<bool> loadOlderChannelMessages(
    BotChannelId channelId, {
    int limit = 100,
  }) async {
    if (!state.channelHasMore(channelId) ||
        state.isLoadingOlderChannel(channelId)) {
      return false;
    }
    final cursor =
        state.channelNextBeforeMessageId(channelId) ??
        (state.channelMessages(channelId).isNotEmpty
            ? state.channelMessages(channelId).first.id
            : null);
    if (cursor == null || cursor.isEmpty) {
      return false;
    }
    return loadChannelMessages(
      channelId,
      limit: limit,
      beforeMessageId: cursor,
    );
  }

  /// Sends a user message to a multi-Bot group channel via `bot.channel.send`.
  Future<BotChannelSendResult?> sendChannelMessage({
    required BotChannelId channelId,
    required String text,
    List<BotId> explicitMentionBotIds = const <BotId>[],
  }) async {
    final trimmed = text.trim();
    if (trimmed.isEmpty || state.isSendingChannel(channelId)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }
    final nextSending = <BotChannelId>{...state.sendingChannelIds, channelId};
    state = state.copyWith(
      sendingChannelIds: Set<BotChannelId>.unmodifiable(nextSending),
      clearErrorMessage: true,
    );
    try {
      final res = await rpc.callTyped<BotChannelSendResult>(
        RpcMethods.botChannelSend,
        params: BotChannelSendParams(
          channelId: channelId,
          text: trimmed,
          explicitMentionBotIds: explicitMentionBotIds,
        ).toJson(),
        fromJson: BotChannelSendResult.fromJson,
      );
      if (!_isCurrentSession(requestHostId, requestSessionId)) {
        return null;
      }
      final hydrated = _copyChannelMessageWithDispatches(
        res.message,
        _mergeDispatches(res.message.dispatches, res.dispatches),
      );
      _appendChannelMessage(hydrated);
      return res;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        final cleared = Set<BotChannelId>.of(state.sendingChannelIds)
          ..remove(channelId);
        state = state.copyWith(
          sendingChannelIds: Set<BotChannelId>.unmodifiable(cleared),
        );
      }
    }
  }

  /// Retries failed, skipped, or interrupted Bot dispatches for a specific
  /// group channel message via `bot.channel.retry` without re-dispatching Bots
  /// that already completed or are currently running.
  Future<BotChannelRetryResult?> retryChannelDispatch({
    required BotChannelId channelId,
    required BotChannelMessageId messageId,
    BotId? botId,
  }) async {
    final busyKey = '$channelId:$messageId';
    if (state.retryingChannelMessageKeys.contains(busyKey)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }
    int? expectedAttempt;
    RunId? expectedRunId;
    String? expectedUpdatedAt;
    if (botId != null) {
      for (final msg in state.channelMessages(channelId)) {
        if (msg.id != messageId) continue;
        for (final d in msg.dispatches) {
          if (d.botId == botId) {
            expectedAttempt = d.attempt;
            expectedRunId = d.runId;
            expectedUpdatedAt = d.updatedAt;
            break;
          }
        }
        break;
      }
    }
    final nextRetrying = <String>{...state.retryingChannelMessageKeys, busyKey};
    state = state.copyWith(
      retryingChannelMessageKeys: Set<String>.unmodifiable(nextRetrying),
      clearErrorMessage: true,
    );
    try {
      final res = await rpc.callTyped<BotChannelRetryResult>(
        RpcMethods.botChannelRetry,
        params: BotChannelRetryParams(
          channelId: channelId,
          messageId: messageId,
          botId: botId,
          expectedAttempt: expectedAttempt,
          expectedRunId: expectedRunId,
          expectedUpdatedAt: expectedUpdatedAt,
        ).toJson(),
        fromJson: BotChannelRetryResult.fromJson,
      );
      if (!_isCurrentSession(requestHostId, requestSessionId)) {
        return null;
      }
      for (final d in res.dispatches) {
        _upsertChannelDispatch(d);
      }
      return res;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        final cleared = Set<String>.of(state.retryingChannelMessageKeys)
          ..remove(busyKey);
        state = state.copyWith(
          retryingChannelMessageKeys: Set<String>.unmodifiable(cleared),
        );
      }
    }
  }

  /// Starts a real new main topic for [botId] via `bot.topic.new`, archiving
  /// the previous non-empty main thread so its history stays revisit-able while
  /// preserving SOUL/MEMORY/BotItems.
  Future<BotTopicNewResult?> startNewTopic(BotId botId, {String? title}) async {
    if (state.isStartingNewTopic(botId)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }
    final nextBusy = <BotId>{...state.startingTopicBotIds, botId};
    state = state.copyWith(
      startingTopicBotIds: Set<BotId>.unmodifiable(nextBusy),
      clearErrorMessage: true,
    );
    try {
      final trimmedTitle = title?.trim();
      final res = await rpc.callTyped<BotTopicNewResult>(
        RpcMethods.botTopicNew,
        params: BotTopicNewParams(
          botId: botId,
          title: (trimmedTitle == null || trimmedTitle.isEmpty)
              ? null
              : trimmedTitle,
        ).toJson(),
        fromJson: BotTopicNewResult.fromJson,
      );
      if (!_isCurrentSession(requestHostId, requestSessionId)) {
        return null;
      }
      _applyBotChanged(BotChangedParams(bot: res.bot, removed: false));
      if (res.archivedTopic != null) {
        _upsertTask(res.archivedTopic!);
      }
      return res;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        final cleared = Set<BotId>.of(state.startingTopicBotIds)..remove(botId);
        state = state.copyWith(
          startingTopicBotIds: Set<BotId>.unmodifiable(cleared),
        );
      }
    }
  }

  /// Compacts the context of an existing Bot thread via `thread.compact`.
  /// Never hides local messages or fakes a cleared view on noop or failure.
  Future<ThreadCompactResult?> compactThread(
    ThreadId threadId, {
    String? instructions,
  }) async {
    if (state.isCompactingThread(threadId)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }
    final nextBusy = <ThreadId>{...state.compactingThreadIds, threadId};
    state = state.copyWith(
      compactingThreadIds: Set<ThreadId>.unmodifiable(nextBusy),
      clearErrorMessage: true,
    );
    try {
      final trimmed = instructions?.trim();
      final res = await rpc.callTyped<ThreadCompactResult>(
        RpcMethods.threadCompact,
        params: ThreadCompactParams(
          threadId: threadId,
          instructions: (trimmed == null || trimmed.isEmpty) ? null : trimmed,
        ).toJson(),
        fromJson: ThreadCompactResult.fromJson,
      );
      if (!_isCurrentSession(requestHostId, requestSessionId)) {
        return null;
      }
      return res;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        final cleared = Set<ThreadId>.of(state.compactingThreadIds)
          ..remove(threadId);
        state = state.copyWith(
          compactingThreadIds: Set<ThreadId>.unmodifiable(cleared),
        );
      }
    }
  }

  Future<BotTaskSummary> _probeTopicHistory(
    PigcodeRpcClient rpc,
    BotTaskSummary task, {
    RpcCancelToken? cancelToken,
  }) async {
    try {
      final result = await rpc.callTyped<ThreadEventsResult>(
        RpcMethods.threadEvents,
        params: ThreadEventsParams(
          threadId: task.threadId,
          afterSeq: 0,
          limit: 1,
        ).toJson(),
        fromJson: ThreadEventsResult.fromJson,
        cancelToken: cancelToken,
      );
      return task._withEvidence(result.latestSeq > 0);
    } on RpcRemoteException catch (err) {
      if (err.code == ErrorCode.deviceRevoked) rethrow;
      return task;
    } on RpcClientException {
      return task;
    }
  }

  Future<BotTaskListResult> _loadTopicList(
    PigcodeRpcClient rpc,
    BotId botId, {
    required bool includeArchived,
    RpcCancelToken? cancelToken,
  }) async {
    final result = await rpc.callTyped<BotTaskListResult>(
      RpcMethods.botTaskList,
      params: BotTaskListParams(
        botId: botId,
        includeArchived: includeArchived,
      ).toJson(),
      fromJson: BotTaskListResult.fromJson,
      cancelToken: cancelToken,
    );
    final tasks = result.tasks.toList();
    final pending = [
      for (var i = 0; i < tasks.length; i++)
        if (tasks[i]._needsEvidence) i,
    ];
    for (
      var offset = 0;
      offset < pending.length;
      offset += _activeTaskHydrationChunkSize
    ) {
      await Future.wait(
        pending.skip(offset).take(_activeTaskHydrationChunkSize).map((
          index,
        ) async {
          tasks[index] = await _probeTopicHistory(
            rpc,
            tasks[index],
            cancelToken: cancelToken,
          );
        }),
      );
    }
    return BotTaskListResult(tasks: tasks);
  }

  Future<void> _verifyLiveTopic(
    PigcodeRpcClient rpc,
    BotTaskSummary task,
    int session,
    int generation,
  ) async {
    try {
      final resolved = await _probeTopicHistory(rpc, task);
      if (_isCurrentSession(task.hostId, session) &&
          !_deletedBotGens.containsKey(task.botId) &&
          _taskLiveMutationGens[task.threadId] == generation &&
          resolved.hasConversation != null) {
        _upsertTask(resolved);
      }
    } on RpcRemoteException catch (err) {
      if (_isCurrentSession(task.hostId, session)) {
        await _handleRpcFailure(err, requestHostId: task.hostId);
      }
    }
  }

  /// Loads side tasks (`bot.task.list`), routines (`bot.routine.list`), and
  /// pending learnings (`bot.learning.list`) for [botId].
  Future<void> loadBotDetails(BotId botId) async {
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return;
    }

    final detailGen = (_botDetailGenerations[botId] ?? 0) + 1;
    _botDetailGenerations[botId] = detailGen;
    _setLoadingBot(botId, true);
    final startTasksGen = _tasksLiveGen;
    try {
      final results = await Future.wait<Object>(<Future<Object>>[
        _loadTopicList(rpc, botId, includeArchived: true),
        rpc.callTyped<BotRoutineListResult>(
          RpcMethods.botRoutineList,
          params: BotRoutineListParams(botId: botId).toJson(),
          fromJson: BotRoutineListResult.fromJson,
        ),
      ]);
      if (!_isCurrentSession(requestHostId, requestSessionId) ||
          _botDetailGenerations[botId] != detailGen ||
          _deletedBotGens.containsKey(botId)) {
        return;
      }

      final taskResult = results[0] as BotTaskListResult;
      final routineResult = results[1] as BotRoutineListResult;
      final mergedTasks = _mergeRefreshedTasks(
        existing: state.tasksByBot[botId] ?? const <BotTaskSummary>[],
        fetched: taskResult.tasks,
        startTasksGen: startTasksGen,
      );
      final sortedRuns = List<BotRoutineRunSummary>.of(routineResult.recentRuns)
        ..sort(_compareRoutineRuns);

      final nextTasks = Map<BotId, List<BotTaskSummary>>.of(state.tasksByBot)
        ..[botId] = mergedTasks;
      final nextRoutines =
          Map<BotId, BotRoutineListResult>.of(state.routinesByBot)
            ..[botId] = BotRoutineListResult(
              routines: List<BotRoutineSummary>.unmodifiable(
                routineResult.routines,
              ),
              recentRuns: List<BotRoutineRunSummary>.unmodifiable(
                sortedRuns.take(_maxCachedRoutineRunsPerBot),
              ),
            );

      _commitState(
        state.copyWith(
          tasksByBot: Map<BotId, List<BotTaskSummary>>.unmodifiable(nextTasks),
          routinesByBot: Map<BotId, BotRoutineListResult>.unmodifiable(
            nextRoutines,
          ),
          clearErrorMessage: true,
        ),
      );
      // Best-effort refresh of BotDetail (worktree mode, policies) and pending
      // learnings for this Bot (non-blocking so older Hosts or partial mocks
      // never stall Bot detail loading).
      final detailToken = RpcCancelToken();
      _cancelDetailTokens(botId);
      _detailLearningTokens[botId] = detailToken;
      unawaited(
        Future.wait<void>(<Future<void>>[
          _refreshBotDetailBestEffort(
            rpc,
            botId,
            detailGen: detailGen,
            hostId: requestHostId,
            sessionId: requestSessionId,
            cancelToken: detailToken,
          ),
          _refreshBotLearningsBestEffort(
            rpc,
            botId,
            detailGen: detailGen,
            hostId: requestHostId,
            sessionId: requestSessionId,
            cancelToken: detailToken,
          ),
        ]).whenComplete(() {
          if (identical(_detailLearningTokens[botId], detailToken)) {
            _detailLearningTokens.remove(botId);
          }
        }),
      );
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId) &&
          _botDetailGenerations[botId] == detailGen) {
        state = state.copyWith(errorMessage: describeError(err));
      }
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId) &&
          _botDetailGenerations[botId] == detailGen) {
        _setLoadingBot(botId, false);
      }
    }
  }

  Future<void> _refreshBotDetailBestEffort(
    PigcodeRpcClient rpc,
    BotId botId, {
    required int detailGen,
    required HostId hostId,
    required int sessionId,
    required RpcCancelToken cancelToken,
  }) async {
    try {
      final res = await rpc.callTyped<BotGetResult>(
        RpcMethods.botGet,
        params: BotGetParams(botId: botId).toJson(),
        fromJson: BotGetResult.fromJson,
        cancelToken: cancelToken,
      );
      if (!_isCurrentSession(hostId, sessionId) ||
          _botDetailGenerations[botId] != detailGen ||
          state.findBot(botId) == null) {
        return;
      }
      final nextDetails = Map<BotId, BotDetail>.of(state.detailsByBot)
        ..[botId] = res.bot;
      _commitState(
        state.copyWith(
          detailsByBot: Map<BotId, BotDetail>.unmodifiable(nextDetails),
        ),
      );
    } on RpcRemoteException catch (err) {
      if (err.code == ErrorCode.deviceRevoked) {
        await _handleRpcFailure(err, requestHostId: hostId);
      }
    } catch (_) {
      // Partial mocks or older Hosts degrade gracefully to Auto worktree mode.
    }
  }

  Future<void> _refreshBotLearningsBestEffort(
    PigcodeRpcClient rpc,
    BotId botId, {
    required int detailGen,
    required HostId hostId,
    required int sessionId,
    required RpcCancelToken cancelToken,
  }) async {
    try {
      final learningResult = await rpc.callTyped<BotLearningListResult>(
        RpcMethods.botLearningList,
        params: BotLearningListParams(
          botId: botId,
          includeDecided: false,
        ).toJson(),
        fromJson: BotLearningListResult.fromJson,
        cancelToken: cancelToken,
      );
      if (!_isCurrentSession(hostId, sessionId) ||
          _botDetailGenerations[botId] != detailGen ||
          state.findBot(botId) == null) {
        return;
      }
      final nextLearnings =
          Map<BotId, List<BotLearningProposal>>.of(state.learningsByBot)
            ..[botId] = List<BotLearningProposal>.unmodifiable(
              learningResult.proposals,
            );
      _commitState(
        state.copyWith(
          learningsByBot: Map<BotId, List<BotLearningProposal>>.unmodifiable(
            nextLearnings,
          ),
        ),
      );
    } on RpcRemoteException catch (err) {
      if (err.code == ErrorCode.deviceRevoked) {
        await _handleRpcFailure(err, requestHostId: hostId);
      }
    } catch (_) {
      // Older Hosts without Mobile learning review degrade gracefully.
    }
  }

  /// Answers a `NeedsYou` decision item via `bot.item.answer`.
  Future<BotItemSummary?> answerItem({
    required BotItemId itemId,
    int? selectedOptionIndex,
    String? text,
    int? expectedVersion,
  }) async {
    if (state.isSubmittingItem(itemId)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }

    final trimmedText = text?.trim();
    _setSubmittingItem(itemId, true);
    try {
      final result = await rpc.callTyped<BotItemAnswerResult>(
        RpcMethods.botItemAnswer,
        params: BotItemAnswerParams(
          itemId: itemId,
          selectedOptionIndex: selectedOptionIndex,
          text: (trimmedText == null || trimmedText.isEmpty)
              ? null
              : trimmedText,
          expectedVersion: expectedVersion,
        ).toJson(),
        fromJson: BotItemAnswerResult.fromJson,
      );
      if (!_isCurrentSession(requestHostId, requestSessionId)) {
        return null;
      }
      _upsertItemWithVersionGuard(result.item);
      if (state.focusedItemId == itemId &&
          result.item.status != BotItemStatus.needsYou) {
        state = state.copyWith(clearFocusedItemId: true);
      }
      return result.item;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        _setSubmittingItem(itemId, false);
      }
    }
  }

  /// Snoozes a `NeedsYou` item for [snoozeMinutes] via `bot.item.snooze`.
  Future<BotItemSummary?> snoozeItem({
    required BotItemId itemId,
    required int snoozeMinutes,
  }) async {
    if (state.isSubmittingItem(itemId)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }

    _setSubmittingItem(itemId, true);
    try {
      final result = await rpc.callTyped<BotItemSnoozeResult>(
        RpcMethods.botItemSnooze,
        params: BotItemSnoozeParams(
          itemId: itemId,
          snoozeMinutes: snoozeMinutes,
        ).toJson(),
        fromJson: BotItemSnoozeResult.fromJson,
      );
      if (!_isCurrentSession(requestHostId, requestSessionId)) {
        return null;
      }
      _upsertItemWithVersionGuard(result.item);
      if (state.focusedItemId == itemId) {
        state = state.copyWith(clearFocusedItemId: true);
      }
      return result.item;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        _setSubmittingItem(itemId, false);
      }
    }
  }

  /// Creates a parallel side task thread for [botId] via `bot.task.create`.
  Future<BotTaskSummary?> createSideTask({
    required BotId botId,
    required String title,
    required String prompt,
    ProjectId? projectId,
    bool? useWorktree,
  }) async {
    final trimmedTitle = title.trim();
    final trimmedPrompt = prompt.trim();
    if (trimmedTitle.isEmpty || trimmedPrompt.isEmpty) {
      return null;
    }
    if (state.isCreatingTask(botId)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }

    _setCreatingTask(botId, true);
    try {
      final result = await rpc.callTyped<BotTaskCreateResult>(
        RpcMethods.botTaskCreate,
        params: BotTaskCreateParams(
          botId: botId,
          title: trimmedTitle,
          prompt: trimmedPrompt,
          projectId: projectId,
          useWorktree: useWorktree,
        ).toJson(),
        fromJson: BotTaskCreateResult.fromJson,
      );
      if (!_isCurrentSession(requestHostId, requestSessionId)) {
        return null;
      }
      _upsertTask(result.task);
      return result.task;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        _setCreatingTask(botId, false);
      }
    }
  }

  /// Archives or unarchives a side task thread via `bot.task.archive`.
  Future<BotTaskSummary?> archiveSideTask({
    required BotId botId,
    required ThreadId threadId,
    required bool archived,
  }) async {
    if (state.isArchivingThread(threadId)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }

    _setArchivingThread(threadId, true);
    try {
      final result = await rpc.callTyped<BotTaskArchiveResult>(
        RpcMethods.botTaskArchive,
        params: BotTaskArchiveParams(
          botId: botId,
          threadId: threadId,
          archived: archived,
        ).toJson(),
        fromJson: BotTaskArchiveResult.fromJson,
      );
      if (!_isCurrentSession(requestHostId, requestSessionId)) {
        return null;
      }
      _upsertTask(result.task);
      return result.task;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        _setArchivingThread(threadId, false);
      }
    }
  }

  /// Enables or disables a scheduled Routine via `bot.routine.toggle`.
  Future<BotRoutineSummary?> toggleRoutine({
    required BotRoutineId routineId,
    required bool enabled,
  }) async {
    if (state.isTogglingRoutine(routineId)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }

    _setTogglingRoutine(routineId, true);
    try {
      final result = await rpc.callTyped<BotRoutineToggleResult>(
        RpcMethods.botRoutineToggle,
        params: BotRoutineToggleParams(
          routineId: routineId,
          enabled: enabled,
        ).toJson(),
        fromJson: BotRoutineToggleResult.fromJson,
      );
      if (!_isCurrentSession(requestHostId, requestSessionId)) {
        return null;
      }
      _upsertRoutine(result.routine);
      return result.routine;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        _setTogglingRoutine(routineId, false);
      }
    }
  }

  /// Triggers an immediate Routine execution via `bot.routine.runNow`.
  Future<BotRoutineRunSummary?> runRoutineNow({
    required BotRoutineId routineId,
  }) async {
    if (state.isRunningRoutine(routineId)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }

    _setRunningRoutine(routineId, true);
    try {
      final result = await rpc.callTyped<BotRoutineRunNowResult>(
        RpcMethods.botRoutineRunNow,
        params: BotRoutineIdParams(routineId: routineId).toJson(),
        fromJson: BotRoutineRunNowResult.fromJson,
      );
      if (!_isCurrentSession(requestHostId, requestSessionId)) {
        return null;
      }
      final botId = _findBotIdForRoutine(routineId);
      if (botId != null) {
        _upsertRoutineRun(botId, result.run);
      }
      return result.run;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        _setRunningRoutine(routineId, false);
      }
    }
  }

  /// Engages or disengages the Host's global fail-safe `ESTOP` via `bot.estop.set`.
  Future<BotEstopStatus?> setEstop({
    required bool engaged,
    String? reason,
  }) async {
    if (state.isSubmittingEstop) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }

    final trimmedReason = reason?.trim();
    state = state.copyWith(isSubmittingEstop: true, clearErrorMessage: true);
    try {
      final status = await rpc.callTyped<BotEstopStatus>(
        RpcMethods.botEstopSet,
        params: BotEstopSetParams(
          engaged: engaged,
          reason: (trimmedReason == null || trimmedReason.isEmpty)
              ? null
              : trimmedReason,
        ).toJson(),
        fromJson: BotEstopStatus.fromJson,
      );
      if (!_isCurrentSession(requestHostId, requestSessionId)) {
        return null;
      }
      _commitState(
        state.copyWith(
          estop: status,
          isSubmittingEstop: false,
          clearErrorMessage: true,
        ),
      );
      return status;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (_isCurrentSession(requestHostId, requestSessionId)) {
        state = state.copyWith(
          isSubmittingEstop: false,
          errorMessage: describeError(err),
        );
      }
      return null;
    } finally {
      if (_isCurrentSession(requestHostId, requestSessionId) &&
          state.isSubmittingEstop) {
        state = state.copyWith(isSubmittingEstop: false);
      }
    }
  }

  /// Highlights or clears a deep-linked `NeedsYou` decision card (e.g. from an
  /// APNs `item_*` notification tap).
  void focusItem(BotItemId? itemId) {
    if (_disposed) {
      return;
    }
    final normalized = itemId?.trim();
    if (normalized == null || normalized.isEmpty) {
      state = state.copyWith(clearFocusedItemId: true);
    } else {
      state = state.copyWith(focusedItemId: normalized);
    }
  }

  /// Clears any transient error message banner.
  void clearError() {
    if (!_disposed && state.errorMessage != null) {
      state = state.copyWith(clearErrorMessage: true);
    }
  }

  void _handleRpcNotification(RpcNotification notification) {
    if (_disposed) {
      return;
    }
    final rawParams = notification.params;
    if (rawParams is! Map<String, Object?>) {
      return;
    }
    try {
      switch (notification.method) {
        case RpcNotifications.botChanged:
          final params = BotChangedParams.fromJson(rawParams);
          _applyBotChanged(params);
        case RpcNotifications.botTaskChanged:
          final params = BotTaskChangedParams.fromJson(rawParams);
          final task = params.task;
          final known = state
              .tasksForBot(task.botId)
              .where((t) => t.threadId == task.threadId)
              .firstOrNull;
          _upsertTask(
            task._needsEvidence && known?.hasConversation == true
                ? task._withEvidence(true)
                : task,
          );
          if (task._needsEvidence &&
              known?.hasConversation != true &&
              !_deletedBotGens.containsKey(task.botId)) {
            final rpc = ref.read(connectionProvider.notifier).rpcClient;
            if (rpc != null) {
              unawaited(
                _verifyLiveTopic(
                  rpc,
                  task,
                  _boundSessionId,
                  _taskLiveMutationGens[task.threadId]!,
                ),
              );
            }
          }
        case RpcNotifications.botItemChanged:
          final params = BotItemChangedParams.fromJson(rawParams);
          _upsertItemWithVersionGuard(params.item);
        case RpcNotifications.botRoutineRunChanged:
          final params = BotRoutineRunChangedParams.fromJson(rawParams);
          _upsertRoutineRun(params.botId, params.run);
        case RpcNotifications.botEstopChanged:
          final params = BotEstopChangedParams.fromJson(rawParams);
          _commitState(state.copyWith(estop: params.estop));
        case RpcNotifications.botLearningChanged:
          final params = BotLearningChangedParams.fromJson(rawParams);
          _upsertLearningProposal(params.proposal);
        case RpcNotifications.botConnectorPairingChanged:
          final params = BotConnectorPairingChangedParams.fromJson(rawParams);
          _upsertPairing(params.request);
        case RpcNotifications.botChannelChanged:
          final params = BotChannelChangedParams.fromJson(rawParams);
          _applyChannelChanged(params);
        case RpcNotifications.botChannelMessageAppended:
          final params = BotChannelMessageAppendedParams.fromJson(rawParams);
          _appendChannelMessage(params.message);
        case RpcNotifications.botChannelDispatchChanged:
          final params = BotChannelDispatchChangedParams.fromJson(rawParams);
          _upsertChannelDispatch(params.dispatch);
      }
    } catch (_) {
      // Ignore malformed notification frames cleanly without crashing state.
    }
  }

  void _applyBotChanged(BotChangedParams params) {
    final botId = params.bot.id;
    _botsLiveGen += 1;
    if (params.removed) {
      _deletedBotGens[botId] = _botsLiveGen;
      _pairingsGen += 1;
      _botLiveMutationGens.remove(botId);
      _botDetailGenerations.remove(botId);
      final nextBots = state.bots
          .where((bot) => bot.id != botId)
          .toList(growable: false);
      final removedItemIds = state.items
          .where((item) => item.botId == botId)
          .map((item) => item.id)
          .toSet();
      _itemLiveMutationGens.removeWhere(
        (itemId, _) => removedItemIds.contains(itemId),
      );
      final nextItems = state.items
          .where((item) => item.botId != botId)
          .toList(growable: false);
      final removedTaskThreadIds =
          (state.tasksByBot[botId] ?? const <BotTaskSummary>[])
              .map((task) => task.threadId)
              .toSet();
      _taskLiveMutationGens.removeWhere(
        (threadId, _) => removedTaskThreadIds.contains(threadId),
      );
      final nextTasks = Map<BotId, List<BotTaskSummary>>.of(state.tasksByBot)
        ..remove(botId);
      final nextRoutines = Map<BotId, BotRoutineListResult>.of(
        state.routinesByBot,
      )..remove(botId);
      final nextLearnings = Map<BotId, List<BotLearningProposal>>.of(
        state.learningsByBot,
      )..remove(botId);
      final nextPairings = state.pairings
          .where((req) => req.botId != botId)
          .toList(growable: false);
      final nextLoadingBots = Set<BotId>.of(state.loadingBotIds)..remove(botId);
      final nextCreatingBots = Set<BotId>.of(state.creatingTaskBotIds)
        ..remove(botId);
      final clearFocused =
          state.focusedItemId != null &&
          removedItemIds.contains(state.focusedItemId);

      _commitState(
        state.copyWith(
          bots: List<BotSummary>.unmodifiable(nextBots),
          items: List<BotItemSummary>.unmodifiable(nextItems),
          tasksByBot: Map<BotId, List<BotTaskSummary>>.unmodifiable(nextTasks),
          routinesByBot: Map<BotId, BotRoutineListResult>.unmodifiable(
            nextRoutines,
          ),
          learningsByBot: Map<BotId, List<BotLearningProposal>>.unmodifiable(
            nextLearnings,
          ),
          pairings: List<BotConnectorPairingSummary>.unmodifiable(nextPairings),
          loadingBotIds: Set<BotId>.unmodifiable(nextLoadingBots),
          creatingTaskBotIds: Set<BotId>.unmodifiable(nextCreatingBots),
          clearFocusedItemId: clearFocused,
        ),
        rescheduleSnooze: true,
      );
      return;
    }

    _deletedBotGens.remove(botId);
    _botLiveMutationGens[botId] = _botsLiveGen;
    final nextBots = <BotSummary>[
      for (final existing in state.bots)
        if (existing.id != botId) existing,
      params.bot,
    ]..sort(_compareBots);

    _commitState(state.copyWith(bots: List<BotSummary>.unmodifiable(nextBots)));
  }

  List<BotItemSummary> _mergeRefreshedItems({
    required List<BotItemSummary> existing,
    required List<BotItemSummary> fetched,
    required int startItemsGen,
  }) {
    final byId = <BotItemId, BotItemSummary>{
      for (final item in fetched) item.id: item,
    };
    // Preserve newer optimistic/live updates AND brand-new live `bot.item.changed`
    // items that arrived while this `bot.item.list` snapshot was in flight.
    for (final current in existing) {
      final remote = byId[current.id];
      if (remote != null) {
        if (current.version > remote.version) {
          byId[current.id] = current;
        }
      } else if ((_itemLiveMutationGens[current.id] ?? 0) > startItemsGen) {
        byId[current.id] = current;
      }
    }
    return byId.values.toList(growable: false);
  }

  List<BotTaskSummary> _mergeRefreshedTasks({
    required List<BotTaskSummary> existing,
    required List<BotTaskSummary> fetched,
    required int startTasksGen,
  }) {
    final byThreadId = <ThreadId, BotTaskSummary>{
      for (final task in fetched) task.threadId: task,
    };
    for (final current in existing) {
      if ((_taskLiveMutationGens[current.threadId] ?? 0) > startTasksGen) {
        byThreadId[current.threadId] = current;
      } else if (current.hasConversation == true) {
        final remote = byThreadId[current.threadId];
        if (remote != null && remote.hasConversation != true) {
          byThreadId[current.threadId] = remote._withEvidence(true);
        }
      }
    }
    final merged = byThreadId.values.toList(growable: true)
      ..sort(_compareTasks);
    return List<BotTaskSummary>.unmodifiable(merged);
  }

  void _upsertItemWithVersionGuard(BotItemSummary incoming) {
    if (_deletedBotGens.containsKey(incoming.botId)) {
      return;
    }
    final existing = state.findItem(incoming.id);
    if (existing != null && existing.version > incoming.version) {
      return;
    }
    _itemsLiveGen += 1;
    _itemLiveMutationGens[incoming.id] = _itemsLiveGen;
    final nextItems = <BotItemSummary>[
      for (final item in state.items)
        if (item.id != incoming.id) item,
      incoming,
    ];
    final clearFocused =
        state.focusedItemId == incoming.id &&
        incoming.status != BotItemStatus.needsYou;

    _commitState(
      state.copyWith(
        items: List<BotItemSummary>.unmodifiable(nextItems),
        clearFocusedItemId: clearFocused,
      ),
      rescheduleSnooze: true,
    );
  }

  void _upsertLearningProposal(BotLearningProposal proposal) {
    if (_deletedBotGens.containsKey(proposal.botId)) {
      return;
    }
    _learningsGen += 1;
    final existing =
        state.learningsByBot[proposal.botId] ?? const <BotLearningProposal>[];
    final nextList = <BotLearningProposal>[
      for (final p in existing)
        if (p.id != proposal.id) p,
      if (proposal.status == BotLearningStatus.pending) proposal,
    ]..sort((a, b) => b.updatedAt.compareTo(a.updatedAt));
    final nextMap = Map<BotId, List<BotLearningProposal>>.of(
      state.learningsByBot,
    )..[proposal.botId] = List<BotLearningProposal>.unmodifiable(nextList);
    _commitState(
      state.copyWith(
        learningsByBot: Map<BotId, List<BotLearningProposal>>.unmodifiable(
          nextMap,
        ),
      ),
    );
  }

  Future<void> _refreshPairingsBestEffort(
    PigcodeRpcClient rpc, {
    required HostId hostId,
    required int sessionId,
  }) async {
    try {
      final res = await rpc.callTyped<BotConnectorPairingListResult>(
        RpcMethods.botConnectorPairingList,
        params: const BotConnectorPairingListParams(onlyPending: true).toJson(),
        fromJson: BotConnectorPairingListResult.fromJson,
      );
      if (!_isCurrentSession(hostId, sessionId)) {
        return;
      }
      _pairingsGen += 1;
      final nowUtc = ref.read(clockProvider)().toUtc();
      final validBotIds = state.bots.map((bot) => bot.id).toSet();
      final active = res.requests
          .where(
            (req) =>
                req.status == BotConnectorPairingStatus.pending &&
                !BotsState.isPairingExpired(req, nowUtc) &&
                validBotIds.contains(req.botId) &&
                !_deletedBotGens.containsKey(req.botId),
          )
          .toList(growable: false);
      _commitState(
        state.copyWith(
          pairings: List<BotConnectorPairingSummary>.unmodifiable(active),
        ),
        rescheduleSnooze: true,
      );
    } on RpcRemoteException catch (err) {
      if (err.code == ErrorCode.deviceRevoked) {
        await _handleRpcFailure(err, requestHostId: hostId);
      }
    } catch (_) {
      // Best-effort refresh after resolve error.
    }
  }

  void _upsertPairing(BotConnectorPairingSummary request) {
    if (_deletedBotGens.containsKey(request.botId)) {
      return;
    }
    _pairingsGen += 1;
    final nowUtc = ref.read(clockProvider)().toUtc();
    final nextList = <BotConnectorPairingSummary>[
      for (final existing in state.pairings)
        if (existing.code != request.code &&
            !BotsState.isPairingExpired(existing, nowUtc))
          existing,
      if (request.status == BotConnectorPairingStatus.pending &&
          !BotsState.isPairingExpired(request, nowUtc))
        request,
    ]..sort((a, b) => b.createdAt.compareTo(a.createdAt));
    _commitState(
      state.copyWith(
        pairings: List<BotConnectorPairingSummary>.unmodifiable(nextList),
      ),
      rescheduleSnooze: true,
    );
  }

  void _applyChannelChanged(BotChannelChangedParams params) {
    _channelsGen += 1;
    if (params.removed) {
      _pendingChannelDispatches.removeWhere(
        (key, _) => key.$1 == params.channel.id,
      );
      final nextChannels = state.channels
          .where((ch) => ch.id != params.channel.id)
          .toList(growable: false);
      final nextMsgs = Map<BotChannelId, List<BotChannelMessage>>.of(
        state.channelMessagesById,
      )..remove(params.channel.id);
      final nextHasMore = Map<BotChannelId, bool>.of(state.channelHasMoreById)
        ..remove(params.channel.id);
      final nextBefore = Map<BotChannelId, BotChannelMessageId>.of(
        state.channelNextBeforeById,
      )..remove(params.channel.id);
      final nextFetchedTail = Map<BotChannelId, BotChannelMessageId>.of(
        state.channelFetchedTailById,
      )..remove(params.channel.id);
      _commitState(
        state.copyWith(
          channels: List<BotChannelSummary>.unmodifiable(nextChannels),
          channelMessagesById:
              Map<BotChannelId, List<BotChannelMessage>>.unmodifiable(nextMsgs),
          channelHasMoreById: Map<BotChannelId, bool>.unmodifiable(nextHasMore),
          channelNextBeforeById:
              Map<BotChannelId, BotChannelMessageId>.unmodifiable(nextBefore),
          channelFetchedTailById:
              Map<BotChannelId, BotChannelMessageId>.unmodifiable(
                nextFetchedTail,
              ),
        ),
      );
      return;
    }
    final nextChannels = <BotChannelSummary>[
      for (final ch in state.channels)
        if (ch.id != params.channel.id) ch,
      params.channel,
    ]..sort(compareChannels);
    _commitState(
      state.copyWith(
        channels: List<BotChannelSummary>.unmodifiable(nextChannels),
      ),
    );
  }

  BotChannelMessage _withPendingChannelDispatches(BotChannelMessage message) {
    final pending = _pendingChannelDispatches.remove((
      message.channelId,
      message.id,
    ));
    return pending == null
        ? message
        : _copyChannelMessageWithDispatches(
            message,
            _mergeDispatches(message.dispatches, pending),
          );
  }

  void _appendChannelMessage(BotChannelMessage incoming) {
    final message = _withPendingChannelDispatches(incoming);
    final existing =
        state.channelMessagesById[message.channelId] ??
        const <BotChannelMessage>[];
    BotChannelMessage mergedMessage = message;
    final nextList = <BotChannelMessage>[];
    for (final m in existing) {
      if (m.id == message.id) {
        mergedMessage = _copyChannelMessageWithDispatches(
          message,
          _mergeDispatches(m.dispatches, message.dispatches),
        );
      } else {
        nextList.add(m);
      }
    }
    nextList
      ..add(mergedMessage)
      ..sort(compareChannelMessages);
    final nextMap = Map<BotChannelId, List<BotChannelMessage>>.of(
      state.channelMessagesById,
    )..[message.channelId] = List<BotChannelMessage>.unmodifiable(nextList);
    _commitState(
      state.copyWith(
        channelMessagesById:
            Map<BotChannelId, List<BotChannelMessage>>.unmodifiable(nextMap),
      ),
    );
  }

  void _upsertChannelDispatch(BotChannelDispatch dispatch) {
    final existing =
        state.channelMessagesById[dispatch.channelId] ??
        const <BotChannelMessage>[];
    var changed = false;
    final nextList = <BotChannelMessage>[
      for (final msg in existing)
        if (msg.id == dispatch.sourceMessageId)
          () {
            changed = true;
            return _copyChannelMessageWithDispatches(
              msg,
              _mergeDispatches(msg.dispatches, <BotChannelDispatch>[dispatch]),
            );
          }()
        else
          msg,
    ];
    if (!changed) {
      final key = (dispatch.channelId, dispatch.sourceMessageId);
      _pendingChannelDispatches[key] = _mergeDispatches(
        _pendingChannelDispatches[key] ?? const <BotChannelDispatch>[],
        <BotChannelDispatch>[dispatch],
      );
      // Unopened histories can be fetched from the Host; keep only recent unmatched events.
      if (_pendingChannelDispatches.length > 512) {
        _pendingChannelDispatches.remove(_pendingChannelDispatches.keys.first);
      }
      return;
    }
    final nextMap = Map<BotChannelId, List<BotChannelMessage>>.of(
      state.channelMessagesById,
    )..[dispatch.channelId] = List<BotChannelMessage>.unmodifiable(nextList);
    _commitState(
      state.copyWith(
        channelMessagesById:
            Map<BotChannelId, List<BotChannelMessage>>.unmodifiable(nextMap),
      ),
    );
  }

  void _upsertTask(BotTaskSummary task) {
    if (_deletedBotGens.containsKey(task.botId)) {
      return;
    }
    _tasksLiveGen += 1;
    _taskLiveMutationGens[task.threadId] = _tasksLiveGen;
    final existingList =
        state.tasksByBot[task.botId] ?? const <BotTaskSummary>[];
    final nextList = <BotTaskSummary>[
      for (final existing in existingList)
        if (existing.threadId != task.threadId) existing,
      task,
    ]..sort(_compareTasks);
    final nextMap = Map<BotId, List<BotTaskSummary>>.of(state.tasksByBot)
      ..[task.botId] = List<BotTaskSummary>.unmodifiable(nextList);
    _commitState(
      state.copyWith(
        tasksByBot: Map<BotId, List<BotTaskSummary>>.unmodifiable(nextMap),
      ),
    );
  }

  void _upsertRoutine(BotRoutineSummary routine) {
    if (_deletedBotGens.containsKey(routine.botId)) {
      return;
    }
    final existing = state.routinesByBot[routine.botId];
    final routines = <BotRoutineSummary>[
      if (existing != null)
        for (final r in existing.routines)
          if (r.id != routine.id) r,
      routine,
    ]..sort((a, b) => a.name.compareTo(b.name));
    final nextMap = Map<BotId, BotRoutineListResult>.of(state.routinesByBot)
      ..[routine.botId] = BotRoutineListResult(
        routines: List<BotRoutineSummary>.unmodifiable(routines),
        recentRuns: existing?.recentRuns ?? const <BotRoutineRunSummary>[],
      );
    _commitState(
      state.copyWith(
        routinesByBot: Map<BotId, BotRoutineListResult>.unmodifiable(nextMap),
      ),
    );
  }

  void _upsertRoutineRun(BotId botId, BotRoutineRunSummary run) {
    if (_deletedBotGens.containsKey(botId)) {
      return;
    }
    final existing = state.routinesByBot[botId];
    final nextRuns = <BotRoutineRunSummary>[
      for (final r in existing?.recentRuns ?? const <BotRoutineRunSummary>[])
        if (r.id != run.id) r,
      run,
    ]..sort(_compareRoutineRuns);
    final nextMap = Map<BotId, BotRoutineListResult>.of(state.routinesByBot)
      ..[botId] = BotRoutineListResult(
        routines: existing?.routines ?? const <BotRoutineSummary>[],
        recentRuns: List<BotRoutineRunSummary>.unmodifiable(
          nextRuns.take(_maxCachedRoutineRunsPerBot),
        ),
      );
    _commitState(
      state.copyWith(
        routinesByBot: Map<BotId, BotRoutineListResult>.unmodifiable(nextMap),
      ),
    );
  }

  BotId? _findBotIdForRoutine(BotRoutineId routineId) {
    for (final entry in state.routinesByBot.entries) {
      for (final routine in entry.value.routines) {
        if (routine.id == routineId) {
          return entry.key;
        }
      }
    }
    return null;
  }

  void _setSubmittingItem(BotItemId itemId, bool submitting) {
    final next = Set<BotItemId>.of(state.submittingItemIds);
    if (submitting) {
      next.add(itemId);
    } else {
      next.remove(itemId);
    }
    state = state.copyWith(
      submittingItemIds: Set<BotItemId>.unmodifiable(next),
      clearErrorMessage: submitting,
    );
  }

  void _setTogglingRoutine(BotRoutineId routineId, bool toggling) {
    final next = Set<BotRoutineId>.of(state.togglingRoutineIds);
    if (toggling) {
      next.add(routineId);
    } else {
      next.remove(routineId);
    }
    state = state.copyWith(
      togglingRoutineIds: Set<BotRoutineId>.unmodifiable(next),
      clearErrorMessage: toggling,
    );
  }

  void _setRunningRoutine(BotRoutineId routineId, bool running) {
    final next = Set<BotRoutineId>.of(state.runningRoutineIds);
    if (running) {
      next.add(routineId);
    } else {
      next.remove(routineId);
    }
    state = state.copyWith(
      runningRoutineIds: Set<BotRoutineId>.unmodifiable(next),
      clearErrorMessage: running,
    );
  }

  void _setLoadingBot(BotId botId, bool loading) {
    final next = Set<BotId>.of(state.loadingBotIds);
    if (loading) {
      next.add(botId);
    } else {
      next.remove(botId);
    }
    state = state.copyWith(loadingBotIds: Set<BotId>.unmodifiable(next));
  }

  void _setCreatingTask(BotId botId, bool creating) {
    final next = Set<BotId>.of(state.creatingTaskBotIds);
    if (creating) {
      next.add(botId);
    } else {
      next.remove(botId);
    }
    state = state.copyWith(
      creatingTaskBotIds: Set<BotId>.unmodifiable(next),
      clearErrorMessage: creating,
    );
  }

  void _setArchivingThread(ThreadId threadId, bool archiving) {
    final next = Set<ThreadId>.of(state.archivingThreadIds);
    if (archiving) {
      next.add(threadId);
    } else {
      next.remove(threadId);
    }
    state = state.copyWith(
      archivingThreadIds: Set<ThreadId>.unmodifiable(next),
      clearErrorMessage: archiving,
    );
  }

  Future<void> _handleRpcFailure(Object err, {HostId? requestHostId}) async {
    if (_disposed) {
      return;
    }
    if (err is RpcRemoteException && err.code == ErrorCode.deviceRevoked) {
      final hostId = requestHostId ?? ref.read(connectionProvider).activeHostId;
      if (hostId != null && !_disposed) {
        await ref.read(connectionProvider.notifier).handleDeviceRevoked(hostId);
      }
    }
  }
}

/// Global Riverpod provider for the active Host's Bots, `待你处理` inbox,
/// side tasks, routines, and fail-safe `ESTOP` state.
final NotifierProvider<BotsNotifier, BotsState> botsProvider =
    NotifierProvider<BotsNotifier, BotsState>(BotsNotifier.new);
