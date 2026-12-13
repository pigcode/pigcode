import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../core/formatters.dart';
import 'providers.dart';

/// Immutable state tracking global and per-thread pending approval / question
/// requests as well as submission progress.
final class ApprovalState {
  const ApprovalState({
    this.hostId,
    this.pendingById = const <RequestId, PendingRequestView>{},
    this.submittingIds = const <RequestId>{},
    this.lastFeedback,
    this.errorMessage,
  });

  final HostId? hostId;
  final Map<RequestId, PendingRequestView> pendingById;
  final Set<RequestId> submittingIds;
  final String? lastFeedback;
  final String? errorMessage;

  /// All pending requests ordered oldest-first so users process in order.
  List<PendingRequestView> get allPending {
    final items = pendingById.values.toList(growable: false)
      ..sort((a, b) => a.createdAt.compareTo(b.createdAt));
    return items;
  }

  int get pendingCount => pendingById.length;

  /// Pending approval or question requests belonging to [threadId].
  List<PendingRequestView> pendingForThread(ThreadId threadId) {
    final items =
        pendingById.values
            .where((request) => request.threadId == threadId)
            .toList(growable: false)
          ..sort((a, b) => a.createdAt.compareTo(b.createdAt));
    return items;
  }

  bool isSubmitting(RequestId requestId) => submittingIds.contains(requestId);

  ApprovalState copyWith({
    HostId? hostId,
    bool clearHostId = false,
    Map<RequestId, PendingRequestView>? pendingById,
    Set<RequestId>? submittingIds,
    String? lastFeedback,
    bool clearLastFeedback = false,
    String? errorMessage,
    bool clearErrorMessage = false,
  }) {
    return ApprovalState(
      hostId: clearHostId ? null : (hostId ?? this.hostId),
      pendingById: pendingById ?? this.pendingById,
      submittingIds: submittingIds ?? this.submittingIds,
      lastFeedback: clearLastFeedback
          ? null
          : (lastFeedback ?? this.lastFeedback),
      errorMessage: clearErrorMessage
          ? null
          : (errorMessage ?? this.errorMessage),
    );
  }
}

/// Riverpod notifier tracking `request.pending`, `request.resolved`,
/// `request.details`, `run.respondApproval`, and `run.answerQuestion`.
final class ApprovalNotifier extends Notifier<ApprovalState> {
  StreamSubscription<HostNotification>? _eventsSub;
  RpcCancelToken? _sessionCancelToken;
  int _boundSessionId = 0;
  int _livePendingEventGen = 0;
  bool _disposed = false;
  final Set<RequestId> _resolvedRequestIds = <RequestId>{};
  // A terminal event can arrive before a history page reveals the request id.
  final Set<(ThreadId, RunId)> _finishedRuns = {};
  final Set<ThreadId> _queuedHydrateThreads = <ThreadId>{};
  final Set<ThreadId> _inFlightHydrateThreads = <ThreadId>{};
  Future<void>? _activeHydrateFuture;

  @override
  ApprovalState build() {
    _disposed = false;

    ref.listen<HostConnectionState>(connectionProvider, (previous, next) {
      if (_disposed) {
        return;
      }
      if (previous?.activeHostId != next.activeHostId) {
        unawaited(_detachEvents());
        state = ApprovalState(hostId: next.activeHostId);
      }
      if (next.isReady && next.rpcSessionId != _boundSessionId) {
        _attach(next);
      } else if (!next.isReady && _boundSessionId != 0) {
        unawaited(_detachEvents());
        if (state.submittingIds.isNotEmpty) {
          state = state.copyWith(submittingIds: const <RequestId>{});
        }
      }
    });

    ref.onDispose(() {
      _disposed = true;
      _cancelHydration();
      unawaited(_detachEvents());
    });

    final currentConnection = ref.read(connectionProvider);
    if (currentConnection.isReady) {
      Future<void>.microtask(() {
        if (!_disposed) {
          final latest = ref.read(connectionProvider);
          if (latest.isReady && latest.rpcSessionId != _boundSessionId) {
            _attach(latest);
          }
        }
      });
    }

    return ApprovalState(hostId: currentConnection.activeHostId);
  }

