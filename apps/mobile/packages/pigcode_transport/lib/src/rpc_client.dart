import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

/// Abstract message-oriented full-duplex transport carrying UTF-8 JSON-RPC 2.0 envelopes.
///
/// Implemented by `SecureLink` in production and trivially fakeable (`FakeRpcTransport`)
/// in Flutter widget and state unit tests.
abstract interface class RpcTransport {
  /// Stream of complete UTF-8 JSON-encoded messages received from the remote peer.
  Stream<Uint8List> get incomingMessages;

  /// Sends one complete UTF-8 JSON-encoded message to the remote peer.
  Future<void> sendMessage(Uint8List payload);

  /// Whether the underlying transport is closed.
  bool get isClosed;

  /// Closes the underlying transport cleanly.
  Future<void> close();
}

/// Error categories raised locally by [PigcodeRpcClient].
enum RpcClientErrorCode {
  timeout,
  cancelled,
  disconnected,
  closed,
  transportError,
  protocolError,
}

/// Exception thrown for local RPC transport, timeout, cancellation, or decode failures.
final class RpcClientException implements Exception {
  const RpcClientException(this.code, this.message, {this.method, this.cause});

  final RpcClientErrorCode code;
  final String message;
  final String? method;
  final Object? cause;

  @override
  String toString() =>
      'RpcClientException(${code.name}${method != null ? ' [$method]' : ''}: $message)';
}

/// Exception thrown when the Host returns a structured JSON-RPC 2.0 [RpcFailure].
final class RpcRemoteException implements Exception {
  const RpcRemoteException({required this.method, required this.error});

  final String method;
  final RpcError error;

  ErrorCode get code => error.code;
  String get message => error.message;
  bool get retryable => error.retryable;
  Object? get details => error.details;

  @override
  String toString() =>
      'RpcRemoteException([$method] ${error.code.wireValue}: ${error.message})';
}

/// Cooperative cancellation token for in-flight [PigcodeRpcClient] calls.
final class RpcCancelToken {
  final Completer<String?> _completer = Completer<String?>();
  bool _cancelled = false;
  String? _reason;

  /// Whether [cancel] has been triggered.
  bool get isCancelled => _cancelled;

  /// Optional human-readable cancellation reason.
  String? get reason => _reason;

  /// Future completing with [reason] when [cancel] is invoked.
  Future<String?> get whenCancelled => _completer.future;

  /// Marks this token cancelled and wakes any waiting callers immediately.
  void cancel([String? reason]) {
    if (_cancelled) {
      return;
    }
    _cancelled = true;
    _reason = reason;
    if (!_completer.isCompleted) {
      _completer.complete(reason);
    }
  }
}

/// Typed representation of real-time server-to-client JSON-RPC 2.0 notifications.
sealed class HostNotification {
  const HostNotification();

  String get method;

  /// Parses an [RpcNotification] into a strongly typed [HostNotification].
  factory HostNotification.fromRpcNotification(RpcNotification notification) {
    final params = notification.params;
    Map<String, Object?> requireMap() {
      if (params is Map<String, Object?>) {
        return params;
      }
      throw FormatException(
        'Notification "${notification.method}" params must be a JSON object.',
      );
    }

    return switch (notification.method) {
      RpcNotifications.capabilitiesChanged => CapabilitiesChangedNotification(
        CapabilitiesChangedParams.fromJson(requireMap()),
      ),
      RpcNotifications.projectChanged => ProjectChangedNotification(
        ProjectChangedParams.fromJson(requireMap()),
      ),
      RpcNotifications.threadChanged => ThreadChangedNotification(
        ThreadChangedParams.fromJson(requireMap()),
      ),
      RpcNotifications.threadEvent => ThreadEventNotification(
        ThreadEventParams.fromJson(requireMap()),
      ),
      RpcNotifications.threadDelta => ThreadDeltaNotification(
        ThreadDeltaParams.fromJson(requireMap()),
      ),
      RpcNotifications.requestPending => RequestPendingNotification(
        RequestPendingParams.fromJson(requireMap()),
      ),
      RpcNotifications.requestResolved => RequestResolvedNotification(
        RequestResolvedParams.fromJson(requireMap()),
      ),
      RpcNotifications.terminalOutput => TerminalOutputHostNotification(
        TerminalOutputNotification.fromJson(requireMap()),
      ),
      RpcNotifications.terminalExit => TerminalExitHostNotification(
        TerminalExitNotification.fromJson(requireMap()),
      ),
      _ => UnknownHostNotification(method: notification.method, params: params),
    };
  }
}

