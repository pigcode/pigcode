import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math';
import 'dart:typed_data';

import 'package:cryptography/cryptography.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import 'noise.dart';

const String _webSocketGuid = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11';
final Sha1 _sha1 = Sha1();
final Random _wsRandom = Random.secure();

/// Error categories raised when validating or normalizing Relay/LAN URLs.
enum RelayUrlErrorCode {
  invalidUrl,
  insecureScheme,
  missingHost,
  userinfoForbidden,
  queryForbidden,
  fragmentForbidden,
  invalidPath,
}

/// Exception thrown when a Relay or LAN WebSocket URL fails security validation.
final class RelayUrlException implements Exception {
  const RelayUrlException(this.code, this.message);

  final RelayUrlErrorCode code;
  final String message;

  @override
  String toString() => 'RelayUrlException(${code.name}: $message)';
}

/// Error categories raised by [RelayClient] and raw WebSocket channel operations.
enum RelayErrorCode {
  connectionFailed,
  timeout,
  redirectForbidden,
  protocolError,
  controlFrameTooLarge,
  tokenRejected,
  incompatible,
  hostOffline,
  relayBusy,
  invalidRequest,
  closed,
}

/// Exception thrown on Relay v1 handshake, transport, or status-watching failures.
final class RelayException implements Exception {
  const RelayException(this.code, this.message, {this.status, this.cause});

  final RelayErrorCode code;
  final String message;
  final RelayResultStatus? status;
  final Object? cause;

  @override
  String toString() => 'RelayException(${code.name}: $message)';
}

/// Validates and normalizes a Relay v1 WebSocket URL:
/// - Enforces `wss://` (or `ws://` strictly on loopback when [allowInsecureLoopback] is `true`);
/// - Forbids userinfo, query parameters, and fragments;
/// - Auto-completes root URLs (`""` or `"/"`) to `/ws/v1/connect`.
Uri normalizeRelayUrl(String raw, {bool allowInsecureLoopback = false}) {
  final trimmed = raw.trim();
  if (trimmed.isEmpty) {
    throw const RelayUrlException(
      RelayUrlErrorCode.invalidUrl,
      'Relay URL must not be empty.',
    );
  }
  final Uri uri;
  try {
    uri = Uri.parse(trimmed);
  } on FormatException catch (err) {
    throw RelayUrlException(
      RelayUrlErrorCode.invalidUrl,
      'Invalid relay URL: ${err.message}',
    );
  }

  if (!uri.hasAuthority || uri.host.isEmpty) {
    throw const RelayUrlException(
      RelayUrlErrorCode.missingHost,
      'Relay URL must include a host.',
    );
  }

  final isLoopback = _isLoopbackHost(uri.host);
  final scheme = uri.scheme.toLowerCase();
  if (scheme == 'wss') {
    // Allowed unconditionally.
  } else if (scheme == 'ws' && allowInsecureLoopback && isLoopback) {
    // Allowed only for explicit local loopback tests.
  } else {
    throw const RelayUrlException(
      RelayUrlErrorCode.insecureScheme,
      'Relay URL must use wss:// (ws:// is permitted only for explicit loopback tests).',
    );
  }

  if (uri.userInfo.isNotEmpty) {
    throw const RelayUrlException(
      RelayUrlErrorCode.userinfoForbidden,
      'Relay URL must not contain userinfo.',
    );
  }
  if (uri.hasQuery || trimmed.contains('?')) {
    throw const RelayUrlException(
      RelayUrlErrorCode.queryForbidden,
      'Relay URL must not contain query parameters.',
    );
  }
  if (uri.hasFragment || trimmed.contains('#')) {
    throw const RelayUrlException(
      RelayUrlErrorCode.fragmentForbidden,
      'Relay URL must not contain a fragment.',
    );
  }

  final normalizedPath = (uri.path.isEmpty || uri.path == '/')
      ? RelayConstants.wsPath
      : uri.path;
  return Uri(
    scheme: scheme,
    host: uri.host,
    port: uri.hasPort ? uri.port : null,
    path: normalizedPath,
  );
}

/// Convenience wrapper returning the canonical normalized Relay URL string.
String normalizeRelayUrlString(
  String raw, {
  bool allowInsecureLoopback = false,
}) {
  return normalizeRelayUrl(
    raw,
    allowInsecureLoopback: allowInsecureLoopback,
  ).toString();
}