  void _attach(HostConnectionState connection) {
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    if (rpc == null || !connection.isReady) {
      return;
    }
    final sessionId = connection.rpcSessionId;
    if (sessionId == _boundSessionId && _eventsSub != null) {
      return;
    }
    final hostId = connection.activeHostId;
    _boundSessionId = sessionId;
    _resolvedRequestIds.clear();
    _finishedRuns.clear();
    _cancelHydration();
    // P1 #39: Clear stale approvals even on same-host reconnect; SidebarNotifier
    // and BotsNotifier immediately rehydrate unresolved approvals via
    // `hydratePendingForThreads` once thread/bot lists load.
    state = ApprovalState(hostId: hostId);
    unawaited(_eventsSub?.cancel());
    _eventsSub = rpc.events.listen((notification) {
      if (_disposed || _boundSessionId != sessionId) {
        return;
      }
      _handleNotification(notification);
    });
  }

  void _cancelHydration() {
    _sessionCancelToken?.cancel('superseded');
    _sessionCancelToken = null;
    _queuedHydrateThreads.clear();
    _inFlightHydrateThreads.clear();
    _activeHydrateFuture = null;
  }

  /// Hydrates unresolved approval/question requests across [threadIds] on the
  /// active Host when `host.status` reports pending requests (or after reconnect).
  ///
  /// Concurrent callers in the same session (e.g. `SidebarNotifier` and
  /// `BotsNotifier` hydrating simultaneously on reconnect) are coalesced via
  /// [_inFlightHydrateThreads] and [_queuedHydrateThreads] without permanently
  /// skipping future refreshes after zero-pending checks or transient RPC errors.
  Future<void> hydratePendingForThreads(Iterable<ThreadId> threadIds) async {
    final connection = ref.read(connectionProvider);
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final hostId = connection.activeHostId;
    if (_disposed || rpc == null || !connection.isReady || hostId == null) {
      return;
    }
    if (connection.rpcSessionId != _boundSessionId) {
      _attach(connection);
    }
    final sessionId = _boundSessionId;
    if (sessionId <= 0) {
      return;
    }
    var added = false;
    for (final tid in threadIds) {
      // Always enqueue requested threads even if currently in-flight so a
      // concurrent re-trigger after a thread was already scanned in pass 1
      // schedules a merged pass 2 rather than being dropped.
      if (tid.isNotEmpty) {
        if (_queuedHydrateThreads.add(tid)) {
          added = true;
        }
      }
    }
    if (_activeHydrateFuture != null) {
      await _activeHydrateFuture;
      return;
    }
    if (!added) {
      return;
    }
    final token = _sessionCancelToken ??= RpcCancelToken();
    late final Future<void> fut;
    fut = () async {
      try {
        while (!_disposed &&
            !token.isCancelled &&
            _boundSessionId == sessionId &&
            state.hostId == hostId &&
            _queuedHydrateThreads.isNotEmpty) {
          final batch = Set<ThreadId>.of(_queuedHydrateThreads);
          _queuedHydrateThreads.clear();
          _inFlightHydrateThreads
            ..clear()
            ..addAll(batch);
          await _hydratePendingForSession(
            rpc,
            hostId,
            sessionId,
            candidateThreads: batch,
            cancelToken: token,
          );
          if (_boundSessionId == sessionId &&
              identical(_activeHydrateFuture, fut)) {
            _inFlightHydrateThreads.clear();
          }
        }
      } finally {
        if (_boundSessionId == sessionId &&
            identical(_activeHydrateFuture, fut)) {
          _inFlightHydrateThreads.clear();
          _activeHydrateFuture = null;
        }
      }
    }();
    _activeHydrateFuture = fut;
    await fut;
  }

