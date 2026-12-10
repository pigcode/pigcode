import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../core/connection_driver.dart';
import '../core/formatters.dart';
import 'providers.dart';

/// Bot and approval state for one paired Host. IDs inside a snapshot are Host-local.
final class BotInboxHost {
  const BotInboxHost({
    required this.profile,
    required this.bots,
    required this.badge,
    this.requests = const <PendingRequestView>[],
  });

  final HostProfile profile;
  final BotsState bots;
  final ConnectionBadge badge;
  final List<PendingRequestView> requests;

  bool get canReply =>
      badge == ConnectionBadge.lan || badge == ConnectionBadge.relay;

  List<PendingRequestView> get botRequests => requests
      .where((request) => bots.isBotThread(request.threadId))
      .toList(growable: false);

  BotInboxHost copyWith({
    BotsState? bots,
    ConnectionBadge? badge,
    List<PendingRequestView>? requests,
  }) => BotInboxHost(
    profile: profile,
    bots: bots ?? this.bots,
    badge: badge ?? this.badge,
    requests: requests ?? this.requests,
  );
}

final botInboxConnectionsProvider =
    NotifierProvider.autoDispose<
      BotInboxConnections,
      Map<HostId, BotInboxHost>
    >(BotInboxConnections.new);

/// Combines the selected Host's normal session with the inbox-only sessions.
final botsInboxProvider = Provider.autoDispose<List<BotInboxHost>>((ref) {
  final remote = ref.watch(botInboxConnectionsProvider);
  final profiles = ref.watch(hostProfilesProvider);
  final active = ref.watch(connectionProvider);
  final bots = ref.watch(botsProvider);
  final approvals = ref.watch(approvalProvider);
  final activeId = active.activeHostId;
  final firstId = activeId ?? profiles.selectedHostId;
  final hosts = <BotInboxHost>[];

  for (final profile in profiles.hosts.where(
    (profile) =>
        !profile.revoked &&
        remote[profile.hostId]?.badge != ConnectionBadge.revoked,
  )) {
    final id = profile.hostId;
    final saved = bots.cachedByHost[id];
    final previous = remote[id];
    final cached = previous?.bots.hasLoadedItems == true
        ? previous!.bots
        : BotsState(
            hostId: id,
            bots: saved?.bots ?? const <BotSummary>[],
            items: saved?.items ?? const <BotItemSummary>[],
            tasksByBot:
                saved?.tasksByBot ?? const <BotId, List<BotTaskSummary>>{},
            routinesByBot:
                saved?.routinesByBot ?? const <BotId, BotRoutineListResult>{},
            learningsByBot:
                saved?.learningsByBot ??
                const <BotId, List<BotLearningProposal>>{},
            pairings: saved?.pairings ?? const <BotConnectorPairingSummary>[],
            channels: saved?.channels ?? const <BotChannelSummary>[],
            channelMessagesById:
                saved?.channelMessagesById ??
                const <BotChannelId, List<BotChannelMessage>>{},
            estop: saved?.estop ?? const BotEstopStatus(engaged: false),
            hasLoadedItems: saved?.hasLoadedItems ?? false,
            hasLoadedChannels: saved?.hasLoadedChannels ?? false,
          );
    final snapshot = BotInboxHost(
      profile: profile,
      bots: id == activeId
          ? (bots.hostId == id &&
                    (bots.hasLoadedItems || !cached.hasLoadedItems)
                ? bots
                : cached.copyWith(focusedItemId: bots.focusedItemId))
          : previous?.bots.hasLoadedItems == true
          ? previous!.bots
          : cached.copyWith(errorMessage: previous?.bots.errorMessage),
      badge: id == activeId
          ? active.badge
          : previous?.badge ?? ConnectionBadge.offline,
      requests: id == activeId
          ? (approvals.hostId == id
                ? approvals.allPending
                : const <PendingRequestView>[])
          : previous?.requests ?? const <PendingRequestView>[],
    );
    if (id == firstId) {
      hosts.insert(0, snapshot);
    } else {
      hosts.add(snapshot);
    }
  }
  return List<BotInboxHost>.unmodifiable(hosts);
});