/// Validates a direct LAN WebSocket address (`ws://<host>:<port>/ws`).
Uri validateLanWebSocketUrl(String raw) {
  final trimmed = raw.trim();
  if (trimmed.isEmpty) {
    throw const RelayUrlException(
      RelayUrlErrorCode.invalidUrl,
      'LAN address must not be empty.',
    );
  }
  final Uri uri;
  try {
    uri = Uri.parse(trimmed);
  } on FormatException catch (err) {
    throw RelayUrlException(
      RelayUrlErrorCode.invalidUrl,
      'Invalid LAN address: ${err.message}',
    );
  }
  if (uri.scheme.toLowerCase() != 'ws') {
    throw const RelayUrlException(
      RelayUrlErrorCode.insecureScheme,
      'LAN address must use ws:// scheme.',
    );
  }
  if (!uri.hasAuthority || uri.host.isEmpty) {
    throw const RelayUrlException(
      RelayUrlErrorCode.missingHost,
      'LAN address must include a host.',
    );
  }
  if (uri.userInfo.isNotEmpty) {
    throw const RelayUrlException(
      RelayUrlErrorCode.userinfoForbidden,
      'LAN address must not contain userinfo.',
    );
  }
  if (uri.hasQuery || trimmed.contains('?')) {
    throw const RelayUrlException(
      RelayUrlErrorCode.queryForbidden,
      'LAN address must not contain query parameters.',
    );
  }
  if (uri.hasFragment || trimmed.contains('#')) {
    throw const RelayUrlException(
      RelayUrlErrorCode.fragmentForbidden,
      'LAN address must not contain a fragment.',
    );
  }
  if (uri.path != '/ws') {
    throw RelayUrlException(
      RelayUrlErrorCode.invalidPath,
      'LAN address path must be "/ws", got "${uri.path}".',
    );
  }
  return uri;
}

bool _isLoopbackHost(String host) {
  if (host.toLowerCase() == 'localhost') {
    return true;
  }
  final ip = InternetAddress.tryParse(host);
  return ip != null && ip.isLoopback;
}

/// Low-level binary ciphertext WebSocket channel shared by Relay Peer and LAN paths.
abstract interface class BinaryFrameChannel {
  /// Whether this channel connects over Relay or direct LAN.
  TransportChannel get channel;

  /// Stream of raw incoming Noise ciphertext frames (`1..=65_535 B`).
  Stream<Uint8List> get incoming;

  /// Sends one raw Noise ciphertext frame (`1..=65_535 B`).
  void send(Uint8List frame);

  /// Whether this channel has closed.
  bool get isClosed;

  /// Completes when the underlying WebSocket terminates.
  Future<void> get done;

  /// Closes the underlying WebSocket connection.
  Future<void> close([int? code, String? reason]);
}

/// Connects a RFC 6455 WebSocket while strictly forbidding automatic HTTP redirects
/// and disabling per-message compression on already-encrypted traffic.
Future<WebSocket> connectWebSocketNoRedirects(
  Uri uri, {
  Duration timeout = const Duration(seconds: 10),
  Duration? pingInterval,
  HttpClient? customClient,
}) async {
  final scheme = uri.scheme.toLowerCase();
  if (scheme != 'ws' && scheme != 'wss') {
    throw RelayException(
      RelayErrorCode.connectionFailed,
      'Unsupported WebSocket scheme "${uri.scheme}".',
    );
  }

  final httpUri = Uri(
    scheme: scheme == 'wss' ? 'https' : 'http',
    host: uri.host,
    port: uri.hasPort ? uri.port : null,
    path: uri.path.isEmpty ? '/' : uri.path,
  );

  final ownsClient = customClient == null;
  final client = customClient ?? HttpClient();
  if (ownsClient) {
    client.connectionTimeout = timeout;
  }

  final nonceBytes = Uint8List(16);
  for (var i = 0; i < nonceBytes.length; i++) {
    nonceBytes[i] = _wsRandom.nextInt(256);
  }
  final nonce = base64Encode(nonceBytes);

  try {
    final request = await client.openUrl('GET', httpUri).timeout(timeout);
    request.followRedirects = false;
    request.headers
      ..set(HttpHeaders.connectionHeader, 'Upgrade')
      ..set(HttpHeaders.upgradeHeader, 'websocket')
      ..set('Sec-WebSocket-Key', nonce)
      ..set('Cache-Control', 'no-cache')
      ..set('Sec-WebSocket-Version', '13');

    final response = await request.close().timeout(timeout);
    if (response.statusCode >= 300 && response.statusCode < 400) {
      await _discardResponseSocket(response);
      throw RelayException(
        RelayErrorCode.redirectForbidden,
        'WebSocket upgrade rejected HTTP redirect (${response.statusCode}) from $uri.',
      );
    }

    final connectionValues = response.headers[HttpHeaders.connectionHeader];
    final hasUpgradeToken =
        connectionValues != null &&
        connectionValues.any(
          (header) => header
              .split(',')
              .any((token) => token.trim().toLowerCase() == 'upgrade'),
        );
    final upgradeHeader = response.headers
        .value(HttpHeaders.upgradeHeader)
        ?.toLowerCase();
    if (response.statusCode != HttpStatus.switchingProtocols ||
        !hasUpgradeToken ||
        upgradeHeader != 'websocket') {
      await _discardResponseSocket(response);
      throw RelayException(
        RelayErrorCode.connectionFailed,
        'WebSocket upgrade failed with HTTP ${response.statusCode} for $uri.',
      );
    }

    final accept = response.headers.value('Sec-WebSocket-Accept');
    if (accept == null) {
      await _discardResponseSocket(response);
      throw const RelayException(
        RelayErrorCode.protocolError,
        'Missing Sec-WebSocket-Accept header in WebSocket upgrade response.',
      );
    }
    final expectedDigest = await _sha1.hash(
      utf8.encode('$nonce$_webSocketGuid'),
    );
    final expectedAccept = base64Encode(expectedDigest.bytes);
    if (accept != expectedAccept) {
      await _discardResponseSocket(response);
      throw const RelayException(
        RelayErrorCode.protocolError,
        'Invalid Sec-WebSocket-Accept header in WebSocket upgrade response.',
      );
    }

    final socket = await response.detachSocket().timeout(timeout);
    try {
      socket.setOption(SocketOption.tcpNoDelay, true);
    } on SocketException {
      // Best-effort TCP_NODELAY; continue if unsupported on platform.
    }
    final ws = WebSocket.fromUpgradedSocket(socket, serverSide: false);
    if (pingInterval != null) {
      ws.pingInterval = pingInterval;
    }
    if (ownsClient) {
      client.close();
    }
    return ws;
  } on RelayException {
    if (ownsClient) {
      client.close(force: true);
    }
    rethrow;
  } on TimeoutException catch (err) {
    if (ownsClient) {
      client.close(force: true);
    }
    throw RelayException(
      RelayErrorCode.timeout,
      'Timed out connecting WebSocket to $uri.',
      cause: err,
    );
  } catch (err) {
    if (ownsClient) {
      client.close(force: true);
    }
    throw RelayException(
      RelayErrorCode.connectionFailed,
      'Failed to connect WebSocket to $uri: $err',
      cause: err,
    );
  }
}