  Future<void> _hydratePendingForSession(
    PigcodeRpcClient rpc,
    HostId hostId,
    int sessionId, {
    required Set<ThreadId> candidateThreads,
    required RpcCancelToken cancelToken,
  }) async {
    final startPendingGen = _livePendingEventGen;
    try {
      final status = await rpc.callTyped<HostStatusResult>(
        RpcMethods.hostStatus,
        fromJson: HostStatusResult.fromJson,
        cancelToken: cancelToken,
      );
      if (_disposed ||
          cancelToken.isCancelled ||
          _boundSessionId != sessionId ||
          state.hostId != hostId) {
        return;
      }
      if (status.pendingRequests <= 0) {
        // Never wipe live approval/question cards that arrived while
        // `host.status` was in flight.
        if (_livePendingEventGen == startPendingGen &&
            state.pendingById.isNotEmpty) {
          state = state.copyWith(
            pendingById: const <RequestId, PendingRequestView>{},
          );
        }
        return;
      }
      for (final tid in candidateThreads) {
        if (_disposed ||
            cancelToken.isCancelled ||
            _boundSessionId != sessionId ||
            state.hostId != hostId) {
          return;
        }
        try {
          final evRes = await rpc.callTyped<ThreadEventsResult>(
            RpcMethods.threadEvents,
            params: ThreadEventsParams(threadId: tid, limit: 50).toJson(),
            fromJson: ThreadEventsResult.fromJson,
            cancelToken: cancelToken,
          );
          if (_disposed ||
              cancelToken.isCancelled ||
              _boundSessionId != sessionId ||
              state.hostId != hostId) {
            return;
          }
          hydrateFromThreadEvents(tid, evRes.events);
        } on RpcRemoteException catch (err) {
          if (err.code == ErrorCode.deviceRevoked) {
            unawaited(
              ref.read(connectionProvider.notifier).handleDeviceRevoked(hostId),
            );
            return;
          }
        } catch (_) {
          // Best-effort hydration; skip inaccessible threads.
        }
      }
    } on RpcRemoteException catch (err) {
      if (err.code == ErrorCode.deviceRevoked) {
        unawaited(
          ref.read(connectionProvider.notifier).handleDeviceRevoked(hostId),
        );
      }
    } catch (_) {
      // Older hosts or mocked RPC clients without host.status remain unaffected.
    }
  }

  Future<void> _detachEvents() async {
    _boundSessionId = 0;
    _resolvedRequestIds.clear();
    _finishedRuns.clear();
    _cancelHydration();
    final sub = _eventsSub;
    _eventsSub = null;
    if (sub != null) {
      await sub.cancel();
    }
  }

