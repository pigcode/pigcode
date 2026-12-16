import 'dart:async';
import 'dart:collection';
import 'dart:convert';
import 'dart:math';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../core/formatters.dart';
import '../core/image_attachment_picker.dart';
import 'providers.dart';

/// Loading status for a lazy-fetched thread image attachment.
enum AttachmentLoadStatus { loading, loaded, error }

/// Cached state of a single image attachment fetched via `attachment.read`.
final class CachedAttachmentEntry {
  const CachedAttachmentEntry({
    required this.status,
    this.bytes,
    this.errorMessage,
  });

  final AttachmentLoadStatus status;
  final Uint8List? bytes;
  final String? errorMessage;
}

/// Incremental live stream buffer assembled from `thread.delta` notifications
/// for the currently executing run.
final class StreamingRunBuffer {
  const StreamingRunBuffer({
    required this.runId,
    this.text = '',
    this.reasoning = '',
    this.toolOutputs = const <String, String>{},
    this.lastRevisions = const <String, int>{},
  });

  final RunId runId;
  final String text;
  final String reasoning;
  final Map<String, String> toolOutputs;
  final Map<String, int> lastRevisions;

  bool get hasVisibleContent =>
      text.isNotEmpty ||
      reasoning.isNotEmpty ||
      toolOutputs.values.any((chunk) => chunk.isNotEmpty);

  StreamingRunBuffer copyWith({
    String? text,
    String? reasoning,
    Map<String, String>? toolOutputs,
    Map<String, int>? lastRevisions,
  }) {
    return StreamingRunBuffer(
      runId: runId,
      text: text ?? this.text,
      reasoning: reasoning ?? this.reasoning,
      toolOutputs: toolOutputs ?? this.toolOutputs,
      lastRevisions: lastRevisions ?? this.lastRevisions,
    );
  }
}

/// Immutable timeline & live streaming state for the currently opened Thread.
final class ThreadViewState {
  const ThreadViewState({
    this.threadId,
    this.summary,
    this.events = const <ThreadEvent>[],
    this.latestSeq = 0,
    this.hasMoreOlder = false,
    this.isLoadingInitial = false,
    this.isSubscribed = false,
    this.isLoadingOlder = false,
    this.isSending = false,
    this.isInterrupting = false,
    this.activeRun,
    this.streaming,
    this.attachmentCache = const <AttachmentId, CachedAttachmentEntry>{},
    this.errorMessage,
  });

  final ThreadId? threadId;
  final ThreadSummary? summary;
  final List<ThreadEvent> events;
  final int latestSeq;
  final bool hasMoreOlder;
  final bool isLoadingInitial;
  final bool isSubscribed;
  final bool isLoadingOlder;
  final bool isSending;
  final bool isInterrupting;
  final RunSummary? activeRun;
  final StreamingRunBuffer? streaming;
  final Map<AttachmentId, CachedAttachmentEntry> attachmentCache;
  final String? errorMessage;

  /// Oldest loaded `seq` cursor used for backward `beforeSeq` pagination.
  int? get oldestSeq => events.isEmpty ? null : events.first.seq;

  /// Whether a run is currently executing or awaiting approval/input.
  bool get isRunActive {
    final run = activeRun;
    if (run != null) {
      return run.status == RunStatus.queued ||
          run.status == RunStatus.running ||
          run.status == RunStatus.waitingApproval ||
          run.status == RunStatus.waitingInput;
    }
    final status = summary?.status;
    return status == ThreadStatus.queued ||
        status == ThreadStatus.running ||
        status == ThreadStatus.waitingApproval;
  }

  ThreadViewState copyWith({
    ThreadId? threadId,
    bool clearThreadId = false,
    ThreadSummary? summary,
    bool clearSummary = false,
    List<ThreadEvent>? events,
    int? latestSeq,
    bool? hasMoreOlder,
    bool? isLoadingInitial,
    bool? isSubscribed,
    bool? isLoadingOlder,
    bool? isSending,
    bool? isInterrupting,
    RunSummary? activeRun,
    bool clearActiveRun = false,
    StreamingRunBuffer? streaming,
    bool clearStreaming = false,
    Map<AttachmentId, CachedAttachmentEntry>? attachmentCache,
    String? errorMessage,
    bool clearErrorMessage = false,
  }) {
    return ThreadViewState(
      threadId: clearThreadId ? null : (threadId ?? this.threadId),
      summary: clearSummary ? null : (summary ?? this.summary),
      events: events ?? this.events,
      latestSeq: latestSeq ?? this.latestSeq,
      hasMoreOlder: hasMoreOlder ?? this.hasMoreOlder,
      isLoadingInitial: isLoadingInitial ?? this.isLoadingInitial,
      isSubscribed: isSubscribed ?? this.isSubscribed,
      isLoadingOlder: isLoadingOlder ?? this.isLoadingOlder,
      isSending: isSending ?? this.isSending,
      isInterrupting: isInterrupting ?? this.isInterrupting,
      activeRun: clearActiveRun ? null : (activeRun ?? this.activeRun),
      streaming: clearStreaming ? null : (streaming ?? this.streaming),
      attachmentCache: attachmentCache ?? this.attachmentCache,
      errorMessage: clearErrorMessage
          ? null
          : (errorMessage ?? this.errorMessage),
    );
  }
}