Future<void> _discardResponseSocket(HttpClientResponse response) async {
  try {
    final socket = await response.detachSocket();
    socket.destroy();
  } catch (_) {
    try {
      await response.drain<void>();
    } catch (_) {
      // Ignore cleanup errors.
    }
  }
}

/// Direct LAN binary-only WebSocket channel (`ws://<ip>:<port>/ws`).
final class LanWebSocketChannel implements BinaryFrameChannel {
  LanWebSocketChannel._(this._socket) {
    _subscription = _socket.listen(
      _onData,
      onError: _onError,
      onDone: _onDone,
      cancelOnError: true,
    );
  }

  /// Opens a direct LAN WebSocket connection to [uri].
  static Future<LanWebSocketChannel> connect(
    Uri uri, {
    Duration timeout = const Duration(milliseconds: 500),
    Duration? pingInterval,
    HttpClient? customClient,
  }) async {
    final socket = await connectWebSocketNoRedirects(
      uri,
      timeout: timeout,
      pingInterval: pingInterval,
      customClient: customClient,
    );
    return LanWebSocketChannel._(socket);
  }

  final WebSocket _socket;
  final StreamController<Uint8List> _incoming = StreamController<Uint8List>();
  final Completer<void> _done = Completer<void>();
  late final StreamSubscription<dynamic> _subscription;
  bool _closed = false;

  @override
  TransportChannel get channel => TransportChannel.lan;

  @override
  Stream<Uint8List> get incoming => _incoming.stream;

  @override
  bool get isClosed => _closed;

  @override
  Future<void> get done => _done.future;

  @override
  void send(Uint8List frame) {
    if (_closed) {
      throw const RelayException(
        RelayErrorCode.closed,
        'Cannot send frame on a closed LAN WebSocket channel.',
      );
    }
    _validateCiphertextFrameLength(frame);
    _socket.add(frame);
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    if (_closed) {
      return;
    }
    _closed = true;
    await _subscription.cancel();
    try {
      await _socket.close(code ?? WebSocketStatus.normalClosure, reason);
    } catch (_) {
      // Ignore close errors on already-broken sockets.
    }
    if (!_incoming.isClosed) {
      // A cancelled LAN race can finish before the first listener attaches.
      // A single-subscription controller would then wait forever for a listener.
      unawaited(_incoming.close());
    }
    if (!_done.isCompleted) {
      _done.complete();
    }
  }

  void _onData(dynamic data) {
    if (_closed) {
      return;
    }
    if (data is List<int>) {
      final bytes = data is Uint8List ? data : Uint8List.fromList(data);
      if (bytes.isEmpty ||
          bytes.length > ProtocolConstants.maxNoiseCiphertextBytes) {
        _failProtocol(
          'Invalid LAN binary frame length: ${bytes.length}.',
          WebSocketStatus.messageTooBig,
        );
        return;
      }
      _incoming.add(bytes);
      return;
    }
    _failProtocol(
      'Unexpected non-binary WebSocket frame on LAN channel.',
      WebSocketStatus.unsupportedData,
    );
  }