  /// Hydrates unresolved approval/question requests found in a thread's
  /// subscribed or paginated [ThreadEvent] timeline.
  void hydrateFromThreadEvents(ThreadId threadId, List<ThreadEvent> events) {
    if (_disposed || events.isEmpty) {
      return;
    }
    // On a direct thread open the provider may have just been created. Bind
    // now so its deferred first attach cannot erase this page's requests.
    final connection = ref.read(connectionProvider);
    if (connection.isReady && connection.rpcSessionId != _boundSessionId) {
      _attach(connection);
    }
    final ordered = List<ThreadEvent>.of(events)
      ..sort((a, b) => a.seq.compareTo(b.seq));

    final unresolved = <RequestId, PendingRequestView>{};
    final resolvedIds = <RequestId>{};

    for (final event in ordered) {
      if (event.threadId != threadId) {
        continue;
      }
      switch (event.payload) {
        case ThreadEventPayloadApprovalRequested(
          :final requestId,
          :final approval,
        ):
          resolvedIds.remove(requestId);
          unresolved[requestId] = PendingRequestView(
            id: requestId,
            threadId: event.threadId,
            runId: event.runId ?? '',
            kind: PendingRequestKind.approval,
            createdAt: event.createdAt,
            approval: approval,
          );
        case ThreadEventPayloadQuestionRequested(
          :final requestId,
          :final questions,
        ):
          resolvedIds.remove(requestId);
          unresolved[requestId] = PendingRequestView(
            id: requestId,
            threadId: event.threadId,
            runId: event.runId ?? '',
            kind: PendingRequestKind.question,
            createdAt: event.createdAt,
            questions: questions,
          );
        case ThreadEventPayloadApprovalResolved(:final requestId):
          unresolved.remove(requestId);
          resolvedIds.add(requestId);
        case ThreadEventPayloadQuestionAnswered(:final requestId):
          unresolved.remove(requestId);
          resolvedIds.add(requestId);
        case ThreadEventPayloadRunCompleted() ||
            ThreadEventPayloadRunFailed() ||
            ThreadEventPayloadRunInterrupted():
          // Terminal run events implicitly expire any pending approval/question for that run
          // (Host intentionally omits ApprovalResolved/QuestionAnswered on crash/interrupt/timeout).
          final runId = event.runId;
          if (runId != null && runId.isNotEmpty) {
            _remember(_finishedRuns, (threadId, runId));
            // In a forward page the request may exist only in an earlier page.
            for (final request in state.pendingById.values) {
              if (request.threadId == threadId && request.runId == runId) {
                resolvedIds.add(request.id);
              }
            }
          }
          final evicted = <RequestId>[];
          for (final entry in unresolved.entries) {
            if (entry.value.threadId == event.threadId &&
                (event.runId == null ||
                    event.runId!.isEmpty ||
                    entry.value.runId.isEmpty ||
                    entry.value.runId == event.runId)) {
              evicted.add(entry.key);
            }
          }
          for (final id in evicted) {
            unresolved.remove(id);
            resolvedIds.add(id);
          }
        default:
          break;
      }
    }

    final next = Map<RequestId, PendingRequestView>.of(state.pendingById);
    var mutated = false;
    for (final resolvedId in resolvedIds) {
      if (!_resolvedRequestIds.contains(resolvedId)) {
        mutated = true;
      }
      _remember(_resolvedRequestIds, resolvedId);
      if (next.remove(resolvedId) != null) {
        mutated = true;
      }
    }
    for (final entry in unresolved.entries) {
      if (_expired(entry.key, threadId, entry.value.runId)) {
        continue;
      }
      if (!next.containsKey(entry.key)) {
        next[entry.key] = entry.value;
        mutated = true;
      }
    }
    if (mutated) {
      // R9-P2-12: Bump `_livePendingEventGen` whenever thread-event hydration
      // inserts or resolves pending requests so a concurrent stale
      // `host.status` (`pendingRequests == 0`) cannot wipe them.
      _livePendingEventGen += 1;
    }

    state = state.copyWith(
      pendingById: Map<RequestId, PendingRequestView>.unmodifiable(next),
    );
  }