/// Owns foreground-only RPC sessions for the paired Hosts outside the primary
/// thread session. Item mutations are routed to the Host that owns the item.
final class BotInboxConnections
    extends AutoDisposeNotifier<Map<HostId, BotInboxHost>> {
  final _links = <HostId, _InboxLink>{};
  final _retry = <HostId, Timer>{};
  final _revoking = <HostId>{};
  final _unsupportedHosts = <HostId>{};
  Timer? _snoozeClock;
  bool _disposed = false;
  bool _foreground = true;

  @override
  Map<HostId, BotInboxHost> build() {
    _disposed = false;
    _foreground = _allowsConnections(WidgetsBinding.instance.lifecycleState);
    final lifecycle = AppLifecycleListener(
      onStateChange: (state) {
        _foreground = _allowsConnections(state);
        _reconcile();
      },
    );
    ref.listen(hostProfilesProvider, (_, _) => _reconcile());
    ref.listen(connectionProvider, (_, _) => _reconcile());
    ref.listen(botsProvider, _cachePreviousPrimary);
    ref.onDispose(() {
      _disposed = true;
      lifecycle.dispose();
      _snoozeClock?.cancel();
      for (final timer in _retry.values) {
        timer.cancel();
      }
      _retry.clear();
      final links = _links.values.toList();
      _links.clear();
      for (final link in links) {
        unawaited(link.close());
      }
    });
    scheduleMicrotask(_reconcile);
    return const <HostId, BotInboxHost>{};
  }

  static bool _allowsConnections(AppLifecycleState? state) =>
      state == null ||
      state == AppLifecycleState.resumed ||
      state == AppLifecycleState.inactive;

  void _reconcile() {
    if (_disposed) {
      return;
    }
    final profiles = ref.read(hostProfilesProvider);
    final primary = ref.read(connectionProvider);
    final usable = <HostId, HostProfile>{
      for (final profile in profiles.hosts)
        if (!profile.revoked) profile.hostId: profile,
    };
    final desired = <HostId, HostProfile>{
      if (_foreground && profiles.deviceKeyPair != null)
        for (final profile in usable.values)
          if (profile.hostId != primary.activeHostId &&
              !_revoking.contains(profile.hostId) &&
              !_unsupportedHosts.contains(profile.hostId) &&
              state[profile.hostId]?.badge != ConnectionBadge.revoked)
            profile.hostId: profile,
    };
    for (final link in _links.values.toList()) {
      final profile = desired[link.profile.hostId];
      if (profile == null || !link.matchesRoute(profile)) {
        _detach(link);
        final cached = state[link.profile.hostId];
        if (cached != null) {
          _publish(_disconnectedHostState(cached));
        }
      }
    }
    for (final id in _retry.keys.toList()) {
      if (!desired.containsKey(id)) {
        _retry.remove(id)?.cancel();
      }
    }
    if (state.keys.any((id) => !usable.containsKey(id))) {
      _unsupportedHosts.removeWhere((id) => !usable.containsKey(id));
      state = Map.unmodifiable({
        for (final entry in state.entries)
          if (usable.containsKey(entry.key)) entry.key: entry.value,
      });
      _scheduleSnooze();
    }
    for (final profile in desired.values) {
      if (!_links.containsKey(profile.hostId) &&
          !_retry.containsKey(profile.hostId)) {
        unawaited(_connect(profile, profiles.deviceKeyPair!));
      }
    }
  }

  void _cachePreviousPrimary(BotsState? previous, BotsState next) {
    final id = previous?.hostId;
    if (_disposed ||
        previous == null ||
        id == null ||
        id == next.hostId ||
        !previous.hasLoadedItems) {
      return;
    }
    final profile = ref.read(hostProfilesProvider).findById(id);
    if (profile == null || profile.revoked) {
      return;
    }
    final cached = _snapshot(profile);
    _publish(
      cached.copyWith(
        bots: cached.bots.copyWith(
          bots: previous.bots,
          items: previous.items,
          tasksByBot: previous.tasksByBot,
          routinesByBot: previous.routinesByBot,
          learningsByBot: previous.learningsByBot,
          pairings: previous.pairings,
          channels: previous.channels,
          channelMessagesById: previous.channelMessagesById,
          estop: previous.estop,
          hasLoadedItems: true,
          hasLoadedChannels: previous.hasLoadedChannels,
        ),
      ),
    );
  }

  BotInboxHost _snapshot(HostProfile profile) =>
      state[profile.hostId] ??
      BotInboxHost(
        profile: profile,
        bots: BotsState(hostId: profile.hostId),
        badge: ConnectionBadge.offline,
      );

  void _publish(BotInboxHost host) {
    state = Map.unmodifiable({...state, host.profile.hostId: host});
    _scheduleSnooze();
  }

  bool _current(_InboxLink link) =>
      !_disposed && identical(_links[link.profile.hostId], link);

  void _detach(_InboxLink link) {
    _links.remove(link.profile.hostId);
    unawaited(link.close());
  }

  Future<void> _connect(
    HostProfile profile,
    NoiseStaticKeyPair identity,
  ) async {
    _InboxLink? link;
    try {
      final driver = ref
          .read(connectionDriverFactoryProvider)
          .createDriver(
            localKeyPair: identity,
            allowInsecureLoopback: ref.read(allowInsecureLoopbackProvider),
          );
      final current = _InboxLink(profile, driver);
      link = current;
      _links[profile.hostId] = current;
      _publish(_snapshot(profile).copyWith(badge: ConnectionBadge.connecting));
      final welcome = await driver.connect(
        hostPublicKey: NoisePublicKey.fromBase64Url(profile.hostPublicKey),
        relayUrl: profile.relayUrl,
        relayToken: profile.relayToken,
        lanAddresses: profile.lanAddresses,
      );
      if (!_current(current)) {
        return;
      }
      if (welcome.hostId != profile.hostId ||
          driver.state.status != SecureLinkStatus.ready) {
        _disconnect(current, '无法验证主机连接');
        return;
      }

      final rpc = PigcodeRpcClient(transport: driver.rpcTransport);
      current.rpc = rpc;
      current.notifications = rpc.notifications.listen(
        (notification) => _onNotification(current, notification),
        onDone: () {
          if (!_current(current)) {
            return;
          }
          if (driver.state.status == SecureLinkStatus.revoked) {
            unawaited(_revoke(current));
          } else {
            _disconnect(current, null);
          }
        },
      );
      current.linkStates = driver.states.listen((next) {
        if (!_current(current)) {
          return;
        }
        if (next.status == SecureLinkStatus.ready) {
          _publish(_snapshot(profile).copyWith(badge: _readyBadge(next)));
        } else if (next.status == SecureLinkStatus.revoked) {
          unawaited(_revoke(current));
        } else if (next.status == SecureLinkStatus.incompatible ||
            next.status == SecureLinkStatus.disconnected) {
          _disconnect(current, next.disconnectReason);
        }
      });
      _publish(_snapshot(profile).copyWith(badge: _readyBadge(driver.state)));
      await _refresh(current);
    } catch (error) {
      if (link != null && _current(link)) {
        await _handleFailure(link, error);
      } else if (link == null && !_disposed) {
        _retryLater(profile.hostId);
      }
    }
  }

  static ConnectionBadge _readyBadge(SecureLinkState state) =>
      state.activeChannel == TransportChannel.lan
      ? ConnectionBadge.lan
      : ConnectionBadge.relay;

  void _retryLater(HostId id) {
    _retry[id]?.cancel();
    _retry[id] = Timer(const Duration(seconds: 5), () {
      _retry.remove(id);
      _reconcile();
    });
  }

  BotInboxHost _disconnectedHostState(
    BotInboxHost cached, {
    String? errorMessage,
  }) => cached.copyWith(
    badge: ConnectionBadge.offline,
    requests: const [],
    bots: cached.bots.copyWith(
      isLoading: false,
      isSubmittingEstop: false,
      submittingItemIds: const {},
      decidingLearningIds: const {},
      resolvingPairingCodes: const {},
      loadingChannelIds: const {},
      sendingChannelIds: const {},
      errorMessage: errorMessage,
      clearErrorMessage: errorMessage == null,
    ),
  );

  void _disconnect(
    _InboxLink link,
    String? message, {
    bool scheduleRetry = true,
  }) {
    _detach(link);
    if (scheduleRetry) {
      _retryLater(link.profile.hostId);
    }
    final cached = _snapshot(link.profile);
    _publish(_disconnectedHostState(cached, errorMessage: message));
  }

  Future<void> _revoke(_InboxLink link) async {
    final hostId = link.profile.hostId;
    _revoking.add(hostId);
    _detach(link);
    _publish(
      BotInboxHost(
        profile: link.profile,
        bots: BotsState(hostId: hostId),
        badge: ConnectionBadge.revoked,
      ),
    );
    try {
      await ref.read(connectionProvider.notifier).handleDeviceRevoked(hostId);
    } catch (_) {
      // Keep the revoked snapshot hidden if the profile update could not be saved.
    } finally {
      _revoking.remove(hostId);
      _reconcile();
    }
  }

  Future<void> _handleFailure(_InboxLink link, Object error) async {
    if (!_current(link)) {
      return;
    }
    if ((error is SecureLinkException &&
            error.code == SecureLinkErrorCode.revoked) ||
        (error is RpcRemoteException &&
            error.code == ErrorCode.deviceRevoked)) {
      await _revoke(link);
      return;
    }
    _disconnect(link, describeError(error));
  }

  void _scheduleRefresh(_InboxLink link) {
    link.refreshTimer?.cancel();
    link.refreshTimer = Timer(const Duration(milliseconds: 65), () {
      unawaited(_refresh(link));
    });
  }

  Future<void> _refresh(_InboxLink link) async {
    final rpc = link.rpc;
    if (!_current(link) || rpc == null || rpc.isClosed) {
      return;
    }
    if (link.refreshing) {
      link.refreshAgain = true;
      return;
    }
    link.refreshing = true;
    final revision = link.revision;
    final profile = link.profile;
    try {
      final results = await Future.wait<Object>([
        rpc.callTyped<BotListResult>(
          RpcMethods.botList,
          params: const BotListParams().toJson(),
          fromJson: BotListResult.fromJson,
        ),
        rpc.callTyped<BotItemListResult>(
          RpcMethods.botItemList,
          params: const BotItemListParams(
            includeClosed: false,
            onlyNeedsYou: false,
          ).toJson(),
          fromJson: BotItemListResult.fromJson,
        ),
      ]);
      if (!_current(link)) {
        return;
      }
      if (revision != link.revision) {
        link.refreshAgain = true;
        return;
      }
      final botList = results[0] as BotListResult;
      final itemList = results[1] as BotItemListResult;
      final bots = botList.bots
          .where((bot) => bot.hostId == profile.hostId)
          .toList(growable: false);
      final cached = _snapshot(profile);
      final validBotIds = bots.map((b) => b.id).toSet();
      final prunedTasksByBot = <BotId, List<BotTaskSummary>>{
        for (final entry in cached.bots.tasksByBot.entries)
          if (validBotIds.contains(entry.key)) entry.key: entry.value,
      };
      final prunedRoutinesByBot = <BotId, BotRoutineListResult>{
        for (final entry in cached.bots.routinesByBot.entries)
          if (validBotIds.contains(entry.key)) entry.key: entry.value,
      };
      final prunedLearningsByBot = <BotId, List<BotLearningProposal>>{
        for (final entry in cached.bots.learningsByBot.entries)
          if (validBotIds.contains(entry.key)) entry.key: entry.value,
      };
      _publish(
        cached.copyWith(
          bots: cached.bots.copyWith(
            bots: bots,
            tasksByBot: Map<BotId, List<BotTaskSummary>>.unmodifiable(
              prunedTasksByBot,
            ),
            routinesByBot: Map<BotId, BotRoutineListResult>.unmodifiable(
              prunedRoutinesByBot,
            ),
            learningsByBot: Map<BotId, List<BotLearningProposal>>.unmodifiable(
              prunedLearningsByBot,
            ),
            items: itemList.items
                .where(
                  (item) =>
                      item.hostId == profile.hostId &&
                      validBotIds.contains(item.botId),
                )
                .toList(growable: false),
            pairings: cached.bots.pairings
                .where((req) => validBotIds.contains(req.botId))
                .toList(growable: false),
            estop: botList.estop,
            hasLoadedItems: true,
            clearErrorMessage: true,
          ),
        ),
      );
      await _loadSideThreads(link, rpc, bots);
      if (!_current(link)) {
        return;
      }
      unawaited(_loadAuxExtensionsAndRequests(link, rpc));
    } catch (error) {
      if (error is RpcRemoteException &&
          error.code == ErrorCode.methodNotFound) {
        if (_current(link)) {
          _unsupportedHosts.add(link.profile.hostId);
          _disconnect(link, '此主机版本暂不支持 Bots', scheduleRetry: false);
        }
      } else {
        await _handleFailure(link, error);
      }
    } finally {
      link.refreshing = false;
      if (_current(link) && link.refreshAgain) {
        link.refreshAgain = false;
        _scheduleRefresh(link);
      }
    }
  }

  Future<void> _loadSideThreads(
    _InboxLink link,
    PigcodeRpcClient rpc,
    List<BotSummary> bots,
  ) async {
    final revision = link.revision;
    final cachedTasks = _snapshot(link.profile).bots.tasksByBot;
    final botsToQuery = bots.where(
      (bot) =>
          bot.activeTaskCount > 0 ||
          bot.sideUnreadDot ||
          (cachedTasks[bot.id]?.isNotEmpty ?? false),
    );
    final tasks = await Future.wait(
      botsToQuery.map((bot) async {
        try {
          final result = await rpc.callTyped<BotTaskListResult>(
            RpcMethods.botTaskList,
            params: BotTaskListParams(
              botId: bot.id,
              includeArchived: false,
            ).toJson(),
            fromJson: BotTaskListResult.fromJson,
          );
          return MapEntry(
            bot.id,
            result.tasks
                .where(
                  (task) =>
                      task.hostId == link.profile.hostId &&
                      task.botId == bot.id,
                )
                .toList(growable: false),
          );
        } catch (error) {
          if (error is RpcRemoteException &&
              error.code == ErrorCode.deviceRevoked) {
            await _handleFailure(link, error);
          }
          // R9-P2-10: Preserve cached side threads on transient RPC errors
          // instead of wiping them to `[]` (which would stop subsequent
          // refreshes from ever re-querying `Idle` side tasks).
          return MapEntry(
            bot.id,
            cachedTasks[bot.id] ?? const <BotTaskSummary>[],
          );
        }
      }),
    );
    if (_current(link) && link.revision == revision) {
      final cached = _snapshot(link.profile);
      _publish(
        cached.copyWith(
          bots: cached.bots.copyWith(
            tasksByBot: Map.unmodifiable(Map.fromEntries(tasks)),
          ),
        ),
      );
    } else if (_current(link)) {
      link.refreshAgain = true;
    }
  }

  /// Hydrates auxiliary Host's pending approval/question requests, 8-digit DM
  /// pairings, multi-Bot group channels, and pending learning proposals so
  /// auxiliary Hosts stay in full parity with the primary Host across reconnects
  /// and foreground resumes. Each subdomain commits independently and runs at
  /// most one bounded follow-up fetch if a live push bumped its generation while
  /// its snapshot was in flight.
  Future<void> _loadAuxExtensionsAndRequests(
    _InboxLink link,
    PigcodeRpcClient rpc,
  ) async {
    final invocationGen = ++link.extensionsGen;
    link.extensionsToken?.cancel('superseded');
    final cancelToken = RpcCancelToken();
    link.extensionsToken = cancelToken;
    final pairingsGen = ++link.pairingsGen;
    final channelsGen = ++link.channelsGen;
    final learningsGen = ++link.learningsGen;
    final requestsGen = ++link.requestsGen;
    final profile = link.profile;

    bool isStillActive() =>
        _current(link) &&
        link.extensionsGen == invocationGen &&
        !cancelToken.isCancelled;

    // Always read live Bots directly from the snapshot so deleting the last Bot
    // on an auxiliary Host never falls back to a stale pre-deletion list.
    List<BotSummary> currentBots() => _snapshot(profile).bots.bots;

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
          await _handleFailure(link, err);
        }
        return;
      } catch (_) {
        return;
      }
      if (!isStillActive()) {
        return;
      }
      if (link.pairingsGen != expectedGen) {
        if (retriesLeft > 0) {
          await hydratePairings(link.pairingsGen, retriesLeft: retriesLeft - 1);
        }
        return;
      }
      final cached = _snapshot(profile);
      final validBotIds = cached.bots.bots.map((bot) => bot.id).toSet();
      final nowUtc = ref.read(clockProvider)().toUtc();
      final filtered = fetched
          .where(
            (req) =>
                req.status == BotConnectorPairingStatus.pending &&
                !BotsState.isPairingExpired(req, nowUtc) &&
                validBotIds.contains(req.botId),
          )
          .toList(growable: false);
      _publish(
        cached.copyWith(
          bots: cached.bots.copyWith(
            pairings: List<BotConnectorPairingSummary>.unmodifiable(filtered),
          ),
        ),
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
          ..sort(BotsNotifier.compareChannels);
        fetched = List<BotChannelSummary>.unmodifiable(sorted);
      } on RpcRemoteException catch (err) {
        if (err.code == ErrorCode.deviceRevoked) {
          await _handleFailure(link, err);
        }
        return;
      } catch (_) {
        return;
      }
      if (!isStillActive()) {
        return;
      }
      if (link.channelsGen != expectedGen) {
        if (retriesLeft > 0) {
          await hydrateChannels(link.channelsGen, retriesLeft: retriesLeft - 1);
        }
        return;
      }
      final cached = _snapshot(profile);
      final validChannelIds = fetched.map((ch) => ch.id).toSet();
      final prunedMessages = <BotChannelId, List<BotChannelMessage>>{
        for (final entry in cached.bots.channelMessagesById.entries)
          if (validChannelIds.contains(entry.key)) entry.key: entry.value,
      };
      _publish(
        cached.copyWith(
          bots: cached.bots.copyWith(
            channels: fetched,
            channelMessagesById:
                Map<BotChannelId, List<BotChannelMessage>>.unmodifiable(
                  prunedMessages,
                ),
            hasLoadedChannels: true,
          ),
        ),
      );
    }

    Future<void> hydrateLearnings(
      int expectedGen, {
      int retriesLeft = 1,
    }) async {
      final out = <BotId, List<BotLearningProposal>>{};
      var methodUnsupported = false;
      final botsSnapshot = currentBots();
      for (final bot in botsSnapshot) {
        if (!isStillActive()) {
          return;
        }
        if (link.learningsGen != expectedGen) {
          if (retriesLeft > 0) {
            await hydrateLearnings(
              link.learningsGen,
              retriesLeft: retriesLeft - 1,
            );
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
            await _handleFailure(link, err);
            return;
          }
          if (err.code == ErrorCode.methodNotFound) {
            methodUnsupported = true;
            break;
          }
        } catch (_) {
          // Best-effort hydration.
        }
      }
      if (methodUnsupported || !isStillActive()) {
        return;
      }
      if (link.learningsGen != expectedGen) {
        if (retriesLeft > 0) {
          await hydrateLearnings(
            link.learningsGen,
            retriesLeft: retriesLeft - 1,
          );
        }
        return;
      }
      final cached = _snapshot(profile);
      final validBotIds = cached.bots.bots.map((bot) => bot.id).toSet();
      final mergedLearnings = <BotId, List<BotLearningProposal>>{
        for (final entry in cached.bots.learningsByBot.entries)
          if (validBotIds.contains(entry.key)) entry.key: entry.value,
        for (final entry in out.entries)
          if (validBotIds.contains(entry.key)) entry.key: entry.value,
      };
      _publish(
        cached.copyWith(
          bots: cached.bots.copyWith(
            learningsByBot: Map<BotId, List<BotLearningProposal>>.unmodifiable(
              mergedLearnings,
            ),
          ),
        ),
      );
    }

    Future<void> hydratePendingRequests(
      int expectedGen, {
      int retriesLeft = 1,
    }) async {
      List<PendingRequestView>? fetched;
      try {
        final status = await rpc.callTyped<HostStatusResult>(
          RpcMethods.hostStatus,
          fromJson: HostStatusResult.fromJson,
          cancelToken: cancelToken,
        );
        if (!isStillActive()) {
          return;
        }
        if (status.pendingRequests <= 0) {
          fetched = const <PendingRequestView>[];
        } else {
          final snap = _snapshot(profile).bots;
          final botsSnapshot = currentBots();
          final threadIds = <ThreadId>{
            for (final bot in botsSnapshot)
              if (bot.homeThreadId != null && bot.homeThreadId!.isNotEmpty)
                bot.homeThreadId!,
            for (final tasks in snap.tasksByBot.values)
              for (final task in tasks) task.threadId,
            for (final item in snap.items)
              if (item.threadId != null && item.threadId!.isNotEmpty)
                item.threadId!,
          };
          final unresolved = <RequestId, PendingRequestView>{};
          for (final tid in threadIds) {
            if (!isStillActive()) {
              return;
            }
            if (link.requestsGen != expectedGen) {
              if (retriesLeft > 0) {
                await hydratePendingRequests(
                  link.requestsGen,
                  retriesLeft: retriesLeft - 1,
                );
              }
              return;
            }
            try {
              final evRes = await rpc.callTyped<ThreadEventsResult>(
                RpcMethods.threadEvents,
                params: ThreadEventsParams(threadId: tid, limit: 50).toJson(),
                fromJson: ThreadEventsResult.fromJson,
                cancelToken: cancelToken,
              );
              final ordered = List<ThreadEvent>.of(evRes.events)
                ..sort((a, b) => a.seq.compareTo(b.seq));
              for (final ev in ordered) {
                switch (ev.payload) {
                  case ThreadEventPayloadApprovalRequested(
                    :final requestId,
                    :final approval,
                  ):
                    unresolved[requestId] = PendingRequestView(
                      id: requestId,
                      threadId: ev.threadId,
                      runId: ev.runId ?? '',
                      kind: PendingRequestKind.approval,
                      createdAt: ev.createdAt,
                      approval: approval,
                    );
                  case ThreadEventPayloadQuestionRequested(
                    :final requestId,
                    :final questions,
                  ):
                    unresolved[requestId] = PendingRequestView(
                      id: requestId,
                      threadId: ev.threadId,
                      runId: ev.runId ?? '',
                      kind: PendingRequestKind.question,
                      createdAt: ev.createdAt,
                      questions: questions,
                    );
                  case ThreadEventPayloadApprovalResolved(:final requestId):
                  case ThreadEventPayloadQuestionAnswered(:final requestId):
                    unresolved.remove(requestId);
                  case ThreadEventPayloadRunCompleted() ||
                      ThreadEventPayloadRunFailed() ||
                      ThreadEventPayloadRunInterrupted():
                    unresolved.removeWhere(
                      (_, req) =>
                          req.threadId == ev.threadId &&
                          (ev.runId == null ||
                              ev.runId!.isEmpty ||
                              req.runId.isEmpty ||
                              req.runId == ev.runId),
                    );
                  default:
                    break;
                }
              }
            } on RpcRemoteException catch (err) {
              if (err.code == ErrorCode.deviceRevoked) {
                await _handleFailure(link, err);
                return;
              }
            } catch (_) {
              // Skip inaccessible thread gracefully.
            }
          }
          fetched = List<PendingRequestView>.unmodifiable(unresolved.values);
        }
      } on RpcRemoteException catch (err) {
        if (err.code == ErrorCode.deviceRevoked) {
          await _handleFailure(link, err);
        }
        return;
      } catch (_) {
        return;
      }
      if (!isStillActive()) {
        return;
      }
      if (link.requestsGen != expectedGen) {
        if (retriesLeft > 0) {
          await hydratePendingRequests(
            link.requestsGen,
            retriesLeft: retriesLeft - 1,
          );
        }
        return;
      }
      final cached = _snapshot(profile);
      _publish(cached.copyWith(requests: fetched));
    }

    try {
      await Future.wait<void>(<Future<void>>[
        hydratePairings(pairingsGen),
        hydrateChannels(channelsGen),
        hydrateLearnings(learningsGen),
        hydratePendingRequests(requestsGen),
      ]);
    } finally {
      if (identical(link.extensionsToken, cancelToken)) {
        link.extensionsToken = null;
      }
    }
  }

  void _onNotification(_InboxLink link, RpcNotification notification) {
    final params = notification.params;
    if (!_current(link) || params is! Map<String, Object?>) {
      return;
    }
    final cached = _snapshot(link.profile);
    try {
      switch (notification.method) {
        case RpcNotifications.botChanged:
        case RpcNotifications.botTaskChanged:
          link.revision++;
          _scheduleRefresh(link);
        case RpcNotifications.botItemChanged:
          _upsertItem(link, BotItemChangedParams.fromJson(params).item);
        case RpcNotifications.botEstopChanged:
          link.revision++;
          final estop = BotEstopChangedParams.fromJson(params).estop;
          _publish(cached.copyWith(bots: cached.bots.copyWith(estop: estop)));
        case RpcNotifications.botLearningChanged:
          final prop = BotLearningChangedParams.fromJson(params).proposal;
          _upsertAuxLearning(link, prop);
        case RpcNotifications.botConnectorPairingChanged:
          final req = BotConnectorPairingChangedParams.fromJson(params).request;
          _upsertAuxPairing(link, req);
        case RpcNotifications.botChannelChanged:
          final chParams = BotChannelChangedParams.fromJson(params);
          _applyAuxChannelChanged(link, chParams);
        case RpcNotifications.botChannelMessageAppended:
          final msg = BotChannelMessageAppendedParams.fromJson(params).message;
          _appendAuxChannelMessage(link, msg);
        case RpcNotifications.requestPending:
          link.requestsGen++;
          final pending = RequestPendingParams.fromJson(params).request;
          _publish(
            cached.copyWith(
              requests: [
                ...cached.requests.where((entry) => entry.id != pending.id),
                pending,
              ],
            ),
          );
        case RpcNotifications.requestResolved:
          link.requestsGen++;
          final resolved = RequestResolvedParams.fromJson(params).requestId;
          _publish(
            cached.copyWith(
              requests: cached.requests
                  .where((entry) => entry.id != resolved)
                  .toList(growable: false),
            ),
          );
        case RpcNotifications.threadEvent:
          final ev = ThreadEventParams.fromJson(params).event;
          if (ev.payload is ThreadEventPayloadRunCompleted ||
              ev.payload is ThreadEventPayloadRunFailed ||
              ev.payload is ThreadEventPayloadRunInterrupted) {
            final filtered = cached.requests
                .where(
                  (entry) =>
                      !(entry.threadId == ev.threadId &&
                          (ev.runId == null ||
                              ev.runId!.isEmpty ||
                              entry.runId.isEmpty ||
                              entry.runId == ev.runId)),
                )
                .toList(growable: false);
            if (filtered.length != cached.requests.length) {
              link.requestsGen++;
              _publish(cached.copyWith(requests: filtered));
            }
          }
      }
    } on FormatException {
      // Malformed notifications do not invalidate the authenticated session.
    }
  }

  void _upsertItem(_InboxLink link, BotItemSummary item) {
    if (item.hostId != link.profile.hostId) {
      return;
    }
    final cached = _snapshot(link.profile);
    final validBotIds = cached.bots.bots.map((bot) => bot.id).toSet();
    if ((cached.bots.hasLoadedItems || validBotIds.isNotEmpty) &&
        !validBotIds.contains(item.botId)) {
      return;
    }
    final previous = cached.bots.findItem(item.id);
    if (previous != null && previous.version > item.version) {
      return;
    }
    link.revision++;
    _publish(
      cached.copyWith(
        bots: cached.bots.copyWith(
          items: [
            ...cached.bots.items.where((entry) => entry.id != item.id),
            item,
          ],
        ),
      ),
    );
  }

  void _upsertAuxLearning(_InboxLink link, BotLearningProposal proposal) {
    if (proposal.hostId != link.profile.hostId) {
      return;
    }
    final cached = _snapshot(link.profile);
    final validBotIds = cached.bots.bots.map((bot) => bot.id).toSet();
    if ((cached.bots.hasLoadedItems || validBotIds.isNotEmpty) &&
        !validBotIds.contains(proposal.botId)) {
      return;
    }
    link.learningsGen++;
    final existing =
        cached.bots.learningsByBot[proposal.botId] ??
        const <BotLearningProposal>[];
    final nextList = <BotLearningProposal>[
      for (final p in existing)
        if (p.id != proposal.id) p,
      if (proposal.status == BotLearningStatus.pending) proposal,
    ]..sort((a, b) => b.updatedAt.compareTo(a.updatedAt));
    final nextMap = Map<BotId, List<BotLearningProposal>>.of(
      cached.bots.learningsByBot,
    )..[proposal.botId] = List<BotLearningProposal>.unmodifiable(nextList);
    _publish(
      cached.copyWith(
        bots: cached.bots.copyWith(
          learningsByBot: Map<BotId, List<BotLearningProposal>>.unmodifiable(
            nextMap,
          ),
        ),
      ),
    );
  }

  void _upsertAuxPairing(_InboxLink link, BotConnectorPairingSummary request) {
    if (request.hostId != link.profile.hostId) {
      return;
    }
    final cached = _snapshot(link.profile);
    final validBotIds = cached.bots.bots.map((bot) => bot.id).toSet();
    if ((cached.bots.hasLoadedItems || validBotIds.isNotEmpty) &&
        !validBotIds.contains(request.botId)) {
      return;
    }
    link.pairingsGen++;
    final nowUtc = ref.read(clockProvider)().toUtc();
    final nextList = <BotConnectorPairingSummary>[
      for (final existing in cached.bots.pairings)
        if (existing.code != request.code &&
            !BotsState.isPairingExpired(existing, nowUtc))
          existing,
      if (request.status == BotConnectorPairingStatus.pending &&
          !BotsState.isPairingExpired(request, nowUtc))
        request,
    ]..sort((a, b) => b.createdAt.compareTo(a.createdAt));
    _publish(
      cached.copyWith(
        bots: cached.bots.copyWith(
          pairings: List<BotConnectorPairingSummary>.unmodifiable(nextList),
        ),
      ),
    );
  }

  void _applyAuxChannelChanged(
    _InboxLink link,
    BotChannelChangedParams params,
  ) {
    if (params.channel.hostId != link.profile.hostId) {
      return;
    }
    link.channelsGen++;
    final cached = _snapshot(link.profile);
    if (params.removed) {
      final nextChannels = cached.bots.channels
          .where((ch) => ch.id != params.channel.id)
          .toList(growable: false);
      final nextMsgs = Map<BotChannelId, List<BotChannelMessage>>.of(
        cached.bots.channelMessagesById,
      )..remove(params.channel.id);
      _publish(
        cached.copyWith(
          bots: cached.bots.copyWith(
            channels: List<BotChannelSummary>.unmodifiable(nextChannels),
            channelMessagesById:
                Map<BotChannelId, List<BotChannelMessage>>.unmodifiable(
                  nextMsgs,
                ),
          ),
        ),
      );
      return;
    }
    final nextChannels = <BotChannelSummary>[
      for (final ch in cached.bots.channels)
        if (ch.id != params.channel.id) ch,
      params.channel,
    ]..sort(BotsNotifier.compareChannels);
    _publish(
      cached.copyWith(
        bots: cached.bots.copyWith(
          channels: List<BotChannelSummary>.unmodifiable(nextChannels),
        ),
      ),
    );
  }

  void _appendAuxChannelMessage(_InboxLink link, BotChannelMessage message) {
    if (message.hostId != link.profile.hostId) {
      return;
    }
    final cached = _snapshot(link.profile);
    final existing =
        cached.bots.channelMessagesById[message.channelId] ??
        const <BotChannelMessage>[];
    final nextList = <BotChannelMessage>[
      for (final m in existing)
        if (m.id != message.id) m,
      message,
    ]..sort(BotsNotifier.compareChannelMessages);
    final trimmed = nextList.length > 500
        ? nextList.sublist(nextList.length - 500)
        : nextList;
    final nextMap = Map<BotChannelId, List<BotChannelMessage>>.of(
      cached.bots.channelMessagesById,
    )..[message.channelId] = List<BotChannelMessage>.unmodifiable(trimmed);
    _publish(
      cached.copyWith(
        bots: cached.bots.copyWith(
          channelMessagesById:
              Map<BotChannelId, List<BotChannelMessage>>.unmodifiable(nextMap),
        ),
      ),
    );
  }

  Future<void> refresh() async {
    _unsupportedHosts.clear();
    for (final timer in _retry.values) {
      timer.cancel();
    }
    _retry.clear();
    _reconcile();
    await Future.wait([
      ref.read(botsProvider.notifier).refresh(),
      for (final link in _links.values.toList()) _refresh(link),
    ]);
  }

  Future<BotItemSummary?> answer(
    HostId hostId,
    BotItemSummary item, {
    int? index,
    String? text,
  }) {
    if (item.hostId != hostId) {
      return Future.value(null);
    }
    final trimmedText = text?.trim();
    final effectiveText = (trimmedText == null || trimmedText.isEmpty)
        ? null
        : trimmedText;
    if (_isPrimary(hostId)) {
      return ref
          .read(botsProvider.notifier)
          .answerItem(
            itemId: item.id,
            selectedOptionIndex: index,
            text: effectiveText,
            expectedVersion: item.version,
          );
    }
    return _send(
      hostId,
      item,
      (rpc) async => (await rpc.callTyped<BotItemAnswerResult>(
        RpcMethods.botItemAnswer,
        params: BotItemAnswerParams(
          itemId: item.id,
          selectedOptionIndex: index,
          text: effectiveText,
          expectedVersion: item.version,
        ).toJson(),
        fromJson: BotItemAnswerResult.fromJson,
      )).item,
    );
  }

  /// Engages or disengages global ESTOP on any Host (primary or auxiliary).
  Future<BotEstopStatus?> setEstop(
    HostId hostId, {
    required bool engaged,
    String? reason,
  }) async {
    if (_isPrimary(hostId)) {
      return ref
          .read(botsProvider.notifier)
          .setEstop(engaged: engaged, reason: reason);
    }
    final link = _links[hostId];
    final rpc = link?.rpc;
    final host = state[hostId];
    if (link == null ||
        rpc == null ||
        rpc.isClosed ||
        host == null ||
        !host.canReply ||
        host.bots.isSubmittingEstop) {
      return null;
    }
    _publish(
      host.copyWith(
        bots: host.bots.copyWith(
          isSubmittingEstop: true,
          clearErrorMessage: true,
        ),
      ),
    );
    try {
      final trimmedReason = reason?.trim();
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
      if (!_current(link)) {
        return null;
      }
      final current = _snapshot(link.profile);
      _publish(
        current.copyWith(
          bots: current.bots.copyWith(
            estop: status,
            isSubmittingEstop: false,
            clearErrorMessage: true,
          ),
        ),
      );
      return status;
    } catch (error) {
      if (_current(link)) {
        if (error is RpcRemoteException &&
            error.code == ErrorCode.deviceRevoked) {
          await _revoke(link);
        } else {
          final current = _snapshot(link.profile);
          _publish(
            current.copyWith(
              bots: current.bots.copyWith(
                isSubmittingEstop: false,
                errorMessage: describeError(error),
              ),
            ),
          );
        }
      }
      return null;
    }
  }

  /// Approves or rejects a pending learning proposal on any Host.
  Future<BotLearningProposal?> decideLearning(
    HostId hostId, {
    required BotId botId,
    required BotLearningId proposalId,
    required bool approve,
    bool recordReaddGuard = true,
  }) async {
    if (_isPrimary(hostId)) {
      return ref
          .read(botsProvider.notifier)
          .decideLearning(
            botId: botId,
            proposalId: proposalId,
            approve: approve,
            recordReaddGuard: recordReaddGuard,
          );
    }
    final link = _links[hostId];
    final rpc = link?.rpc;
    final host = state[hostId];
    if (link == null ||
        rpc == null ||
        rpc.isClosed ||
        host == null ||
        !host.canReply ||
        host.bots.isDecidingLearning(proposalId)) {
      return null;
    }
    _publish(
      host.copyWith(
        bots: host.bots.copyWith(
          decidingLearningIds: {...host.bots.decidingLearningIds, proposalId},
          clearErrorMessage: true,
        ),
      ),
    );
    try {
      final res = await rpc.callTyped<BotLearningDecideResult>(
        RpcMethods.botLearningDecide,
        params: BotLearningDecideParams(
          botId: botId,
          proposalId: proposalId,
          approve: approve,
          recordReaddGuard: recordReaddGuard,
        ).toJson(),
        fromJson: BotLearningDecideResult.fromJson,
      );
      if (!_current(link)) {
        return null;
      }
      _upsertAuxLearning(link, res.proposal);
      return res.proposal;
    } catch (error) {
      if (_current(link)) {
        if (error is RpcRemoteException &&
            error.code == ErrorCode.deviceRevoked) {
          await _revoke(link);
        } else {
          final current = _snapshot(link.profile);
          _publish(
            current.copyWith(
              bots: current.bots.copyWith(errorMessage: describeError(error)),
            ),
          );
          if (error is RpcRemoteException &&
              (error.code == ErrorCode.conflict ||
                  error.code == ErrorCode.notFound)) {
            unawaited(_loadAuxExtensionsAndRequests(link, rpc));
          }
        }
      }
      return null;
    } finally {
      if (_current(link)) {
        final current = _snapshot(link.profile);
        _publish(
          current.copyWith(
            bots: current.bots.copyWith(
              decidingLearningIds: {...current.bots.decidingLearningIds}
                ..remove(proposalId),
            ),
          ),
        );
      }
    }
  }

  /// Clears a transient error banner for [hostId].
  void clearError(HostId hostId) {
    if (_isPrimary(hostId)) {
      ref.read(botsProvider.notifier).clearError();
      return;
    }
    final cached = state[hostId];
    if (cached != null && cached.bots.errorMessage != null) {
      _publish(
        cached.copyWith(bots: cached.bots.copyWith(clearErrorMessage: true)),
      );
    }
  }

  /// Approves or rejects an 8-digit external IM DM pairing code on any Host.
  Future<BotConnectorPairingSummary?> resolvePairing(
    HostId hostId, {
    required String code,
    required bool approve,
  }) async {
    if (_isPrimary(hostId)) {
      return ref
          .read(botsProvider.notifier)
          .resolvePairing(code: code, approve: approve);
    }
    final link = _links[hostId];
    final rpc = link?.rpc;
    final host = state[hostId];
    if (link == null ||
        rpc == null ||
        rpc.isClosed ||
        host == null ||
        !host.canReply ||
        host.bots.isResolvingPairing(code)) {
      return null;
    }
    _publish(
      host.copyWith(
        bots: host.bots.copyWith(
          resolvingPairingCodes: {...host.bots.resolvingPairingCodes, code},
          clearErrorMessage: true,
        ),
      ),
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
      if (!_current(link)) {
        return null;
      }
      _upsertAuxPairing(link, res.request);
      return res.request;
    } catch (error) {
      if (_current(link)) {
        if (error is RpcRemoteException &&
            error.code == ErrorCode.deviceRevoked) {
          await _revoke(link);
        } else {
          final current = _snapshot(link.profile);
          _publish(
            current.copyWith(
              bots: current.bots.copyWith(errorMessage: describeError(error)),
            ),
          );
          if (error is RpcRemoteException &&
              (error.code == ErrorCode.notFound ||
                  error.code == ErrorCode.conflict ||
                  error.code == ErrorCode.invalidParams)) {
            unawaited(_loadAuxExtensionsAndRequests(link, rpc));
          }
        }
      }
      return null;
    } finally {
      if (_current(link)) {
        final current = _snapshot(link.profile);
        _publish(
          current.copyWith(
            bots: current.bots.copyWith(
              resolvingPairingCodes: {...current.bots.resolvingPairingCodes}
                ..remove(code),
            ),
          ),
        );
      }
    }
  }

  Future<BotItemSummary?> snooze(
    HostId hostId,
    BotItemSummary item,
    int minutes,
  ) {
    if (item.hostId != hostId) {
      return Future.value(null);
    }
    if (_isPrimary(hostId)) {
      return ref
          .read(botsProvider.notifier)
          .snoozeItem(itemId: item.id, snoozeMinutes: minutes);
    }
    return _send(
      hostId,
      item,
      (rpc) async => (await rpc.callTyped<BotItemSnoozeResult>(
        RpcMethods.botItemSnooze,
        params: BotItemSnoozeParams(
          itemId: item.id,
          snoozeMinutes: minutes,
        ).toJson(),
        fromJson: BotItemSnoozeResult.fromJson,
      )).item,
    );
  }

  bool _isPrimary(HostId id) {
    final primary = ref.read(connectionProvider);
    return primary.isReady &&
        primary.activeHostId == id &&
        ref.read(botsProvider).hostId == id;
  }

  Future<BotItemSummary?> _send(
    HostId id,
    BotItemSummary item,
    Future<BotItemSummary> Function(PigcodeRpcClient) action,
  ) async {
    final link = _links[id];
    final rpc = link?.rpc;
    final host = state[id];
    if (link == null ||
        rpc == null ||
        rpc.isClosed ||
        host == null ||
        !host.canReply ||
        item.hostId != id ||
        host.bots.isSubmittingItem(item.id)) {
      return null;
    }

    void finish(BotsState Function(BotsState) update) {
      if (_current(link)) {
        final current = _snapshot(link.profile);
        _publish(current.copyWith(bots: update(current.bots)));
      }
    }

    finish(
      (bots) => bots.copyWith(
        submittingItemIds: {...bots.submittingItemIds, item.id},
        clearErrorMessage: true,
      ),
    );
    try {
      final updated = await action(rpc);
      if (!_current(link) || updated.hostId != id || updated.id != item.id) {
        return null;
      }
      _upsertItem(link, updated);
      return updated;
    } catch (error) {
      if (_current(link)) {
        if (error is RpcRemoteException &&
            error.code == ErrorCode.deviceRevoked) {
          await _revoke(link);
        } else {
          finish((bots) => bots.copyWith(errorMessage: describeError(error)));
          _scheduleRefresh(link);
        }
      }
      return null;
    } finally {
      finish(
        (bots) => bots.copyWith(
          submittingItemIds: {...bots.submittingItemIds}..remove(item.id),
        ),
      );
    }
  }

  void _scheduleSnooze() {
    _snoozeClock?.cancel();
    _snoozeClock = null;
    final now = ref.read(clockProvider)();
    DateTime? next;
    for (final host in state.values) {
      for (final item in host.bots.items) {
        final expiry = DateTime.tryParse(item.snoozedUntil ?? '');
        if (item.status == BotItemStatus.needsYou &&
            expiry != null &&
            expiry.isAfter(now) &&
            (next == null || expiry.isBefore(next))) {
          next = expiry;
        }
      }
      for (final req in host.bots.pairings) {
        final expiry = DateTime.tryParse(req.expiresAt)?.toUtc();
        if (req.status == BotConnectorPairingStatus.pending &&
            expiry != null &&
            expiry.isAfter(now) &&
            (next == null || expiry.isBefore(next))) {
          next = expiry;
        }
      }
    }
    if (next != null) {
      final rawDelay = next.difference(now);
      const minDelay = Duration(milliseconds: 50);
      const maxDelay = Duration(days: 1);
      final effectiveDelay = rawDelay <= minDelay
          ? minDelay
          : (rawDelay > maxDelay ? maxDelay : rawDelay);
      _snoozeClock = Timer(effectiveDelay, () {
        if (!_disposed) {
          final nowUtc = ref.read(clockProvider)().toUtc();
          final updated = <HostId, BotInboxHost>{};
          for (final entry in state.entries) {
            final host = entry.value;
            final activePairings = host.bots.pairings
                .where(
                  (req) =>
                      req.status == BotConnectorPairingStatus.pending &&
                      !BotsState.isPairingExpired(req, nowUtc),
                )
                .toList(growable: false);
            updated[entry.key] =
                activePairings.length == host.bots.pairings.length
                ? host
                : host.copyWith(
                    bots: host.bots.copyWith(
                      pairings: List<BotConnectorPairingSummary>.unmodifiable(
                        activePairings,
                      ),
                    ),
                  );
          }
          state = Map.unmodifiable(updated);
          _scheduleSnooze();
        }
      });
    }
  }
}