  void _onError(Object error, StackTrace stackTrace) {
    if (_closed) {
      return;
    }
    _closed = true;
    if (!_incoming.isClosed) {
      _incoming.addError(
        RelayException(
          RelayErrorCode.connectionFailed,
          'LAN WebSocket stream error: $error',
          cause: error,
        ),
        stackTrace,
      );
      unawaited(_incoming.close());
    }
    if (!_done.isCompleted) {
      _done.complete();
    }
  }

  void _onDone() {
    if (_closed) {
      return;
    }
    _closed = true;
    if (!_incoming.isClosed) {
      unawaited(_incoming.close());
    }
    if (!_done.isCompleted) {
      _done.complete();
    }
  }

  void _failProtocol(String message, int closeCode) {
    if (_closed) {
      return;
    }
    _closed = true;
    if (!_incoming.isClosed) {
      _incoming.addError(RelayException(RelayErrorCode.protocolError, message));
      unawaited(_incoming.close());
    }
    unawaited(_subscription.cancel());
    unawaited(_socket.close(closeCode, message).catchError((Object _) {}));
    if (!_done.isCompleted) {
      _done.complete();
    }
  }
}

/// Authenticated Relay v1 Peer session exposing raw binary Noise ciphertext frames
/// after `relay.peer` -> `relay.result { status: "ok" }` succeeds.
final class RelayPeerSession implements BinaryFrameChannel {
  RelayPeerSession._({
    required this._socket,
    required this._incoming,
    required this._subscription,
    required this._done,
    required this._markClosed,
  });

  final WebSocket _socket;
  final StreamController<Uint8List> _incoming;
  final StreamSubscription<dynamic> _subscription;
  final Completer<void> _done;
  final void Function() _markClosed;
  bool _closed = false;

  @override
  TransportChannel get channel => TransportChannel.relay;

  @override
  Stream<Uint8List> get incoming => _incoming.stream;

  @override
  bool get isClosed => _closed || _done.isCompleted;

  @override
  Future<void> get done => _done.future;

  @override
  void send(Uint8List frame) {
    if (isClosed) {
      throw const RelayException(
        RelayErrorCode.closed,
        'Cannot send frame on a closed Relay peer session.',
      );
    }
    _validateCiphertextFrameLength(frame);
    _socket.add(frame);
  }

  @override
  Future<void> close([int? code, String? reason]) async {
    if (_closed) {
      return;
    }
    _closed = true;
    _markClosed();
    await _subscription.cancel();
    try {
      await _socket.close(code ?? WebSocketStatus.normalClosure, reason);
    } catch (_) {
      // Ignore close errors on already-terminated sockets.
    }
    if (!_incoming.isClosed) {
      // The caller may have cancelled while waiting for relay admission.
      // Socket shutdown must not depend on a future listener.
      unawaited(_incoming.close());
    }
    if (!_done.isCompleted) {
      _done.complete();
    }
  }
}

/// Snapshot of a Host's availability reported by `relay.status`.
final class RelayHostStatusUpdate {
  const RelayHostStatusUpdate({
    required this.hostId,
    required this.state,
    this.lastOnlineAt,
  });

  final HostId hostId;
  final RelayHostStatusState state;
  final int? lastOnlineAt;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      (other is RelayHostStatusUpdate &&
          hostId == other.hostId &&
          state == other.state &&
          lastOnlineAt == other.lastOnlineAt);

  @override
  int get hashCode => Object.hash(hostId, state, lastOnlineAt);

  @override
  String toString() =>
      'RelayHostStatusUpdate(hostId: $hostId, state: ${state.wireValue}, lastOnlineAt: $lastOnlineAt)';
}

/// Live watcher subscription returned by [RelayClient.watchHostStatus].
final class RelayStatusWatcher {
  RelayStatusWatcher._({
    required this._socket,
    required this.initialStatus,
    required this._updatesController,
    required this._subscription,
    required this._done,
    required this._readCurrent,
    required this._markClosed,
  });

  final WebSocket _socket;
  final StreamController<RelayHostStatusUpdate> _updatesController;
  final StreamSubscription<dynamic> _subscription;
  final Completer<void> _done;
  final RelayHostStatusUpdate Function() _readCurrent;
  final void Function() _markClosed;
  bool _closed = false;

  /// Initial `relay.status` snapshot received immediately upon watch admission.
  final RelayHostStatusUpdate initialStatus;

  /// Most recent `relay.status` snapshot received from the Relay.
  RelayHostStatusUpdate get currentStatus => _readCurrent();

  /// Broadcast stream of subsequent `relay.status` updates pushed by the Relay.
  Stream<RelayHostStatusUpdate> get updates => _updatesController.stream;