/// Riverpod notifier managing pure-`seq` pagination, real-time `thread.event`
/// and `thread.delta` stream concatenation, `run.start`, `run.interrupt`,
/// lazy LRU image attachment reads, and `readSeq` synchronization.
final class ThreadNotifier extends Notifier<ThreadViewState> {
  static const int defaultPageSize = 50;
  static const int maxCachedAttachments = 32;

  final LinkedHashMap<AttachmentId, CachedAttachmentEntry> _attachmentLru =
      LinkedHashMap<AttachmentId, CachedAttachmentEntry>();
  StreamSubscription<HostNotification>? _eventsSub;
  PigcodeRpcClient? _boundRpc;
  int _boundSessionId = 0;
  int _openGeneration = 0;
  int _summaryRevision = 0;
  int _lastSyncedReadSeq = 0;
  // A live notification may jump ahead while the preceding pages are in flight.
  // Keep the start of the gap across a failed request or another reconnect.
  int? _catchUpAfter;
  int _catchUpGeneration = 0;
  RpcCancelToken? _readSyncToken;
  bool _verifyThreadState = false;
  bool _disposed = false;

  @override
  ThreadViewState build() {
    _disposed = false;

    ref.listen<HostConnectionState>(connectionProvider, (previous, next) {
      if (_disposed) {
        return;
      }
      if (previous?.activeHostId != next.activeHostId) {
        _openGeneration += 1;
        _catchUpAfter = null;
        _readSyncToken?.cancel();
        unawaited(_detachEvents());
        _lastSyncedReadSeq = 0;
        _attachmentLru.clear();
        state = const ThreadViewState();
        return;
      }
      if (next.isReady && next.rpcSessionId != _boundSessionId) {
        _attach(next);
        final openThreadId = state.threadId;
        if (openThreadId != null) {
          unawaited(_catchUp(openThreadId, resubscribe: true));
        }
      } else if (!next.isReady && _boundSessionId != 0) {
        unawaited(_detachEvents());
      }
    });

    ref.onDispose(() {
      _disposed = true;
      _readSyncToken?.cancel();
      final openId = state.threadId;
      final rpc = _boundRpc;
      if (openId != null && rpc != null && !rpc.isClosed) {
        unawaited(
          rpc
              .threadUnsubscribe(ThreadUnsubscribeParams(threadId: openId))
              .catchError(
                (Object _) =>
                    const ThreadUnsubscribeResult(unsubscribed: false),
              ),
        );
      }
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

    return const ThreadViewState();
  }

  void _attach(HostConnectionState connection) {
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    if (rpc == null || !connection.isReady) {
      return;
    }
    final sessionId = connection.rpcSessionId;
    _boundRpc = rpc;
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
    _boundRpc = null;
    final sub = _eventsSub;
    _eventsSub = null;
    if (sub != null) {
      await sub.cancel();
    }
  }

  /// Opens [threadId], subscribes to live updates, loads the initial `seq` page,
  /// hydrates pending requests, and marks `readSeq`.
  Future<void> openThread(
    ThreadId threadId, {
    ThreadSummary? initialSummary,
    bool verifyThreadState = false,
    int limit = defaultPageSize,
  }) async {
    final previousId = state.threadId;
    if (previousId != null && previousId != threadId) {
      _unsubscribeBestEffort(previousId);
    }

    _openGeneration++;
    _catchUpAfter = null;
    _readSyncToken?.cancel();
    _verifyThreadState = verifyThreadState;
    _lastSyncedReadSeq = initialSummary?.readSeq ?? 0;

    final resolvedSummary = verifyThreadState
        ? null
        : initialSummary ?? ref.read(sidebarProvider).findThread(threadId);
    state = ThreadViewState(
      threadId: threadId,
      summary: resolvedSummary,
      isLoadingInitial: true,
      attachmentCache: Map<AttachmentId, CachedAttachmentEntry>.unmodifiable(
        _attachmentLru,
      ),
    );

    final connection = ref.read(connectionProvider);
    if (connection.isReady && _boundSessionId != connection.rpcSessionId) {
      _attach(connection);
    }
    await _catchUp(threadId, resubscribe: true, limit: limit);
  }

  /// Backward pure-`seq` pagination (`beforeSeq`) loading older history events.
  Future<void> loadOlderEvents({int limit = defaultPageSize}) async {
    final threadId = state.threadId;
    final oldestSeq = state.oldestSeq;
    if (threadId == null ||
        oldestSeq == null ||
        oldestSeq <= 1 ||
        !state.hasMoreOlder ||
        state.isLoadingOlder ||
        state.isLoadingInitial) {
      return;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId = ref.read(connectionProvider).activeHostId;
    if (rpc == null) {
      return;
    }

    final generation = _openGeneration;
    state = state.copyWith(isLoadingOlder: true, clearErrorMessage: true);
    try {
      final result = await rpc.threadEvents(
        ThreadEventsParams(
          threadId: threadId,
          beforeSeq: oldestSeq,
          limit: limit,
        ),
      );
      if (_disposed ||
          generation != _openGeneration ||
          state.threadId != threadId) {
        return;
      }

      final merged = _mergeSortedEvents(result.events, state.events);
      state = state.copyWith(
        events: merged,
        // A history page's latestSeq is the host tip, not the last loaded event.
        hasMoreOlder: result.hasMore,
        isLoadingOlder: false,
      );
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (!_disposed &&
          generation == _openGeneration &&
          state.threadId == threadId) {
        state = state.copyWith(
          isLoadingOlder: false,
          errorMessage: describeError(err),
        );
      }
    }
  }

  /// Load all newer pages through the thread head seen in the first response.
  Future<void> syncNewerEvents({int limit = defaultPageSize}) async {
    final threadId = state.threadId;
    if (threadId != null && !state.isLoadingInitial) {
      await _catchUp(threadId, resubscribe: !state.isSubscribed, limit: limit);
    }
  }

  Future<void> _catchUp(
    ThreadId threadId, {
    bool resubscribe = false,
    int limit = defaultPageSize,
  }) async {
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId = ref.read(connectionProvider).activeHostId;
    if (rpc == null) {
      state = state.copyWith(
        isLoadingInitial: false,
        errorMessage: '主机尚未连接，无法加载会话记录。',
      );
      return;
    }

    final generation = _openGeneration;
    final attempt = ++_catchUpGeneration;
    final summaryRevision = _summaryRevision;
    final initialRun = state.activeRun;
    bool current() =>
        !_disposed &&
        generation == _openGeneration &&
        attempt == _catchUpGeneration &&
        identical(_boundRpc, rpc) &&
        state.threadId == threadId;

    final after =
        _catchUpAfter ?? (state.isSubscribed ? state.latestSeq : null);
    _catchUpAfter = after;
    if (resubscribe) {
      state = state.copyWith(
        isSubscribed: false,
        isLoadingInitial: state.events.isEmpty,
        clearSummary: _verifyThreadState,
        // Old partial text may already have been committed while disconnected.
        // Reset before subscribing so deltas arriving during paging survive.
        clearStreaming: true,
        clearErrorMessage: true,
      );
    }
    try {
      final subscription = resubscribe
          ? await rpc.threadSubscribe(
              ThreadSubscribeParams(
                threadId: threadId,
                afterSeq: after,
                limit: limit,
              ),
            )
          : null;
      if (!current()) return;
      var page = subscription == null
          ? await rpc.threadEvents(
              ThreadEventsParams(
                threadId: threadId,
                afterSeq: after,
                limit: limit,
              ),
            )
          : ThreadEventsResult(
              events: subscription.events,
              latestSeq: subscription.latestSeq,
              hasMore: subscription.hasMore,
            );
      if (!current()) return;
      final target = page.latestSeq;
      final incoming = [...page.events];
      // With no cursor the first response is a tail page and hasMore points backwards.
      if (after != null) {
        var cursor = after;
        while (page.hasMore && cursor < target) {
          if (page.events.isEmpty || page.events.last.seq <= cursor) {
            throw StateError('会话分页没有前进，请重新同步。');
          }
          cursor = page.events.last.seq;
          if (cursor >= target) break;
          page = await rpc.threadEvents(
            ThreadEventsParams(
              threadId: threadId,
              afterSeq: cursor,
              beforeSeq: target + 1,
              limit: limit,
            ),
          );
          if (!current()) return;
          incoming.addAll(page.events);
        }
      }
      final merged = _mergeSortedEvents(state.events, incoming);
      final latest = max(
        state.latestSeq,
        max(target, merged.isEmpty ? 0 : merged.last.seq),
      );
      // A queued follow-up may be the first notification we see, before
      // the snapshot tells us which turn actually owns the thread.
      var run = subscription != null ? subscription.activeRun : initialRun;
      final boundary = subscription?.latestSeq ?? after ?? 0;
      var first = merged.length;
      while (first > 0 && merged[first - 1].seq > boundary) {
        first--;
      }
      for (var i = first; i < merged.length; i++) {
        run = _advanceRun(run, merged[i]);
      }
      // An early delta or command receipt may have arrived without an event.
      if (run == null && !identical(initialRun, state.activeRun)) {
        run = state.activeRun;
      }
      final finished = run == null || _hasTerminalEventForRun(merged, run.id);
      _catchUpAfter = null;
      state = state.copyWith(
        summary: _summaryRevision == summaryRevision
            ? subscription?.thread
            : null,
        events: merged,
        latestSeq: latest,
        hasMoreOlder: after == null ? page.hasMore : null,
        isLoadingInitial: false,
        isSubscribed: true,
        activeRun: run,
        clearActiveRun: finished,
        clearStreaming: finished || state.streaming?.runId != run.id,
        clearErrorMessage: true,
      );
      ref
          .read(approvalProvider.notifier)
          .hydrateFromThreadEvents(
            threadId,
            after == null
                ? merged
                : merged.where((e) => e.seq > after).toList(),
          );
      unawaited(
        _syncReadSeq(threadId, latest, fetchSummary: state.summary == null),
      );
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (current()) {
        state = state.copyWith(
          isLoadingInitial: false,
          errorMessage:
              err is RpcRemoteException && err.code == ErrorCode.threadBusy
              ? '主机正忙，请稍后重试。'
              : describeError(err),
        );
      }
    }
  }

  void _putAttachmentCache(AttachmentId id, CachedAttachmentEntry entry) {
    _attachmentLru.remove(id);
    _attachmentLru[id] = entry;
    while (_attachmentLru.length > maxCachedAttachments) {
      _attachmentLru.remove(_attachmentLru.keys.first);
    }
    if (!_disposed) {
      state = state.copyWith(
        attachmentCache: Map<AttachmentId, CachedAttachmentEntry>.unmodifiable(
          _attachmentLru,
        ),
      );
    }
  }

  /// Seeds freshly uploaded attachment bytes into the LRU cache so user bubbles
  /// render immediately without an extra round-trip.
  void seedAttachmentBytes(AttachmentId attachmentId, Uint8List bytes) {
    _putAttachmentCache(
      attachmentId,
      CachedAttachmentEntry(status: AttachmentLoadStatus.loaded, bytes: bytes),
    );
  }

  /// Lazily reads an image attachment via `attachment.read` into the LRU cache.
  Future<void> loadAttachment(
    AttachmentId attachmentId, {
    bool forceRetry = false,
  }) async {
    final existing = _attachmentLru[attachmentId];
    if (!forceRetry &&
        existing != null &&
        (existing.status == AttachmentLoadStatus.loaded ||
            existing.status == AttachmentLoadStatus.loading)) {
      if (existing.status == AttachmentLoadStatus.loaded) {
        // Touch for LRU recency without forcing a full rebuild.
        _attachmentLru.remove(attachmentId);
        _attachmentLru[attachmentId] = existing;
      }
      return;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final threadId = state.threadId;
    if (rpc == null) {
      _putAttachmentCache(
        attachmentId,
        const CachedAttachmentEntry(
          status: AttachmentLoadStatus.error,
          errorMessage: '主机未连接',
        ),
      );
      return;
    }

    final hostId = ref.read(connectionProvider).activeHostId;
    _putAttachmentCache(
      attachmentId,
      const CachedAttachmentEntry(status: AttachmentLoadStatus.loading),
    );
    try {
      final result = await rpc.attachmentRead(
        AttachmentReadParams(attachmentId: attachmentId, threadId: threadId),
      );
      if (_disposed ||
          (hostId != null &&
              ref.read(connectionProvider).activeHostId != hostId)) {
        return;
      }
      final bytes = Uint8List.fromList(base64Decode(result.dataBase64));
      _putAttachmentCache(
        attachmentId,
        CachedAttachmentEntry(
          status: AttachmentLoadStatus.loaded,
          bytes: bytes,
        ),
      );
    } catch (err) {
      if (hostId != null) {
        await _handleRpcFailure(err, requestHostId: hostId);
      }
      if (!_disposed &&
          (hostId == null ||
              ref.read(connectionProvider).activeHostId == hostId)) {
        _putAttachmentCache(
          attachmentId,
          CachedAttachmentEntry(
            status: AttachmentLoadStatus.error,
            errorMessage: describeError(err),
          ),
        );
      }
    }
  }

  /// Uploads an image attachment scoped to the current thread via
  /// `attachment.upload`, validating the 5 MiB Mobile size cap first.
  Future<ImageAttachmentRef> uploadAttachment({
    required Uint8List bytes,
    required String fileName,
    String? mimeType,
  }) async {
    final sizeError = validateMobileImageSize(bytes.length);
    if (sizeError != null) {
      throw FormatException(sizeError);
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final generation = _openGeneration;
    final threadId = state.threadId;
    if (rpc == null || threadId == null) {
      throw StateError('当前未连接到主机，无法上传图片。');
    }
    final result = await rpc.attachmentUpload(
      AttachmentUploadParams(
        dataBase64: base64Encode(bytes),
        fileName: fileName,
        mimeType: mimeType,
        threadId: threadId,
      ),
    );
    if (_disposed ||
        generation != _openGeneration ||
        state.threadId != threadId ||
        !identical(ref.read(connectionProvider.notifier).rpcClient, rpc)) {
      throw const RpcClientException(
        RpcClientErrorCode.cancelled,
        '会话已切换，请重新上传。',
      );
    }
    seedAttachmentBytes(result.attachment.id, bytes);
    return result.attachment;
  }

  /// Starts a new Agent run via `run.start` with an idempotent UUID `commandId`.
  Future<RunStartResult?> sendMessage(
    String text, {
    String? instanceId,
    String? modelId,
    String? effort,
    PermissionMode? permissionMode,
    bool? planMode,
    List<KbTurnRef> kbRefs = const [],
    List<AttachmentId> attachmentIds = const <AttachmentId>[],
  }) async {
    final threadId = state.threadId;
    final trimmed = text.trim();
    if (threadId == null ||
        (trimmed.isEmpty && attachmentIds.isEmpty && kbRefs.isEmpty) ||
        state.isSending) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId = ref.read(connectionProvider).activeHostId;
    if (rpc == null) {
      state = state.copyWith(errorMessage: '当前未连接到主机，无法发送消息。');
      return null;
    }

    final generation = _openGeneration;
    state = state.copyWith(isSending: true, clearErrorMessage: true);
    try {
      final commandId = ref.read(uuidGeneratorProvider)();
      final result = await rpc.runStart(
        RunStartParams(
          kbRefs: kbRefs,
          attachmentIds: attachmentIds,
          commandId: commandId,
          threadId: threadId,
          text: trimmed,
          instanceId: instanceId,
          modelId: modelId,
          effort: normalizeEffortValue(effort),
          permissionMode: permissionMode,
          planMode: planMode,
        ),
      );
      if (_disposed ||
          generation != _openGeneration ||
          state.threadId != threadId) {
        return result;
      }

      // An acknowledged follow-up can be queued behind the turn being
      // displayed. It takes over only when its own run-started event arrives.
      if ((result.status == RunStatus.queued && state.activeRun != null) ||
          _hasTerminalEventForRun(state.events, result.runId)) {
        state = state.copyWith(isSending: false);
        return result;
      }

      final nowIso = ref.read(clockProvider)().toUtc().toIso8601String();
      final existingActiveRun = state.activeRun;
      final nextActiveRun =
          (existingActiveRun != null && existingActiveRun.id == result.runId)
          ? existingActiveRun
          : RunSummary(
              id: result.runId,
              threadId: threadId,
              status: result.status,
              startedAt: nowIso,
            );
      final existingStreaming = state.streaming;
      final nextStreaming =
          (existingStreaming != null && existingStreaming.runId == result.runId)
          ? existingStreaming
          : StreamingRunBuffer(runId: result.runId);

      state = state.copyWith(
        isSending: false,
        activeRun: nextActiveRun,
        streaming: nextStreaming,
      );
      return result;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (!_disposed &&
          generation == _openGeneration &&
          state.threadId == threadId) {
        state = state.copyWith(
          isSending: false,
          errorMessage: describeError(err),
        );
      }
      return null;
    }
  }

  /// Interrupts the currently active run via `run.interrupt`.
  Future<RunInterruptResult?> interruptRun() async {
    final threadId = state.threadId;
    if (threadId == null || state.isInterrupting) {
      return null;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId = ref.read(connectionProvider).activeHostId;
    if (rpc == null) {
      return null;
    }

    final generation = _openGeneration;
    final target = state.activeRun?.id ?? state.summary?.lastRunId;
    // An omitted id means "stop the entire thread", including queued work.
    if (target == null) {
      state = state.copyWith(errorMessage: '当前任务信息尚未同步，请稍后重试。');
      return null;
    }
    state = state.copyWith(isInterrupting: true, clearErrorMessage: true);
    try {
      final result = await rpc.runInterrupt(
        RunInterruptParams(threadId: threadId, runId: target),
      );
      if (!_disposed &&
          generation == _openGeneration &&
          state.threadId == threadId) {
        state = state.copyWith(
          isInterrupting: false,
          clearActiveRun: !result.interrupted && state.activeRun?.id == target,
          clearStreaming:
              !result.interrupted && state.streaming?.runId == target,
        );
      }
      return result;
    } catch (err) {
      await _handleRpcFailure(err, requestHostId: requestHostId);
      if (!_disposed &&
          generation == _openGeneration &&
          state.threadId == threadId) {
        state = state.copyWith(
          isInterrupting: false,
          errorMessage: describeError(err),
        );
      }
      return null;
    }
  }

  /// Unsubscribes and clears the currently opened thread state.
  Future<void> closeThread() async {
    final openId = state.threadId;
    _openGeneration += 1;
    _catchUpAfter = null;
    _readSyncToken?.cancel();
    _lastSyncedReadSeq = 0;
    if (openId != null) {
      _unsubscribeBestEffort(openId);
    }
    if (!_disposed) {
      state = const ThreadViewState();
    }
  }

  /// Closes the thread only if [threadId] is still the active opened thread.
  Future<void> closeThreadIfMatches(ThreadId threadId) async {
    if (_disposed || state.threadId != threadId) {
      return;
    }
    await closeThread();
  }

  void _handleNotification(HostNotification notification) {
    if (_disposed) {
      return;
    }
    final currentThreadId = state.threadId;
    if (currentThreadId == null) {
      return;
    }

    switch (notification) {
      case ThreadChangedNotification(:final params):
        if (params.thread.id == currentThreadId) {
          _summaryRevision++;
          state = state.copyWith(summary: params.thread);
        }
      case ThreadEventNotification(:final params):
        final event = params.event;
        if (event.threadId != currentThreadId) {
          return;
        }
        _applyThreadEvent(event);
      case ThreadDeltaNotification(:final params):
        if (params.threadId != currentThreadId) {
          return;
        }
        _applyThreadDelta(params);
      case CapabilitiesChangedNotification() ||
          ProjectChangedNotification() ||
          RequestPendingNotification() ||
          RequestResolvedNotification() ||
          TerminalOutputHostNotification() ||
          TerminalExitHostNotification() ||
          UnknownHostNotification():
        break;
    }
  }

  void _applyThreadEvent(ThreadEvent event) {
    final events = state.events;
    final appending = events.isEmpty || events.last.seq < event.seq;
    if (!appending && events.contains(event)) {
      // Subscriptions can overlap live delivery. Don't replay state transitions.
      return;
    }
    final merged = appending
        ? List<ThreadEvent>.unmodifiable(events.followedBy([event]))
        : _mergeSortedEvents(events, [event]);
    final nextLatest = max(state.latestSeq, event.seq);

    final nextActiveRun = _advanceRun(state.activeRun, event);
    StreamingRunBuffer? nextStreaming = state.streaming;
    var clearStreaming = false;

    final payload = event.payload;
    switch (payload) {
      case ThreadEventPayloadRunQueued() || ThreadEventPayloadRunStarted():
        if (event.runId != null &&
            nextActiveRun?.id == event.runId &&
            nextStreaming?.runId != event.runId) {
          nextStreaming = StreamingRunBuffer(runId: event.runId!);
        }
      case ThreadEventPayloadMessageAssistant(:final parentToolUseId):
        if (nextStreaming != null &&
            (parentToolUseId == null || parentToolUseId.isEmpty) &&
            (event.runId == null || nextStreaming.runId == event.runId)) {
          nextStreaming = nextStreaming.copyWith(text: '');
        }
      case ThreadEventPayloadReasoning(:final parentToolUseId):
        if (nextStreaming != null &&
            (parentToolUseId == null || parentToolUseId.isEmpty) &&
            (event.runId == null || nextStreaming.runId == event.runId)) {
          nextStreaming = nextStreaming.copyWith(reasoning: '');
        }
      case ThreadEventPayloadToolCompleted(:final toolId):
        if (nextStreaming != null &&
            (event.runId == null || nextStreaming.runId == event.runId) &&
            nextStreaming.toolOutputs.containsKey(toolId)) {
          final updatedTools = Map<String, String>.of(nextStreaming.toolOutputs)
            ..remove(toolId);
          nextStreaming = nextStreaming.copyWith(
            toolOutputs: Map<String, String>.unmodifiable(updatedTools),
          );
        }
      case ThreadEventPayloadRunCompleted() ||
          ThreadEventPayloadRunFailed() ||
          ThreadEventPayloadRunInterrupted():
        clearStreaming =
            event.runId == null || nextStreaming?.runId == event.runId;
      case ThreadEventPayloadApprovalRequested() ||
          ThreadEventPayloadQuestionRequested() ||
          ThreadEventPayloadApprovalResolved() ||
          ThreadEventPayloadQuestionAnswered() ||
          ThreadEventPayloadMessageUser() ||
          ThreadEventPayloadToolStarted() ||
          ThreadEventPayloadSubagentStarted() ||
          ThreadEventPayloadSubagentCompleted() ||
          ThreadEventPayloadPlanUpdated() ||
          ThreadEventPayloadCheckpointCreated() ||
          ThreadEventPayloadNotice() ||
          ThreadEventPayloadUnknown():
        break;
    }

    state = state.copyWith(
      events: merged,
      latestSeq: nextLatest,
      activeRun: nextActiveRun,
      clearActiveRun: nextActiveRun == null,
      streaming: clearStreaming ? null : nextStreaming,
      clearStreaming: clearStreaming,
    );

    if (state.isSubscribed &&
        _catchUpAfter == null &&
        nextLatest > _lastSyncedReadSeq) {
      unawaited(_syncReadSeq(event.threadId, nextLatest));
    }
  }

  void _applyThreadDelta(ThreadDeltaParams params) {
    // A delayed notification can follow completion, even after the next run
    // starts. Check history only when entering a different run.
    if (state.activeRun?.id != params.runId &&
        _hasTerminalEventForRun(state.events, params.runId)) {
      return;
    }
    final current = state.streaming;
    final StreamingRunBuffer base =
        (current != null && current.runId == params.runId)
        ? current
        : StreamingRunBuffer(runId: params.runId);

    final streamKey = switch (params.kind) {
      DeltaKind.text => 'text',
      DeltaKind.reasoning => 'reasoning',
      DeltaKind.tool => 'tool:${params.toolId ?? '_tool'}',
      DeltaKind.unknown => 'unknown',
    };
    final previousRevision = base.lastRevisions[streamKey] ?? 0;
    if (params.revision > 0 && params.revision <= previousRevision) {
      return;
    }

    final nextRevisions = Map<String, int>.of(base.lastRevisions)
      ..[streamKey] = max(params.revision, previousRevision);

    final StreamingRunBuffer updated;
    switch (params.kind) {
      case DeltaKind.text:
        updated = base.copyWith(
          text: '${base.text}${params.delta}',
          lastRevisions: Map<String, int>.unmodifiable(nextRevisions),
        );
      case DeltaKind.reasoning:
        updated = base.copyWith(
          reasoning: '${base.reasoning}${params.delta}',
          lastRevisions: Map<String, int>.unmodifiable(nextRevisions),
        );
      case DeltaKind.tool:
        final key = params.toolId ?? '_tool';
        final nextTools = Map<String, String>.of(base.toolOutputs);
        nextTools[key] = '${nextTools[key] ?? ''}${params.delta}';
        updated = base.copyWith(
          toolOutputs: Map<String, String>.unmodifiable(nextTools),
          lastRevisions: Map<String, int>.unmodifiable(nextRevisions),
        );
      case DeltaKind.unknown:
        updated = base.copyWith(
          lastRevisions: Map<String, int>.unmodifiable(nextRevisions),
        );
    }

    final activeRun =
        state.activeRun ??
        RunSummary(
          id: params.runId,
          threadId: params.threadId,
          status: RunStatus.running,
          startedAt: ref.read(clockProvider)().toUtc().toIso8601String(),
        );

    state = state.copyWith(activeRun: activeRun, streaming: updated);
  }

  Future<void> _syncReadSeq(
    ThreadId threadId,
    int seq, {
    bool fetchSummary = false,
  }) async {
    final readSeq = seq > _lastSyncedReadSeq ? seq : null;
    if (readSeq == null && !fetchSummary) {
      return;
    }
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    final requestHostId = ref.read(connectionProvider).activeHostId;
    final generation = _openGeneration;
    final summaryRevision = _summaryRevision;
    if (rpc == null) {
      return;
    }
    _readSyncToken?.cancel();
    final token = RpcCancelToken();
    _readSyncToken = token;
    try {
      final result = await rpc.threadUpdate(
        ThreadUpdateParams(threadId: threadId, readSeq: readSeq),
        cancelToken: token,
      );
      if (!_disposed &&
          ref.read(connectionProvider).activeHostId == requestHostId &&
          state.threadId == threadId &&
          generation == _openGeneration &&
          identical(_readSyncToken, token)) {
        // Only acknowledge the cursor after the host accepted the update. A cancelled
        // or failed write must remain eligible for retry on the next synchronization.
        _lastSyncedReadSeq = max(_lastSyncedReadSeq, result.thread.readSeq);
        if (_summaryRevision != summaryRevision) return;
        ref.read(sidebarProvider.notifier).upsertThreadLocal(result.thread);
        _summaryRevision++;
        state = state.copyWith(summary: result.thread);
      }
    } catch (_) {
      // Best-effort read cursor sync.
    } finally {
      if (identical(_readSyncToken, token)) {
        _readSyncToken = null;
      }
    }
  }

  void _unsubscribeBestEffort(ThreadId threadId) {
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    if (rpc == null || rpc.isClosed) {
      return;
    }
    unawaited(
      rpc
          .threadUnsubscribe(ThreadUnsubscribeParams(threadId: threadId))
          .catchError(
            (Object _) => const ThreadUnsubscribeResult(unsubscribed: false),
          ),
    );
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

/// Shared by live delivery and subscription replay. Never touch the stream
/// buffer here: it may already contain text newer than the snapshot.
RunSummary? _advanceRun(RunSummary? active, ThreadEvent event) {
  final id = event.runId;
  final payload = event.payload;
  if (id != null &&
      (payload is ThreadEventPayloadRunStarted ||
          (payload is ThreadEventPayloadRunQueued && active == null))) {
    return RunSummary(
      id: id,
      threadId: event.threadId,
      status: payload is ThreadEventPayloadRunStarted
          ? RunStatus.running
          : RunStatus.queued,
      startedAt: event.createdAt,
    );
  }
  if (active == null || (id != null && active.id != id)) return active;
  final status = switch (payload) {
    ThreadEventPayloadRunCompleted() ||
    ThreadEventPayloadRunFailed() ||
    ThreadEventPayloadRunInterrupted() => null,
    ThreadEventPayloadApprovalRequested() => RunStatus.waitingApproval,
    ThreadEventPayloadQuestionRequested() => RunStatus.waitingInput,
    ThreadEventPayloadApprovalResolved() || ThreadEventPayloadQuestionAnswered()
        when active.status == RunStatus.waitingApproval ||
            active.status == RunStatus.waitingInput =>
      RunStatus.running,
    _ => active.status,
  };
  if (status == null) return null;
  if (status == active.status) return active;
  return RunSummary(
    id: active.id,
    threadId: active.threadId,
    status: status,
    startedAt: active.startedAt,
    checkpointId: active.checkpointId,
  );
}

bool _hasTerminalEventForRun(List<ThreadEvent> events, RunId runId) {
  for (final event in events.reversed) {
    if (event.runId != runId) {
      continue;
    }
    if (event.payload is ThreadEventPayloadRunCompleted ||
        event.payload is ThreadEventPayloadRunFailed ||
        event.payload is ThreadEventPayloadRunInterrupted) {
      return true;
    }
  }
  return false;
}

List<ThreadEvent> _mergeSortedEvents(List<ThreadEvent> a, List<ThreadEvent> b) {
  final bySeq = <int, ThreadEvent>{};
  for (final event in a) {
    bySeq[event.seq] = event;
  }
  for (final event in b) {
    bySeq[event.seq] = event;
  }
  final merged = bySeq.values.toList(growable: false)
    ..sort((x, y) => x.seq.compareTo(y.seq));
  return List<ThreadEvent>.unmodifiable(merged);
}

/// Global Riverpod provider for the active opened Thread view and live stream.
final NotifierProvider<ThreadNotifier, ThreadViewState> threadProvider =
    NotifierProvider<ThreadNotifier, ThreadViewState>(ThreadNotifier.new);