final class _InboxLink {
  _InboxLink(this.profile, this.driver);

  final HostProfile profile;
  final HostConnectionDriver driver;
  PigcodeRpcClient? rpc;
  StreamSubscription<RpcNotification>? notifications;
  StreamSubscription<SecureLinkState>? linkStates;
  Timer? refreshTimer;
  int revision = 0;
  int extensionsGen = 0;
  RpcCancelToken? extensionsToken;
  int pairingsGen = 0;
  int channelsGen = 0;
  int learningsGen = 0;
  int requestsGen = 0;
  bool refreshing = false;
  bool refreshAgain = false;

  bool matchesRoute(HostProfile other) =>
      profile.hostPublicKey == other.hostPublicKey &&
      profile.relayUrl == other.relayUrl &&
      profile.relayToken == other.relayToken &&
      listEquals(profile.lanAddresses, other.lanAddresses);

  Future<void> close() async {
    refreshTimer?.cancel();
    extensionsGen += 1;
    extensionsToken?.cancel('inbox closed');
    extensionsToken = null;
    await Future.wait([
      if (notifications != null) notifications!.cancel(),
      if (linkStates != null) linkStates!.cancel(),
      if (rpc != null) rpc!.close(closeTransport: false),
      driver.close('inbox connection released'),
    ]);
  }
}