  /// Yields [currentStatus] immediately followed by all subsequent updates.
  Stream<RelayHostStatusUpdate> watch() async* {
    yield currentStatus;
    yield* updates;
  }

  /// Whether this watcher connection has closed.
  bool get isClosed => _closed || _done.isCompleted;

  /// Completes when the watcher WebSocket closes.
  Future<void> get done => _done.future;

  /// Closes the watcher WebSocket cleanly.
  Future<void> close() async {
    if (_closed) {
      return;
    }
    _closed = true;
    _markClosed();
    await _subscription.cancel();
    try {
      await _socket.close(WebSocketStatus.normalClosure, 'watcher closed');
    } catch (_) {
      // Ignore close errors.
    }
    if (!_updatesController.isClosed) {
      await _updatesController.close();
    }
    if (!_done.isCompleted) {
      _done.complete();
    }
  }
}

/// Client for Pigcode Relay v1 (`relay.probe`, `relay.peer`, `relay.watch`, `/healthz`).
final class RelayClient {
  RelayClient({
    this.allowInsecureLoopback = false,
    this.connectTimeout = const Duration(seconds: 10),
    this.firstFrameTimeout = const Duration(
      seconds: RelayConstants.firstFrameTimeoutSecs,
    ),
    this.pingInterval = const Duration(
      seconds: RelayConstants.heartbeatSeconds,
    ),
    this.customHttpClient,
  });

  /// Whether to permit `ws://127.0.0.1` / `ws://localhost` / `ws://[::1]` for local tests.
  ///
  /// Production code MUST leave this `false` so only `wss://` is accepted.
  final bool allowInsecureLoopback;

  /// Maximum duration for establishing the initial WebSocket connection.
  final Duration connectTimeout;

  /// Maximum duration to wait for the Relay's first JSON control response frame.
  final Duration firstFrameTimeout;

  /// WebSocket ping keepalive interval.
  final Duration? pingInterval;

  /// Optional custom [HttpClient] (e.g., for custom TLS roots in tests).
  final HttpClient? customHttpClient;

  /// Probes a Relay endpoint and validates [relayToken] via `relay.probe`.
  Future<RelayProbeStatus> probe({
    required String relayUrl,
    required String relayToken,
    Duration? timeout,
  }) async {
    final uri = normalizeRelayUrl(
      relayUrl,
      allowInsecureLoopback: allowInsecureLoopback,
    );
    final effectiveTimeout = timeout ?? connectTimeout;
    final socket = await connectWebSocketNoRedirects(
      uri,
      timeout: effectiveTimeout,
      customClient: customHttpClient,
    );

    final firstFrame = Completer<RelayControlFrame>();
    final sub = socket.listen(
      (dynamic data) {
        if (firstFrame.isCompleted) {
          return;
        }
        try {
          firstFrame.complete(_parseIncomingControlFrame(data));
        } catch (err, st) {
          firstFrame.completeError(err, st);
        }
      },
      onError: (Object err, StackTrace st) {
        if (!firstFrame.isCompleted) {
          firstFrame.completeError(
            RelayException(
              RelayErrorCode.connectionFailed,
              'Relay probe socket error: $err',
              cause: err,
            ),
            st,
          );
        }
      },
      onDone: () {
        if (!firstFrame.isCompleted) {
          firstFrame.completeError(
            const RelayException(
              RelayErrorCode.closed,
              'Relay closed connection before sending relay.probeResult.',
            ),
          );
        }
      },
      cancelOnError: true,
    );

    try {
      final probeFrame = RelayControlFrameProbe(
        version: RelayConstants.protocolVersion,
        token: relayToken,
      );
      socket.add(jsonEncode(probeFrame.toJson()));

      final response = await firstFrame.future.timeout(
        timeout ?? firstFrameTimeout,
        onTimeout: () => throw const RelayException(
          RelayErrorCode.timeout,
          'Timed out waiting for relay.probeResult.',
        ),
      );

      if (response is! RelayControlFrameProbeResult) {
        throw RelayException(
          RelayErrorCode.protocolError,
          'Expected relay.probeResult, received "${response.type}".',
        );
      }
      return response.status;
    } finally {
      await sub.cancel();
      try {
        await socket.close(WebSocketStatus.normalClosure, 'probe complete');
      } catch (_) {
        // Ignore close errors after probe.
      }
    }
  }

