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
  int _boundSessionId = 0;
  bool _disposed = false;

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
      }
    });

    ref.onDispose(() {
      _disposed = true;
      unawaited(_detachEvents());
    });

    final currentConnection = ref.read(connectionProvider);
    if (currentConnection.isReady) {
      Future<void>.microtask(() {
        if (!_disposed) {
          _attach(ref.read(connectionProvider));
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
    _boundSessionId = sessionId;
    unawaited(_eventsSub?.cancel());
    _eventsSub = rpc.events.listen((notification) {
      if (_disposed || _boundSessionId != sessionId) {
        return;
      }
      _handleNotification(notification);
    });
  }

  Future<void> _detachEvents() async {
    _boundSessionId = 0;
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
        default:
          break;
      }
    }

    final next = Map<RequestId, PendingRequestView>.of(state.pendingById);
    for (final resolvedId in resolvedIds) {
      next.remove(resolvedId);
    }
    for (final entry in unresolved.entries) {
      next.putIfAbsent(entry.key, () => entry.value);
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
    if (rpc == null || requestHostId == null) {
      return null;
    }
    try {
      final result = await rpc.requestDetails(
        RequestDetailsParams(requestId: requestId),
      );
      if (_disposed || state.hostId != requestHostId) {
        return result.request;
      }
      final next = Map<RequestId, PendingRequestView>.of(state.pendingById);
      final req = result.request;
      if (req != null) {
        next[req.id] = req;
      } else {
        next.remove(requestId);
      }
      state = state.copyWith(
        pendingById: Map<RequestId, PendingRequestView>.unmodifiable(next),
        clearErrorMessage: true,
      );
      return req;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (!_disposed && state.hostId == requestHostId) {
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
    if (rpc == null || requestHostId == null) {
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
      if (_disposed || state.hostId != requestHostId) {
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
      if (!_disposed && state.hostId == requestHostId) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (!_disposed && state.hostId == requestHostId) {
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
    if (rpc == null || requestHostId == null) {
      return null;
    }

    _setSubmitting(requestId, true);
    try {
      final result = await rpc.runAnswerQuestion(
        RunAnswerQuestionParams(requestId: requestId, answers: answers),
      );
      if (_disposed || state.hostId != requestHostId) {
        return result.state;
      }
      _removePending(
        requestId,
        feedback: _actionStateFeedback(result.state, appliedMessage: '已提交回答'),
      );
      return result.state;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (!_disposed && state.hostId == requestHostId) {
        state = state.copyWith(errorMessage: describeError(err));
      }
      return null;
    } finally {
      if (!_disposed && state.hostId == requestHostId) {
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
          default:
            break;
        }
      case ProjectChangedNotification() ||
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

  void _removePending(RequestId requestId, {String? feedback}) {
    final next = Map<RequestId, PendingRequestView>.of(state.pendingById)
      ..remove(requestId);
    state = state.copyWith(
      pendingById: Map<RequestId, PendingRequestView>.unmodifiable(next),
      lastFeedback: feedback,
      clearErrorMessage: true,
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