final class CapabilitiesChangedNotification extends HostNotification {
  const CapabilitiesChangedNotification(this.params);

  final CapabilitiesChangedParams params;

  @override
  String get method => RpcNotifications.capabilitiesChanged;
}

final class ProjectChangedNotification extends HostNotification {
  const ProjectChangedNotification(this.params);

  final ProjectChangedParams params;

  @override
  String get method => RpcNotifications.projectChanged;
}

final class ThreadChangedNotification extends HostNotification {
  const ThreadChangedNotification(this.params);

  final ThreadChangedParams params;

  @override
  String get method => RpcNotifications.threadChanged;
}

final class ThreadEventNotification extends HostNotification {
  const ThreadEventNotification(this.params);

  final ThreadEventParams params;

  @override
  String get method => RpcNotifications.threadEvent;
}

final class ThreadDeltaNotification extends HostNotification {
  const ThreadDeltaNotification(this.params);

  final ThreadDeltaParams params;

  @override
  String get method => RpcNotifications.threadDelta;
}

final class RequestPendingNotification extends HostNotification {
  const RequestPendingNotification(this.params);

  final RequestPendingParams params;

  @override
  String get method => RpcNotifications.requestPending;
}

final class RequestResolvedNotification extends HostNotification {
  const RequestResolvedNotification(this.params);

  final RequestResolvedParams params;

  @override
  String get method => RpcNotifications.requestResolved;
}

final class TerminalOutputHostNotification extends HostNotification {
  const TerminalOutputHostNotification(this.params);

  final TerminalOutputNotification params;

  @override
  String get method => RpcNotifications.terminalOutput;
}

final class TerminalExitHostNotification extends HostNotification {
  const TerminalExitHostNotification(this.params);

  final TerminalExitNotification params;

  @override
  String get method => RpcNotifications.terminalExit;
}

/// Forward-compatible wrapper for unrecognized future Host notification methods.
final class UnknownHostNotification extends HostNotification {
  const UnknownHostNotification({required this.method, this.params});

  @override
  final String method;
  final Object? params;
}

final class _PendingRequest {
  _PendingRequest({
    required this.method,
    required this.completer,
    required this.timer,
  });

  final String method;
  final Completer<Object?> completer;
  final Timer timer;
}

/// Asynchronous full-duplex JSON-RPC 2.0 client over an [RpcTransport].
///
/// Supports unbounded concurrent requests, independent per-request timeouts,
/// cooperative cancellation, immediate fail-fast wake-up on disconnect, and
/// typed streaming notification dispatch without any legacy frame-count cap.
final class PigcodeRpcClient {
  PigcodeRpcClient({
    required this._transport,
    this.defaultTimeout = const Duration(seconds: 30),
    this.idPrefix = 'rpc',
  }) {
    _subscription = _transport.incomingMessages.listen(
      _onIncomingBytes,
      onError: _onTransportError,
      onDone: _onTransportDone,
    );
  }

  final RpcTransport _transport;

  /// Default timeout applied to calls that do not specify an explicit timeout.
  final Duration defaultTimeout;

  /// Prefix used when generating monotonic JSON-RPC request IDs.
  final String idPrefix;

  final Map<String, _PendingRequest> _pending = <String, _PendingRequest>{};
  final StreamController<RpcNotification> _notificationsController =
      StreamController<RpcNotification>.broadcast();
  final StreamController<HostNotification> _eventsController =
      StreamController<HostNotification>.broadcast();
  final StreamController<Object> _protocolErrorsController =
      StreamController<Object>.broadcast();
  final Completer<void> _closedCompleter = Completer<void>();

  late final StreamSubscription<Uint8List> _subscription;
  int _nextId = 0;
  bool _closed = false;

  /// Raw JSON-RPC 2.0 server-to-client notifications stream.
  Stream<RpcNotification> get notifications => _notificationsController.stream;

  /// Strongly typed M1 Host notifications stream (`project.changed`, `thread.delta`, etc.).
  Stream<HostNotification> get events => _eventsController.stream;

  /// Stream of non-fatal incoming frame decode errors.
  Stream<Object> get protocolErrors => _protocolErrorsController.stream;

  /// Number of currently in-flight RPC requests awaiting responses.
  int get pendingCount => _pending.length;