  /// Connects as a blind-relay Peer to [hostId] via `relay.peer`.
  Future<RelayPeerSession> connectPeer({
    required String relayUrl,
    required String relayToken,
    required HostId hostId,
    Duration? timeout,
  }) async {
    if (!isValidHexId(hostId)) {
      throw RelayException(
        RelayErrorCode.invalidRequest,
        'Invalid hostId "$hostId": expected 64 lowercase hex characters.',
      );
    }
    final uri = normalizeRelayUrl(
      relayUrl,
      allowInsecureLoopback: allowInsecureLoopback,
    );
    final socket = await connectWebSocketNoRedirects(
      uri,
      timeout: timeout ?? connectTimeout,
      pingInterval: pingInterval,
      customClient: customHttpClient,
    );

    final admission = Completer<RelayControlFrame>();
    final incoming = StreamController<Uint8List>();
    final done = Completer<void>();
    var admitted = false;
    var closed = false;

    late final StreamSubscription<dynamic> subscription;
    subscription = socket.listen(
      (dynamic data) {
        if (closed) {
          return;
        }
        if (!admitted) {
          if (admission.isCompleted) {
            return;
          }
          try {
            final frame = _parseIncomingControlFrame(data);
            if (frame is RelayControlFrameResult &&
                frame.status == RelayResultStatus.ok) {
              admitted = true;
            }
            admission.complete(frame);
          } catch (err, st) {
            admission.completeError(err, st);
          }
          return;
        }

        // Admitted peer session: strictly raw binary ciphertext frames (1..=65_535 B).
        if (data is List<int>) {
          final bytes = data is Uint8List ? data : Uint8List.fromList(data);
          if (bytes.isEmpty ||
              bytes.length > ProtocolConstants.maxNoiseCiphertextBytes) {
            closed = true;
            if (!incoming.isClosed) {
              incoming.addError(
                RelayException(
                  RelayErrorCode.protocolError,
                  'Invalid Relay ciphertext frame length: ${bytes.length}.',
                ),
              );
              unawaited(incoming.close());
            }
            unawaited(subscription.cancel());
            unawaited(
              socket
                  .close(
                    WebSocketStatus.messageTooBig,
                    'invalid ciphertext length',
                  )
                  .catchError((Object _) {}),
            );
            if (!done.isCompleted) {
              done.complete();
            }
            return;
          }
          incoming.add(bytes);
          return;
        }

        closed = true;
        if (!incoming.isClosed) {
          incoming.addError(
            const RelayException(
              RelayErrorCode.protocolError,
              'Unexpected text control frame on admitted Relay peer session.',
            ),
          );
          unawaited(incoming.close());
        }
        unawaited(subscription.cancel());
        unawaited(
          socket
              .close(WebSocketStatus.policyViolation, 'unexpected text frame')
              .catchError((Object _) {}),
        );
        if (!done.isCompleted) {
          done.complete();
        }
      },
      onError: (Object err, StackTrace st) {
        closed = true;
        final wrapped = RelayException(
          RelayErrorCode.connectionFailed,
          'Relay peer WebSocket error: $err',
          cause: err,
        );
        if (!admission.isCompleted) {
          admission.completeError(wrapped, st);
        }
        if (!incoming.isClosed) {
          if (admitted) {
            incoming.addError(wrapped, st);
          }
          unawaited(incoming.close());
        }
        if (!done.isCompleted) {
          done.complete();
        }
      },
      onDone: () {
        closed = true;
        if (!admission.isCompleted) {
          admission.completeError(
            const RelayException(
              RelayErrorCode.closed,
              'Relay closed connection before sending relay.result.',
            ),
          );
        }
        if (!incoming.isClosed) {
          unawaited(incoming.close());
        }
        if (!done.isCompleted) {
          done.complete();
        }
      },
      cancelOnError: true,
    );

    try {
      final peerFrame = RelayControlFramePeer(
        version: RelayConstants.protocolVersion,
        token: relayToken,
        hostId: hostId,
      );
      socket.add(jsonEncode(peerFrame.toJson()));

      final first = await admission.future.timeout(
        timeout ?? firstFrameTimeout,
        onTimeout: () => throw const RelayException(
          RelayErrorCode.timeout,
          'Timed out waiting for relay.result on relay.peer.',
        ),
      );

      if (first is! RelayControlFrameResult) {
        throw RelayException(
          RelayErrorCode.protocolError,
          'Expected relay.result for relay.peer, received "${first.type}".',
        );
      }
      if (first.status != RelayResultStatus.ok) {
        throw _relayResultStatusToException(first.status);
      }

      return RelayPeerSession._(
        socket: socket,
        incoming: incoming,
        subscription: subscription,
        done: done,
        markClosed: () => closed = true,
      );
    } catch (_) {
      closed = true;
      await subscription.cancel();
      if (!incoming.isClosed) {
        // Admission failed, so no consumer will ever receive this stream.
        unawaited(incoming.close());
      }
      try {
        await socket.close(
          WebSocketStatus.normalClosure,
          'peer connect aborted',
        );
      } catch (_) {
        // Ignore cleanup close error.
      }
      if (!done.isCompleted) {
        done.complete();
      }
      rethrow;
    }
  }