  /// Queries `request.details` for a specific [requestId] and syncs local state.
  Future<PendingRequestView?> fetchRequestDetails(RequestId requestId) async {
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }
    try {
      final result = await rpc.requestDetails(
        RequestDetailsParams(requestId: requestId),
      );
      if (_disposed ||
          state.hostId != requestHostId ||
          _boundSessionId != requestSessionId) {
        return result.request;
      }
      final next = Map<RequestId, PendingRequestView>.of(state.pendingById);
      final req = result.request;
      if (req != null && !_expired(req.id, req.threadId, req.runId)) {
        _livePendingEventGen += 1;
        next[req.id] = req;
      } else {
        next.remove(requestId);
        if (req == null) {
          _livePendingEventGen += 1;
          _remember(_resolvedRequestIds, requestId);
        }
      }
      state = state.copyWith(
        pendingById: Map<RequestId, PendingRequestView>.unmodifiable(next),
        clearErrorMessage: true,
      );
      return req;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (!_disposed &&
          state.hostId == requestHostId &&
          _boundSessionId == requestSessionId) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    }
  }

  /// Submits a tool approval decision (`allow-once`, `allow-for-session`, or `deny`).
  Future<RequestActionState?> respondApproval({
    required RequestId requestId,
    required ApprovalDecision decision,
    String? reason,
  }) async {
    if (state.isSubmitting(requestId)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }

    _setSubmitting(requestId, true);
    try {
      final result = await rpc.runRespondApproval(
        RunRespondApprovalParams(
          requestId: requestId,
          decision: decision,
          reason: reason,
        ),
      );
      if (_disposed ||
          state.hostId != requestHostId ||
          _boundSessionId != requestSessionId) {
        return result.state;
      }
      _removePending(
        requestId,
        feedback: _actionStateFeedback(
          result.state,
          appliedMessage: '已提交审批：${approvalDecisionLabel(decision)}',
        ),
      );
      return result.state;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (!_disposed &&
          state.hostId == requestHostId &&
          _boundSessionId == requestSessionId) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (!_disposed &&
          state.hostId == requestHostId &&
          _boundSessionId == requestSessionId) {
        _setSubmitting(requestId, false);
      }
    }
  }

  /// Submits user answers to a pending interactive question request.
  Future<RequestActionState?> answerQuestion({
    required RequestId requestId,
    required List<QuestionAnswer> answers,
  }) async {
    if (state.isSubmitting(requestId)) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId =
        state.hostId ?? ref.read(connectionProvider).activeHostId;
    final requestSessionId = _boundSessionId;
    if (rpc == null || requestHostId == null || requestSessionId <= 0) {
      return null;
    }

    _setSubmitting(requestId, true);
    try {
      final result = await rpc.runAnswerQuestion(
        RunAnswerQuestionParams(requestId: requestId, answers: answers),
      );
      if (_disposed ||
          state.hostId != requestHostId ||
          _boundSessionId != requestSessionId) {
        return result.state;
      }
      _removePending(
        requestId,
        feedback: _actionStateFeedback(result.state, appliedMessage: '已提交回答'),
      );
      return result.state;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (!_disposed &&
          state.hostId == requestHostId &&
          _boundSessionId == requestSessionId) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (!_disposed &&
          state.hostId == requestHostId &&
          _boundSessionId == requestSessionId) {
        _setSubmitting(requestId, false);
      }
    }
  }

  /// Clears transient feedback / error banners.
  void clearFeedback() {
    if (!_disposed) {
      state = state.copyWith(clearLastFeedback: true, clearErrorMessage: true);
    }
  }

  void _handleNotification(HostNotification notification) {
    if (_disposed) {
      return;
    }
    switch (notification) {
      case RequestPendingNotification(:final params):
        final request = params.request;
        if (_expired(request.id, request.threadId, request.runId)) {
          return;
        }
        _livePendingEventGen += 1;
        final next = Map<RequestId, PendingRequestView>.of(state.pendingById)
          ..[params.request.id] = params.request;
        state = state.copyWith(
          pendingById: Map<RequestId, PendingRequestView>.unmodifiable(next),
        );
      case RequestResolvedNotification(:final params):
        _removePending(params.requestId);
      case ThreadEventNotification(:final params):
        final event = params.event;
        switch (event.payload) {
          case ThreadEventPayloadApprovalRequested(
            :final requestId,
            :final approval,
          ):
            if (_expired(requestId, event.threadId, event.runId)) {
              return;
            }
            _livePendingEventGen += 1;
            if (!state.pendingById.containsKey(requestId)) {
              final next =
                  Map<RequestId, PendingRequestView>.of(state.pendingById)
                    ..[requestId] = PendingRequestView(
                      id: requestId,
                      threadId: event.threadId,
                      runId: event.runId ?? '',
                      kind: PendingRequestKind.approval,
                      createdAt: event.createdAt,
                      approval: approval,
                    );
              state = state.copyWith(
                pendingById: Map<RequestId, PendingRequestView>.unmodifiable(
                  next,
                ),
              );
            }
          case ThreadEventPayloadQuestionRequested(
            :final requestId,
            :final questions,
          ):
            if (_expired(requestId, event.threadId, event.runId)) {
              return;
            }
            _livePendingEventGen += 1;
            if (!state.pendingById.containsKey(requestId)) {
              final next =
                  Map<RequestId, PendingRequestView>.of(state.pendingById)
                    ..[requestId] = PendingRequestView(
                      id: requestId,
                      threadId: event.threadId,
                      runId: event.runId ?? '',
                      kind: PendingRequestKind.question,
                      createdAt: event.createdAt,
                      questions: questions,
                    );
              state = state.copyWith(
                pendingById: Map<RequestId, PendingRequestView>.unmodifiable(
                  next,
                ),
              );
            }
          case ThreadEventPayloadApprovalResolved(:final requestId):
            _removePending(requestId);
          case ThreadEventPayloadQuestionAnswered(:final requestId):
            _removePending(requestId);
          case ThreadEventPayloadRunCompleted() ||
              ThreadEventPayloadRunFailed() ||
              ThreadEventPayloadRunInterrupted():
            _removePendingForRun(event.threadId, event.runId);
          default:
            break;
        }
      case CapabilitiesChangedNotification() ||
          ProjectChangedNotification() ||
          ThreadChangedNotification() ||
          ThreadDeltaNotification() ||
          TerminalOutputHostNotification() ||
          TerminalExitHostNotification() ||
          UnknownHostNotification():
        break;
    }
  }

  void _setSubmitting(RequestId requestId, bool submitting) {
    final next = Set<RequestId>.of(state.submittingIds);
    if (submitting) {
      next.add(requestId);
    } else {
      next.remove(requestId);
    }
    state = state.copyWith(
      submittingIds: Set<RequestId>.unmodifiable(next),
      clearErrorMessage: submitting,
    );
  }

  bool _expired(RequestId requestId, ThreadId threadId, RunId? runId) =>
      _resolvedRequestIds.contains(requestId) ||
      (runId != null && _finishedRuns.contains((threadId, runId)));

  void _remember<T>(Set<T> cache, T key) {
    cache.remove(key);
    if (cache.length >= 512) cache.remove(cache.first);
    cache.add(key);
  }

  void _removePending(RequestId requestId, {String? feedback}) {
    _livePendingEventGen += 1;
    _remember(_resolvedRequestIds, requestId);
    final next = Map<RequestId, PendingRequestView>.of(state.pendingById)
      ..remove(requestId);
    state = state.copyWith(
      pendingById: Map<RequestId, PendingRequestView>.unmodifiable(next),
      lastFeedback: feedback,
      clearErrorMessage: true,
    );
  }

  void _removePendingForRun(ThreadId threadId, RunId? runId) {
    if (runId != null && runId.isNotEmpty) {
      _remember(_finishedRuns, (threadId, runId));
    }
    final evicted = <RequestId>[];
    for (final entry in state.pendingById.entries) {
      if (entry.value.threadId == threadId &&
          (runId == null ||
              runId.isEmpty ||
              entry.value.runId.isEmpty ||
              entry.value.runId == runId)) {
        evicted.add(entry.key);
      }
    }
    if (evicted.isEmpty) {
      return;
    }
    _livePendingEventGen += 1;
    final next = Map<RequestId, PendingRequestView>.of(state.pendingById);
    for (final id in evicted) {
      _remember(_resolvedRequestIds, id);
      next.remove(id);
    }
    state = state.copyWith(
      pendingById: Map<RequestId, PendingRequestView>.unmodifiable(next),
    );
  }

  String _actionStateFeedback(
    RequestActionState actionState, {
    required String appliedMessage,
  }) {
    return switch (actionState) {
      RequestActionState.applied => appliedMessage,
      RequestActionState.alreadyHandled => '该请求已由其他设备处理',
      RequestActionState.expired => '该请求已过期',
      RequestActionState.unknown => appliedMessage,
    };
  }

  Future<void> _handleRpcFailure(Object err, {HostId? requestHostId}) async {
    if (err is RpcRemoteException && err.code == ErrorCode.deviceRevoked) {
      final hostId = requestHostId ?? ref.read(connectionProvider).activeHostId;
      if (hostId != null) {
        await ref.read(connectionProvider.notifier).handleDeviceRevoked(hostId);
      }
    }
  }
}

/// Global Riverpod provider for pending approvals and interactive questions.
final NotifierProvider<ApprovalNotifier, ApprovalState> approvalProvider =
    NotifierProvider<ApprovalNotifier, ApprovalState>(ApprovalNotifier.new);