  /// Whether this RPC client has been closed or disconnected.
  bool get isClosed => _closed;

  /// Completes once the RPC client disconnects or is closed.
  Future<void> get done => _closedCompleter.future;

  /// Sends a JSON-RPC 2.0 request and resolves with the raw `result` value.
  Future<Object?> call(
    String method, {
    Object? params,
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    if (_closed || _transport.isClosed) {
      return Future<Object?>.error(
        RpcClientException(
          _closed ? RpcClientErrorCode.closed : RpcClientErrorCode.disconnected,
          'Cannot invoke "$method": RPC transport is closed.',
          method: method,
        ),
      );
    }
    if (cancelToken != null && cancelToken.isCancelled) {
      return Future<Object?>.error(
        RpcClientException(
          RpcClientErrorCode.cancelled,
          cancelToken.reason ??
              'RPC call "$method" was cancelled before sending.',
          method: method,
        ),
      );
    }

    final id = '$idPrefix-${++_nextId}';
    final Uint8List payload;
    try {
      final request = RpcRequest(id: id, method: method, params: params);
      payload = Uint8List.fromList(utf8.encode(jsonEncode(request.toJson())));
    } catch (err) {
      return Future<Object?>.error(
        RpcClientException(
          RpcClientErrorCode.protocolError,
          'Failed encoding RPC request "$method": $err',
          method: method,
          cause: err,
        ),
      );
    }

    final effectiveTimeout = timeout ?? defaultTimeout;
    final completer = Completer<Object?>();

    final timer = Timer(effectiveTimeout, () {
      final entry = _pending.remove(id);
      if (entry != null && !entry.completer.isCompleted) {
        entry.completer.completeError(
          RpcClientException(
            RpcClientErrorCode.timeout,
            'RPC call "$method" timed out after ${effectiveTimeout.inMilliseconds}ms.',
            method: method,
          ),
        );
      }
    });

    _pending[id] = _PendingRequest(
      method: method,
      completer: completer,
      timer: timer,
    );

    if (cancelToken != null) {
      unawaited(
        cancelToken.whenCancelled.then((reason) {
          final entry = _pending.remove(id);
          if (entry != null) {
            entry.timer.cancel();
            if (!entry.completer.isCompleted) {
              entry.completer.completeError(
                RpcClientException(
                  RpcClientErrorCode.cancelled,
                  reason ?? 'RPC call "$method" was cancelled.',
                  method: method,
                ),
              );
            }
          }
        }),
      );
    }

    void failSend(Object err, [StackTrace? _]) {
      final entry = _pending.remove(id);
      if (entry != null) {
        entry.timer.cancel();
        if (!entry.completer.isCompleted) {
          entry.completer.completeError(
            RpcClientException(
              RpcClientErrorCode.transportError,
              'Failed sending RPC request "$method": $err',
              method: method,
              cause: err,
            ),
          );
        }
      }
    }

    // Dispatch send without awaiting before returning `completer.future`, so any
    // concurrent cancellation, timeout, or disconnect while `sendMessage` is pending
    // cannot produce an unhandled async zone error.
    try {
      unawaited(
        _transport.sendMessage(payload).then<void>((_) {}, onError: failSend),
      );
    } catch (err) {
      failSend(err);
    }

    return completer.future;
  }

  /// Sends a JSON-RPC 2.0 request and parses the returned JSON object via [fromJson].
  Future<T> callTyped<T>(
    String method, {
    Object? params,
    required T Function(Map<String, Object?> json) fromJson,
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) async {
    final result = await call(
      method,
      params: params,
      timeout: timeout,
      cancelToken: cancelToken,
    );
    if (result is! Map<String, Object?>) {
      throw RpcClientException(
        RpcClientErrorCode.protocolError,
        'Expected JSON object result for "$method", got ${result.runtimeType}.',
        method: method,
      );
    }
    try {
      return fromJson(result);
    } catch (err) {
      throw RpcClientException(
        RpcClientErrorCode.protocolError,
        'Failed parsing "$method" result: $err',
        method: method,
        cause: err,
      );
    }
  }

  // ---------------------------------------------------------------------------
  // Typed M1 Mobile RPC convenience API (matches RpcMethods.mobileAllowed)
  // ---------------------------------------------------------------------------

  Future<HostStatusResult> hostStatus({
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.hostStatus,
      fromJson: HostStatusResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<RelayAcknowledgeResult> relayAcknowledge(
    RelayAcknowledgeParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.relayAcknowledge,
      params: params.toJson(),
      fromJson: RelayAcknowledgeResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<ProjectListResult> projectList({
    ProjectListParams params = const ProjectListParams(),
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.projectList,
      params: params.toJson(),
      fromJson: ProjectListResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<ThreadListResult> threadList({
    ThreadListParams params = const ThreadListParams(),
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.threadList,
      params: params.toJson(),
      fromJson: ThreadListResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<ThreadDraftOptionsResult> threadDraftOptions({
    ThreadDraftOptionsParams? params,
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.threadDraftOptions,
      params: params?.toJson(),
      fromJson: ThreadDraftOptionsResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  // Unknown fields are ignored by older hosts. Probe this connection before
  // sending any explicit choice rather than falling back to name-based lookup.
  static final _kbToken = RegExp(
    r'(^|[^\w.])@(kb|note|folder|tag|type):',
    caseSensitive: false,
  );

  Future<void> _checkKbSupport(
    Duration? timeout,
    RpcCancelToken? cancelToken,
  ) async {
    final result = await callTyped(
      RpcMethods.kbList,
      params: const KbListParams().toJson(),
      fromJson: KbListResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
    if (!result.supportsTurnRefs) {
      throw const RpcClientException(
        RpcClientErrorCode.protocolError,
        '当前主机无法核对知识库引用，请升级主机或移除引用后发送。',
      );
    }
  }

  Future<ThreadCreateResult> threadCreate(
    ThreadCreateParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) async {
    if (params.kbRefs.isNotEmpty || _kbToken.hasMatch(params.text)) {
      await _checkKbSupport(timeout, cancelToken);
    }
    return callTyped(
      RpcMethods.threadCreate,
      params: params.toJson(),
      fromJson: ThreadCreateResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<ThreadUpdateResult> threadUpdate(
    ThreadUpdateParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.threadUpdate,
      params: params.toJson(),
      fromJson: ThreadUpdateResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<ThreadSubscribeResult> threadSubscribe(
    ThreadSubscribeParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.threadSubscribe,
      params: params.toJson(),
      fromJson: ThreadSubscribeResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<ThreadUnsubscribeResult> threadUnsubscribe(
    ThreadUnsubscribeParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.threadUnsubscribe,
      params: params.toJson(),
      fromJson: ThreadUnsubscribeResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<ThreadEventsResult> threadEvents(
    ThreadEventsParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.threadEvents,
      params: params.toJson(),
      fromJson: ThreadEventsResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<RunStartResult> runStart(
    RunStartParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) async {
    if (params.kbRefs.isNotEmpty || _kbToken.hasMatch(params.text)) {
      await _checkKbSupport(timeout, cancelToken);
    }
    return callTyped(
      RpcMethods.runStart,
      params: params.toJson(),
      fromJson: RunStartResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<RunInterruptResult> runInterrupt(
    RunInterruptParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.runInterrupt,
      params: params.toJson(),
      fromJson: RunInterruptResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<CommandReceiptResult> commandReceipt(
    CommandReceiptParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.commandReceipt,
      params: params.toJson(),
      fromJson: CommandReceiptResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<RequestDetailsResult> requestDetails(
    RequestDetailsParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.requestDetails,
      params: params.toJson(),
      fromJson: RequestDetailsResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<RunRespondApprovalResult> runRespondApproval(
    RunRespondApprovalParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.runRespondApproval,
      params: params.toJson(),
      fromJson: RunRespondApprovalResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<RunAnswerQuestionResult> runAnswerQuestion(
    RunAnswerQuestionParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.runAnswerQuestion,
      params: params.toJson(),
      fromJson: RunAnswerQuestionResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<AttachmentUploadResult> attachmentUpload(
    AttachmentUploadParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.attachmentUpload,
      params: params.toJson(),
      fromJson: AttachmentUploadResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<AttachmentReadResult> attachmentRead(
    AttachmentReadParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.attachmentRead,
      params: params.toJson(),
      fromJson: AttachmentReadResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<PushRegisterResult> pushRegister(
    PushRegisterParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.pushRegister,
      params: params.toJson(),
      fromJson: PushRegisterResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<PushUnregisterResult> pushUnregister({
    PushUnregisterParams params = const PushUnregisterParams(),
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.pushUnregister,
      params: params.toJson(),
      fromJson: PushUnregisterResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<TerminalOpenResult> terminalOpen(
    TerminalOpenParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.terminalOpen,
      params: params.toJson(),
      fromJson: TerminalOpenResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<TerminalWriteResult> terminalWrite(
    TerminalWriteParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.terminalWrite,
      params: params.toJson(),
      fromJson: TerminalWriteResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<TerminalResizeResult> terminalResize(
    TerminalResizeParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.terminalResize,
      params: params.toJson(),
      fromJson: TerminalResizeResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  Future<TerminalCloseResult> terminalClose(
    TerminalCloseParams params, {
    Duration? timeout,
    RpcCancelToken? cancelToken,
  }) {
    return callTyped(
      RpcMethods.terminalClose,
      params: params.toJson(),
      fromJson: TerminalCloseResult.fromJson,
      timeout: timeout,
      cancelToken: cancelToken,
    );
  }

  /// Closes the RPC client, failing all in-flight requests and optionally closing
  /// the underlying [RpcTransport].
  Future<void> close({bool closeTransport = true}) async {
    if (_closed) {
      return;
    }
    _terminate(RpcClientErrorCode.closed, 'RPC client was closed.');
    await _subscription.cancel();
    if (closeTransport) {
      await _transport.close();
    }
  }

  void _onIncomingBytes(Uint8List payload) {
    if (_closed) {
      return;
    }
    final RpcMessage message;
    try {
      final decoded = jsonDecode(utf8.decode(payload));
      if (decoded is! Map<String, Object?>) {
        throw const FormatException(
          'JSON-RPC 2.0 frame root must be an object.',
        );
      }
      message = RpcMessage.fromJson(decoded);
    } catch (err) {
      if (!_protocolErrorsController.isClosed) {
        _protocolErrorsController.add(
          RpcClientException(
            RpcClientErrorCode.protocolError,
            'Failed decoding incoming JSON-RPC 2.0 message: $err',
            cause: err,
          ),
        );
      }
      return;
    }

    switch (message) {
      case RpcSuccess(:final id, :final result):
        final pending = _pending.remove(id);
        if (pending != null) {
          pending.timer.cancel();
          if (!pending.completer.isCompleted) {
            pending.completer.complete(result);
          }
        }
      case RpcFailure(:final id, :final error):
        final pending = _pending.remove(id);
        if (pending != null) {
          pending.timer.cancel();
          if (!pending.completer.isCompleted) {
            pending.completer.completeError(
              RpcRemoteException(method: pending.method, error: error),
            );
          }
        }
      case RpcNotification():
        if (!_notificationsController.isClosed) {
          _notificationsController.add(message);
        }
        try {
          final typed = HostNotification.fromRpcNotification(message);
          if (!_eventsController.isClosed) {
            _eventsController.add(typed);
          }
        } catch (err) {
          if (!_protocolErrorsController.isClosed) {
            _protocolErrorsController.add(
              RpcClientException(
                RpcClientErrorCode.protocolError,
                'Failed parsing notification "${message.method}": $err',
                method: message.method,
                cause: err,
              ),
            );
          }
        }
      case RpcRequest():
        // Client does not serve reverse JSON-RPC requests in M1.
        break;
    }
  }

  void _onTransportError(Object error, StackTrace stackTrace) {
    _terminate(
      RpcClientErrorCode.disconnected,
      'RPC transport error: $error',
      cause: error,
    );
  }

  void _onTransportDone() {
    _terminate(RpcClientErrorCode.disconnected, 'RPC transport disconnected.');
  }

  void _terminate(RpcClientErrorCode code, String message, {Object? cause}) {
    if (_closed) {
      return;
    }
    _closed = true;
    final entries = _pending.values.toList();
    _pending.clear();
    for (final entry in entries) {
      entry.timer.cancel();
      if (!entry.completer.isCompleted) {
        entry.completer.completeError(
          RpcClientException(code, message, method: entry.method, cause: cause),
        );
      }
    }
    if (!_notificationsController.isClosed) {
      unawaited(_notificationsController.close());
    }
    if (!_eventsController.isClosed) {
      unawaited(_eventsController.close());
    }
    if (!_protocolErrorsController.isClosed) {
      unawaited(_protocolErrorsController.close());
    }
    if (!_closedCompleter.isCompleted) {
      _closedCompleter.complete();
    }
  }
}