  /// Subscribes to live availability updates for [hostId] via `relay.watch`.
  Future<RelayStatusWatcher> watchHostStatus({
    required String relayUrl,
    required String relayToken,
    required HostId hostId,
    Duration? timeout,
  }) async {
    if (!isValidHexId(hostId)) {
      throw RelayException(
        RelayErrorCode.invalidRequest,
        'Invalid hostId "$hostId": expected 64 lowercase hex characters.',
      );
    }
    final uri = normalizeRelayUrl(
      relayUrl,
      allowInsecureLoopback: allowInsecureLoopback,
    );
    final socket = await connectWebSocketNoRedirects(
      uri,
      timeout: timeout ?? connectTimeout,
      pingInterval: pingInterval,
      customClient: customHttpClient,
    );

    final firstResponse = Completer<RelayControlFrame>();
    final updates = StreamController<RelayHostStatusUpdate>.broadcast();
    final done = Completer<void>();
    var admitted = false;
    var closed = false;
    RelayHostStatusUpdate? latest;

    late final StreamSubscription<dynamic> subscription;
    subscription = socket.listen(
      (dynamic data) {
        if (closed) {
          return;
        }
        try {
          final frame = _parseIncomingControlFrame(data);
          if (!admitted) {
            if (firstResponse.isCompleted) {
              return;
            }
            if (frame is RelayControlFrameStatus) {
              admitted = true;
              latest = RelayHostStatusUpdate(
                hostId: frame.hostId,
                state: frame.state,
                lastOnlineAt: frame.lastOnlineAt,
              );
            }
            firstResponse.complete(frame);
            return;
          }

          if (frame is RelayControlFrameStatus) {
            final update = RelayHostStatusUpdate(
              hostId: frame.hostId,
              state: frame.state,
              lastOnlineAt: frame.lastOnlineAt,
            );
            latest = update;
            if (!updates.isClosed) {
              updates.add(update);
            }
          }
          // Ignore unknown future extension control frames for forward compatibility.
        } catch (err, st) {
          if (!firstResponse.isCompleted) {
            firstResponse.completeError(err, st);
            return;
          }
          closed = true;
          if (!updates.isClosed) {
            updates.addError(err, st);
            unawaited(updates.close());
          }
          unawaited(subscription.cancel());
          unawaited(
            socket
                .close(WebSocketStatus.policyViolation, 'invalid watcher frame')
                .catchError((Object _) {}),
          );
          if (!done.isCompleted) {
            done.complete();
          }
        }
      },
      onError: (Object err, StackTrace st) {
        closed = true;
        final wrapped = RelayException(
          RelayErrorCode.connectionFailed,
          'Relay watch WebSocket error: $err',
          cause: err,
        );
        if (!firstResponse.isCompleted) {
          firstResponse.completeError(wrapped, st);
        }
        if (!updates.isClosed) {
          if (admitted) {
            updates.addError(wrapped, st);
          }
          unawaited(updates.close());
        }
        if (!done.isCompleted) {
          done.complete();
        }
      },
      onDone: () {
        closed = true;
        if (!firstResponse.isCompleted) {
          firstResponse.completeError(
            const RelayException(
              RelayErrorCode.closed,
              'Relay closed connection before sending initial relay.status.',
            ),
          );
        }
        if (!updates.isClosed) {
          unawaited(updates.close());
        }
        if (!done.isCompleted) {
          done.complete();
        }
      },
      cancelOnError: true,
    );

    try {
      final watchFrame = RelayControlFrameWatch(
        version: RelayConstants.protocolVersion,
        token: relayToken,
        hostId: hostId,
      );
      socket.add(jsonEncode(watchFrame.toJson()));

      final first = await firstResponse.future.timeout(
        timeout ?? firstFrameTimeout,
        onTimeout: () => throw const RelayException(
          RelayErrorCode.timeout,
          'Timed out waiting for initial relay.status on relay.watch.',
        ),
      );

      if (first is RelayControlFrameResult) {
        throw _relayResultStatusToException(first.status);
      }
      if (first is! RelayControlFrameStatus || latest == null) {
        throw RelayException(
          RelayErrorCode.protocolError,
          'Expected relay.status for relay.watch, received "${first.type}".',
        );
      }

      return RelayStatusWatcher._(
        socket: socket,
        initialStatus: latest!,
        updatesController: updates,
        subscription: subscription,
        done: done,
        readCurrent: () => latest!,
        markClosed: () => closed = true,
      );
    } catch (_) {
      closed = true;
      await subscription.cancel();
      if (!updates.isClosed) {
        await updates.close();
      }
      try {
        await socket.close(WebSocketStatus.normalClosure, 'watch aborted');
      } catch (_) {
        // Ignore close errors.
      }
      if (!done.isCompleted) {
        done.complete();
      }
      rethrow;
    }
  }

  /// Queries the Relay's unauthenticated `GET /healthz` endpoint.
  Future<RelayHealthResponse> checkHealth({
    required String relayUrl,
    Duration? timeout,
  }) async {
    final wsUri = normalizeRelayUrl(
      relayUrl,
      allowInsecureLoopback: allowInsecureLoopback,
    );
    final healthUri = Uri(
      scheme: wsUri.scheme == 'wss' ? 'https' : 'http',
      host: wsUri.host,
      port: wsUri.hasPort ? wsUri.port : null,
      path: RelayConstants.healthPath,
    );
    final effectiveTimeout = timeout ?? connectTimeout;
    final ownsClient = customHttpClient == null;
    final client = customHttpClient ?? HttpClient();
    if (ownsClient) {
      client.connectionTimeout = effectiveTimeout;
    }

    try {
      final request = await client.getUrl(healthUri).timeout(effectiveTimeout);
      request.followRedirects = false;
      final response = await request.close().timeout(effectiveTimeout);
      if (response.statusCode >= 300 && response.statusCode < 400) {
        await response.drain<void>();
        throw RelayException(
          RelayErrorCode.redirectForbidden,
          'Health check rejected HTTP redirect (${response.statusCode}).',
        );
      }
      if (response.statusCode != HttpStatus.ok) {
        await response.drain<void>();
        throw RelayException(
          RelayErrorCode.connectionFailed,
          'Health check failed with HTTP ${response.statusCode}.',
        );
      }
      final body = await utf8.decoder
          .bind(response)
          .join()
          .timeout(effectiveTimeout);
      final decoded = jsonDecode(body);
      if (decoded is! Map<String, Object?>) {
        throw const RelayException(
          RelayErrorCode.protocolError,
          'Health check response must be a JSON object.',
        );
      }
      return RelayHealthResponse.fromJson(decoded);
    } on RelayException {
      rethrow;
    } on TimeoutException catch (err) {
      throw RelayException(
        RelayErrorCode.timeout,
        'Timed out querying $healthUri.',
        cause: err,
      );
    } catch (err) {
      throw RelayException(
        RelayErrorCode.connectionFailed,
        'Failed querying $healthUri: $err',
        cause: err,
      );
    } finally {
      if (ownsClient) {
        client.close(force: true);
      }
    }
  }
}

RelayControlFrame _parseIncomingControlFrame(dynamic data) {
  if (data is! String) {
    throw const RelayException(
      RelayErrorCode.protocolError,
      'Expected Relay JSON text control frame, received binary frame.',
    );
  }
  final byteLen = utf8.encode(data).length;
  if (byteLen > RelayConstants.maxControlFrameBytes) {
    throw RelayException(
      RelayErrorCode.controlFrameTooLarge,
      'Relay control text frame length $byteLen exceeds limit of ${RelayConstants.maxControlFrameBytes} bytes.',
    );
  }
  try {
    final decoded = jsonDecode(data);
    if (decoded is! Map<String, Object?>) {
      throw const RelayException(
        RelayErrorCode.protocolError,
        'Relay control frame JSON root must be an object.',
      );
    }
    return RelayControlFrame.fromJson(decoded);
  } on RelayException {
    rethrow;
  } catch (err) {
    throw RelayException(
      RelayErrorCode.protocolError,
      'Malformed Relay control frame JSON: $err',
      cause: err,
    );
  }
}

RelayException _relayResultStatusToException(RelayResultStatus status) {
  return switch (status) {
    RelayResultStatus.offline => RelayException(
      RelayErrorCode.hostOffline,
      'Target host is offline on relay.',
      status: status,
    ),
    RelayResultStatus.busy => RelayException(
      RelayErrorCode.relayBusy,
      'Target host relay room is at capacity.',
      status: status,
    ),
    RelayResultStatus.tokenRejected => RelayException(
      RelayErrorCode.tokenRejected,
      'Relay rejected authentication token.',
      status: status,
    ),
    RelayResultStatus.incompatible => RelayException(
      RelayErrorCode.incompatible,
      'Relay wire protocol version is incompatible.',
      status: status,
    ),
    RelayResultStatus.invalidRequest => RelayException(
      RelayErrorCode.invalidRequest,
      'Relay rejected invalid control request.',
      status: status,
    ),
    RelayResultStatus.ok || RelayResultStatus.unknown => RelayException(
      RelayErrorCode.protocolError,
      'Unexpected relay.result status "${status.wireValue}".',
      status: status,
    ),
  };
}

void _validateCiphertextFrameLength(Uint8List frame) {
  if (frame.isEmpty ||
      frame.length > ProtocolConstants.maxNoiseCiphertextBytes) {
    throw RelayException(
      RelayErrorCode.protocolError,
      'Ciphertext frame length ${frame.length} outside valid range 1..=${ProtocolConstants.maxNoiseCiphertextBytes}.',
    );
  }
}
