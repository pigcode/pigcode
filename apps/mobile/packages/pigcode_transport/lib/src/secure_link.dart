import 'dart:async';
import 'dart:collection';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import 'framing.dart';
import 'noise.dart';
import 'relay_client.dart';
import 'rpc_client.dart';

/// Default LAN head-start window before starting Relay fallback during paired reconnect.
const Duration defaultLanHeadStart = Duration(milliseconds: 220);

/// Default per-attempt timeout for direct LAN reconnect candidates.
const Duration defaultLanAttemptTimeout = Duration(milliseconds: 500);

/// High-level connection lifecycle states emitted by [SecureLink].
enum SecureLinkStatus {
  connecting,
  awaitingApproval,
  ready,
  revoked,
  incompatible,
  disconnected,
}

/// Error categories raised by [SecureLink] and pairing validation helpers.
enum SecureLinkErrorCode {
  invalidPairingPayload,
  expiredPairingPayload,
  rolePlatformMismatch,
  selfConnectionForbidden,
  mobileLanPairingForbidden,
  noEndpoint,
  invalidState,
  timeout,
  handshakeFailed,
  rejected,
  revoked,
  incompatible,
  protocolError,
  connectionFailed,
  closed,
}

/// Exception thrown on [SecureLink] validation, pairing, handshake, or channel failures.
final class SecureLinkException implements Exception {
  const SecureLinkException(
    this.code,
    this.message, {
    this.minVersion,
    this.maxVersion,
    this.cause,
  });

  final SecureLinkErrorCode code;
  final String message;
  final int? minVersion;
  final int? maxVersion;
  final Object? cause;

  bool get isTerminal =>
      code == SecureLinkErrorCode.revoked ||
      code == SecureLinkErrorCode.incompatible;

  @override
  String toString() => 'SecureLinkException(${code.name}: $message)';
}

/// Immutable snapshot of [SecureLink]'s current lifecycle state and metadata.
final class SecureLinkState {
  const SecureLinkState({
    required this.status,
    this.handshakeStage,
    this.activeChannel,
    this.verificationCode,
    this.approval,
    this.welcome,
    this.incompatibleMinVersion,
    this.incompatibleMaxVersion,
    this.disconnectReason,
    this.error,
  });

  const SecureLinkState.disconnected({this.disconnectReason, this.error})
    : status = SecureLinkStatus.disconnected,
      handshakeStage = null,
      activeChannel = null,
      verificationCode = null,
      approval = null,
      welcome = null,
      incompatibleMinVersion = null,
      incompatibleMaxVersion = null;

  final SecureLinkStatus status;
  final HandshakeStage? handshakeStage;
  final TransportChannel? activeChannel;
  final String? verificationCode;
  final HandshakeControlFrameDeviceApproved? approval;
  final HandshakeControlFrameSessionWelcome? welcome;
  final int? incompatibleMinVersion;
  final int? incompatibleMaxVersion;
  final String? disconnectReason;
  final Object? error;

  @override
  String toString() =>
      'SecureLinkState(status: ${status.name}, '
      'stage: ${handshakeStage?.wireValue}, '
      'channel: ${activeChannel?.wireValue})';
}

/// Returns `true` if [platform] is permitted for [role].
bool isPlatformAllowedForRole(DeviceRole role, DevicePlatform platform) {
  return switch (role) {
    DeviceRole.mobile =>
      platform == DevicePlatform.ios || platform == DevicePlatform.android,
    DeviceRole.desktop =>
      platform == DevicePlatform.macos ||
          platform == DevicePlatform.linux ||
          platform == DevicePlatform.windows,
    DeviceRole.unknown => false,
  };
}

/// Validates a [MobilePairPayload] matching Rust `MobilePairPayload::validate`.
void validateMobilePairPayload(
  MobilePairPayload payload, {
  int? nowMs,
  bool allowInsecureLoopback = false,
}) {
  if (payload.type != PairingConstants.mobilePairType) {
    throw const SecureLinkException(
      SecureLinkErrorCode.invalidPairingPayload,
      'Invalid pairing payload type: expected "${PairingConstants.mobilePairType}".',
    );
  }
  if (payload.version != PairingConstants.payloadVersion) {
    throw SecureLinkException(
      SecureLinkErrorCode.invalidPairingPayload,
      'Unsupported pairing payload version: ${payload.version}.',
    );
  }
  try {
    normalizeRelayUrl(
      payload.relayUrl,
      allowInsecureLoopback: allowInsecureLoopback,
    );
  } on RelayUrlException catch (err) {
    throw SecureLinkException(
      SecureLinkErrorCode.invalidPairingPayload,
      'Invalid mobile pairing relayUrl: ${err.message}',
      cause: err,
    );
  }
  if (payload.relayToken.trim().isEmpty) {
    throw const SecureLinkException(
      SecureLinkErrorCode.invalidPairingPayload,
      'Pairing payload field "relayToken" must not be empty.',
    );
  }
  try {
    NoisePublicKey.fromBase64Url(payload.hostKey);
  } on NoiseException catch (err) {
    throw SecureLinkException(
      SecureLinkErrorCode.invalidPairingPayload,
      'Invalid hostKey in pairing payload: ${err.message}',
      cause: err,
    );
  }
  if (payload.hostName.trim().isEmpty) {
    throw const SecureLinkException(
      SecureLinkErrorCode.invalidPairingPayload,
      'Pairing payload field "hostName" must not be empty.',
    );
  }
  try {
    decodeBase64Url32(payload.secret);
  } on NoiseException catch (err) {
    throw SecureLinkException(
      SecureLinkErrorCode.invalidPairingPayload,
      'Invalid secret format in pairing payload: ${err.message}',
      cause: err,
    );
  }
  if (nowMs != null && payload.expiresAt <= nowMs) {
    throw const SecureLinkException(
      SecureLinkErrorCode.expiredPairingPayload,
      'Pairing payload has expired.',
    );
  }
  final encodedBytes = utf8.encode(jsonEncode(payload.toJson())).length;
  if (encodedBytes > PairingConstants.mobileQrMaxBytes) {
    throw SecureLinkException(
      SecureLinkErrorCode.invalidPairingPayload,
      'Mobile QR payload length $encodedBytes exceeds maximum ${PairingConstants.mobileQrMaxBytes} bytes.',
    );
  }
}

/// Parses and validates a raw JSON string into a [MobilePairPayload].
MobilePairPayload parseMobilePairPayloadJson(
  String rawJson, {
  int? nowMs,
  bool allowInsecureLoopback = false,
}) {
  final Object? decoded;
  try {
    decoded = jsonDecode(rawJson.trim());
  } on FormatException {
    // FormatException includes a fragment of its source, which can hold
    // the relay token or pairing secret. Do not retain it as a cause either.
    throw const SecureLinkException(
      SecureLinkErrorCode.invalidPairingPayload,
      'Malformed mobile pairing JSON.',
    );
  }
  if (decoded is! Map<String, Object?>) {
    throw const SecureLinkException(
      SecureLinkErrorCode.invalidPairingPayload,
      'Mobile pairing payload root must be a JSON object.',
    );
  }
  final MobilePairPayload payload;
  try {
    payload = MobilePairPayload.fromJson(decoded);
  } catch (_) {
    throw const SecureLinkException(
      SecureLinkErrorCode.invalidPairingPayload,
      'Incomplete or invalid mobile pairing JSON fields.',
    );
  }
  validateMobilePairPayload(
    payload,
    nowMs: nowMs,
    allowInsecureLoopback: allowInsecureLoopback,
  );
  return payload;
}

/// Pull-or-stream FIFO reader backed by a single subscription to a [Stream].
///
/// Guarantees zero dropped events across stage transitions (e.g., handshake -> ready).
final class _FifoStreamReader<T> {
  _FifoStreamReader(Stream<T> source) {
    _subscription = source.listen(
      _onData,
      onError: _onError,
      onDone: _onDone,
      cancelOnError: true,
    );
  }

  late final StreamSubscription<T> _subscription;
  final Queue<T> _buffered = Queue<T>();
  Completer<T>? _waiter;
  void Function(T item)? _sinkOnData;
  void Function(Object error, StackTrace stackTrace)? _sinkOnError;
  void Function()? _sinkOnDone;

  Object? _terminalError;
  StackTrace? _terminalStackTrace;
  bool _done = false;
  bool _cancelled = false;

  bool get isDone => _done || _cancelled;

  Future<T> next({Duration? timeout}) {
    if (_sinkOnData != null) {
      throw StateError('Cannot call next() after attaching a stream sink.');
    }
    if (_buffered.isNotEmpty) {
      return Future<T>.value(_buffered.removeFirst());
    }
    if (_terminalError != null) {
      return Future<T>.error(
        _terminalError!,
        _terminalStackTrace ?? StackTrace.current,
      );
    }
    if (_done || _cancelled) {
      return Future<T>.error(
        const SecureLinkException(
          SecureLinkErrorCode.closed,
          'Stream closed before next frame arrived.',
        ),
      );
    }
    if (_waiter != null) {
      throw StateError('Only one concurrent next() waiter is supported.');
    }
    final completer = Completer<T>();
    _waiter = completer;
    if (timeout == null) {
      return completer.future;
    }
    return completer.future.timeout(
      timeout,
      onTimeout: () {
        if (identical(_waiter, completer)) {
          _waiter = null;
        }
        throw SecureLinkException(
          SecureLinkErrorCode.timeout,
          'Timed out waiting for next frame after ${timeout.inMilliseconds}ms.',
        );
      },
    );
  }

  void attachSink({
    required void Function(T item) onData,
    required void Function(Object error, StackTrace stackTrace) onError,
    required void Function() onDone,
  }) {
    _sinkOnData = onData;
    _sinkOnError = onError;
    _sinkOnDone = onDone;

    while (_buffered.isNotEmpty && _sinkOnData != null) {
      _sinkOnData!(_buffered.removeFirst());
    }
    if (_terminalError != null && _sinkOnError != null) {
      final err = _terminalError!;
      final st = _terminalStackTrace ?? StackTrace.current;
      _terminalError = null;
      _terminalStackTrace = null;
      _sinkOnError!(err, st);
    }
    if (_done && _sinkOnDone != null) {
      _sinkOnDone!();
    }
  }

  void detachSink() {
    _sinkOnData = null;
    _sinkOnError = null;
    _sinkOnDone = null;
  }

  Future<void> cancel() async {
    if (_cancelled) {
      return;
    }
    _cancelled = true;
    final waiter = _waiter;
    _waiter = null;
    if (waiter != null && !waiter.isCompleted) {
      waiter.completeError(
        const SecureLinkException(
          SecureLinkErrorCode.closed,
          'Frame reader cancelled.',
        ),
      );
    }
    await _subscription.cancel();
  }

  void _onData(T item) {
    if (_cancelled) {
      return;
    }
    final sink = _sinkOnData;
    if (sink != null) {
      sink(item);
      return;
    }
    final waiter = _waiter;
    if (waiter != null) {
      _waiter = null;
      if (!waiter.isCompleted) {
        waiter.complete(item);
      }
      return;
    }
    _buffered.addLast(item);
  }

  void _onError(Object error, StackTrace stackTrace) {
    if (_cancelled) {
      return;
    }
    _done = true;
    final sinkErr = _sinkOnError;
    if (sinkErr != null) {
      sinkErr(error, stackTrace);
      return;
    }
    final waiter = _waiter;
    if (waiter != null) {
      _waiter = null;
      if (!waiter.isCompleted) {
        waiter.completeError(error, stackTrace);
      }
      return;
    }
    _terminalError = error;
    _terminalStackTrace = stackTrace;
  }

  void _onDone() {
    if (_cancelled) {
      return;
    }
    _done = true;
    final sinkDone = _sinkOnDone;
    if (sinkDone != null) {
      sinkDone();
      return;
    }
    final waiter = _waiter;
    if (waiter != null) {
      _waiter = null;
      if (!waiter.isCompleted) {
        waiter.completeError(
          const SecureLinkException(
            SecureLinkErrorCode.closed,
            'Underlying transport closed.',
          ),
        );
      }
    }
  }
}

/// Authenticated Noise IK session combining 9B 64 KiB framing with strictly
/// ordered encryption and decryption over a [BinaryFrameChannel].
final class NoiseFramedSession {
  NoiseFramedSession._({
    required this._channel,
    required this._rawReader,
    required this.transport,
    required this.role,
  }) : _reassembler = FrameReassembler.forRole(role) {
    _messageReader = _FifoStreamReader<Uint8List>(_decryptedMessages.stream);
    unawaited(_runDecryptLoop());
  }

  /// Creates a [NoiseFramedSession] directly from an already-completed [NoiseTransport]
  /// and an unused [BinaryFrameChannel] (e.g., for loopback or custom responder tests).
  factory NoiseFramedSession.fromTransport({
    required BinaryFrameChannel channel,
    required NoiseTransport transport,
    DeviceRole role = DeviceRole.mobile,
  }) {
    return NoiseFramedSession._(
      channel: channel,
      rawReader: _FifoStreamReader<Uint8List>(channel.incoming),
      transport: transport,
      role: role,
    );
  }

  /// Performs a Noise IK initiator handshake over [channel] and returns an active
  /// [NoiseFramedSession] plus the decrypted msg 1 payload.
  static Future<(NoiseFramedSession, Uint8List)> handshakeInitiator({
    required BinaryFrameChannel channel,
    required NoiseStaticKeyPair localKeyPair,
    required NoisePublicKey remotePublicKey,
    List<int> msg0Payload = const <int>[],
    List<int>? prologue,
    DeviceRole role = DeviceRole.mobile,
    Duration stepTimeout = const Duration(
      seconds: PairingConstants.handshakeStepTimeoutSecs,
    ),
  }) async {
    final reader = _FifoStreamReader<Uint8List>(channel.incoming);
    try {
      final handshake = await NoiseHandshake.initiator(
        localKeyPair: localKeyPair,
        remotePublicKey: remotePublicKey,
        prologue: prologue,
      );
      final msg0 = await handshake.writeMessage(msg0Payload);
      channel.send(msg0);

      final msg1 = await reader.next(timeout: stepTimeout);
      final msg1Payload = await handshake.readMessage(msg1);
      final transport = await handshake.intoTransport();
      final session = NoiseFramedSession._(
        channel: channel,
        rawReader: reader,
        transport: transport,
        role: role,
      );
      return (session, msg1Payload);
    } catch (_) {
      await reader.cancel();
      await channel.close(WebSocketStatus.normalClosure, 'handshake failed');
      rethrow;
    }
  }

  /// Performs a Noise IK responder handshake over [channel] and returns an active
  /// [NoiseFramedSession] plus the decrypted msg 0 payload.
  static Future<(NoiseFramedSession, Uint8List)> handshakeResponder({
    required BinaryFrameChannel channel,
    required NoiseStaticKeyPair localKeyPair,
    List<int> Function(Uint8List msg0Payload, NoisePublicKey remoteStatic)?
    buildMsg1Payload,
    List<int>? prologue,
    DeviceRole role = DeviceRole.mobile,
    Duration stepTimeout = const Duration(
      seconds: PairingConstants.handshakeStepTimeoutSecs,
    ),
  }) async {
    final reader = _FifoStreamReader<Uint8List>(channel.incoming);
    try {
      final handshake = await NoiseHandshake.responder(
        localKeyPair: localKeyPair,
        prologue: prologue,
      );
      final msg0 = await reader.next(timeout: stepTimeout);
      final msg0Payload = await handshake.readMessage(msg0);
      final remoteStatic = handshake.remoteStatic!;
      final msg1Payload =
          buildMsg1Payload?.call(msg0Payload, remoteStatic) ?? const <int>[];
      final msg1 = await handshake.writeMessage(msg1Payload);
      channel.send(msg1);

      final transport = await handshake.intoTransport();
      final session = NoiseFramedSession._(
        channel: channel,
        rawReader: reader,
        transport: transport,
        role: role,
      );
      return (session, msg0Payload);
    } catch (_) {
      await reader.cancel();
      await channel.close(WebSocketStatus.normalClosure, 'handshake failed');
      rethrow;
    }
  }

  final BinaryFrameChannel _channel;
  final _FifoStreamReader<Uint8List> _rawReader;
  final FrameReassembler _reassembler;
  final StreamController<Uint8List> _decryptedMessages =
      StreamController<Uint8List>();
  late final _FifoStreamReader<Uint8List> _messageReader;

  /// Authenticated Noise transport holding `handshakeHash`, `remoteStatic`, and `verificationCode`.
  final NoiseTransport transport;

  /// Role determining bidirectional 64 KiB fragmentation size ceilings.
  final DeviceRole role;

  Future<void> _sendChain = Future<void>.value();
  bool _closed = false;

  TransportChannel get channel => _channel.channel;
  String get verificationCode => transport.verificationCode;
  Uint8List get handshakeHash => transport.handshakeHash;
  NoisePublicKey get remoteStatic => transport.remoteStatic;
  bool get isClosed => _closed || _channel.isClosed;

  /// Encodes (fragmenting if `> 65_519 B`), encrypts in strict nonce order, and sends [payload].
  Future<void> sendBytes(List<int> payload) {
    final frames = encodeFramesForRole(payload, role);
    final completer = Completer<void>();

    _sendChain = _sendChain.catchError((Object _) {}).then((_) async {
      try {
        if (_closed || _channel.isClosed) {
          throw const SecureLinkException(
            SecureLinkErrorCode.closed,
            'Cannot send message on a closed NoiseFramedSession.',
          );
        }
        for (final frame in frames) {
          final ciphertext = await transport.encrypt(frame);
          _channel.send(ciphertext);
        }
        completer.complete();
      } catch (err, st) {
        if (err is NoiseException &&
            err.code == NoiseErrorCode.nonceExhausted) {
          unawaited(close(WebSocketStatus.policyViolation, 'nonce exhausted'));
        }
        completer.completeError(err, st);
      }
    });

    return completer.future;
  }

  /// Serializes [json] to UTF-8, fragments if needed, encrypts, and sends.
  Future<void> sendJson(Map<String, Object?> json) {
    final encoded = utf8.encode(jsonEncode(json));
    return sendBytes(encoded);
  }

  /// Reads the next complete decrypted and reassembled logical message.
  ///
  /// Intended for sequential handshake/loopback phases prior to attaching a stream sink.
  Future<Uint8List> nextMessage({Duration? timeout}) {
    return _messageReader.next(timeout: timeout);
  }

  /// Reads and parses the next pre-ready [HandshakeControlFrame].
  Future<HandshakeControlFrame> nextHandshakeControlFrame({
    Duration? timeout,
  }) async {
    final bytes = await nextMessage(timeout: timeout);
    final map = _decodeJsonObject(bytes);
    try {
      return HandshakeControlFrame.fromJson(map);
    } catch (err) {
      throw SecureLinkException(
        SecureLinkErrorCode.protocolError,
        'Malformed HandshakeControlFrame: $err',
        cause: err,
      );
    }
  }

  /// Attaches a streaming consumer to receive all remaining and future logical messages.
  void attachMessageSink({
    required void Function(Uint8List message) onMessage,
    required void Function(Object error, StackTrace stackTrace) onError,
    required void Function() onDone,
  }) {
    _messageReader.attachSink(
      onData: onMessage,
      onError: onError,
      onDone: onDone,
    );
  }

  /// Detaches the streaming consumer (used during seamless hot switch before closing old channel).
  void detachMessageSink() {
    _messageReader.detachSink();
  }

  /// Waits briefly for already-queued outbound sends to flush before closing.
  Future<void> drainOutbound({
    Duration timeout = const Duration(milliseconds: 250),
  }) async {
    try {
      await _sendChain.timeout(timeout);
    } catch (_) {
      // Best-effort drain only.
    }
  }

  /// Closes the Noise session and underlying WebSocket channel cleanly.
  Future<void> close([int? code, String? reason]) async {
    if (_closed) {
      return;
    }
    _closed = true;
    await _rawReader.cancel();
    await _messageReader.cancel();
    if (!_decryptedMessages.isClosed) {
      await _decryptedMessages.close();
    }
    await _channel.close(code ?? WebSocketStatus.normalClosure, reason);
  }

  Future<void> _runDecryptLoop() async {
    try {
      while (!_closed) {
        final Uint8List ciphertext;
        try {
          ciphertext = await _rawReader.next();
        } on SecureLinkException catch (err) {
          if (err.code == SecureLinkErrorCode.closed) {
            break;
          }
          rethrow;
        }
        if (_closed) {
          break;
        }
        final plaintext = await transport.decrypt(ciphertext);
        final assembled = _reassembler.pushFrame(plaintext);
        if (assembled != null && !_decryptedMessages.isClosed) {
          _decryptedMessages.add(assembled);
        }
      }
    } catch (err, st) {
      if (!_closed) {
        if (!_decryptedMessages.isClosed) {
          _decryptedMessages.addError(err, st);
        }
        unawaited(
          _channel
              .close(WebSocketStatus.policyViolation, 'noise or framing error')
              .catchError((Object _) {}),
        );
      }
    } finally {
      _closed = true;
      if (!_decryptedMessages.isClosed) {
        await _decryptedMessages.close();
      }
    }
  }
}

final class _AttemptCancelSignal {
  bool _cancelled = false;
  final List<void Function()> _listeners = <void Function()>[];

  bool get isCancelled => _cancelled;

  void onCancel(void Function() callback) {
    if (_cancelled) {
      callback();
    } else {
      _listeners.add(callback);
    }
  }

  void cancel() {
    if (_cancelled) {
      return;
    }
    _cancelled = true;
    final callbacks = _listeners.toList();
    _listeners.clear();
    for (final cb in callbacks) {
      try {
        cb();
      } catch (_) {
        // Ignore cleanup callback errors.
      }
    }
  }
}

final class _EstablishedSession {
  const _EstablishedSession({required this.session, required this.welcome});

  final NoiseFramedSession session;
  final HandshakeControlFrameSessionWelcome welcome;
}

/// Encrypted end-to-end link to a Pigcode Host implementing:
/// - Five-stage Mobile pairing & relay update (`handshake -> proof -> approval -> hello -> ready`,
///   strictly over Relay, never LAN);
/// - Paired reconnect with 220ms concurrent LAN head-start (500ms timeout) + Relay fallback;
/// - Seamless runtime and race hot-switching between Relay and LAN without breaking RPC streams.
final class SecureLink implements RpcTransport {
  SecureLink({
    required this.localKeyPair,
    this.role = DeviceRole.mobile,
    RelayClient? relayClient,
    this.lanHeadStart = defaultLanHeadStart,
    this.lanAttemptTimeout = defaultLanAttemptTimeout,
    this.handshakeStepTimeout = const Duration(
      seconds: PairingConstants.handshakeStepTimeoutSecs,
    ),
    this.approvalTimeout = const Duration(
      seconds: PairingConstants.defaultTtlSecs,
    ),
    this.prologue,
    this.minProtocolVersion = ProtocolConstants.minProtocolVersion,
    this.maxProtocolVersion = ProtocolConstants.maxProtocolVersion,
    this.capabilities = const <String>[],
    this.lanPingInterval = const Duration(
      seconds: RelayConstants.heartbeatSeconds,
    ),
    this.customLanHttpClient,
  }) : relayClient = relayClient ?? RelayClient();

  /// Local device's X25519 static keypair.
  final NoiseStaticKeyPair localKeyPair;

  /// Role announced during pairing and `session.hello` (defaults to `mobile`).
  final DeviceRole role;

  /// Relay v1 client used for pairing, relay updates, fallback, and hot-switching.
  final RelayClient relayClient;

  /// Head-start duration given to concurrent LAN attempts before launching Relay fallback.
  final Duration lanHeadStart;

  /// Maximum duration allowed for each direct LAN reconnect attempt.
  final Duration lanAttemptTimeout;

  /// Per-step timeout for handshake and `session.hello` exchanges.
  final Duration handshakeStepTimeout;

  /// Maximum time to wait for user confirmation of the 6-digit code on the Host.
  final Duration approvalTimeout;

  /// Optional Noise handshake prologue (defaults to UTF-8 `'pigcode-v1'`).
  final List<int>? prologue;

  /// Minimum supported protocol version advertised in `session.hello`.
  final int minProtocolVersion;

  /// Maximum supported protocol version advertised in `session.hello`.
  final int maxProtocolVersion;

  /// Capabilities advertised in `session.hello`.
  final List<String> capabilities;

  /// WebSocket keepalive ping interval on LAN connections.
  final Duration? lanPingInterval;

  /// Optional custom [HttpClient] for LAN WebSocket upgrades.
  final HttpClient? customLanHttpClient;

  final StreamController<SecureLinkState> _statesController =
      StreamController<SecureLinkState>.broadcast();
  StreamController<Uint8List> _incomingMessagesController =
      StreamController<Uint8List>.broadcast();

  SecureLinkState _state = const SecureLinkState.disconnected();
  NoiseFramedSession? _activeSession;
  _AttemptCancelSignal? _activeConnectCancel;
  // Approval precedes activation. Closing only the active session would leave
  // a cancelled pairing occupying the host's single invitation until expiry.
  Future<void> Function()? _cancelPairing;

  NoisePublicKey? _hostPublicKey;
  String? _relayUrl;
  String? _relayToken;
  List<String> _cachedLanAddresses = const <String>[];
  bool _revocationNotice = true;
  bool _closed = false;

  /// Current immutable connection state snapshot.
  SecureLinkState get state => _state;

  /// Broadcast stream of [SecureLinkState] transitions.
  Stream<SecureLinkState> get states => _statesController.stream;

  /// Whether the link is currently in `ready` state.
  bool get isReady => _state.status == SecureLinkStatus.ready && !_closed;

  /// Active underlying channel (`lan` or `relay`) when connected.
  TransportChannel? get activeChannel => _activeSession?.channel;

  /// Latest 6-digit pairing verification code from the active Noise handshake.
  String? get verificationCode => _state.verificationCode;

  /// Latest cached LAN WebSocket addresses learned from `connect()` or `session.welcome`.
  List<String> get cachedLanAddresses =>
      List<String>.unmodifiable(_cachedLanAddresses);

  @override
  Stream<Uint8List> get incomingMessages => _incomingMessagesController.stream;

  @override
  bool get isClosed => _closed;

  @override
  Future<void> sendMessage(Uint8List payload) async {
    final session = _activeSession;
    if (_closed || session == null || _state.status != SecureLinkStatus.ready) {
      throw const SecureLinkException(
        SecureLinkErrorCode.invalidState,
        'Cannot send message when SecureLink is not in ready state.',
      );
    }
    await session.sendBytes(payload);
  }

  /// Serializes [json] to UTF-8 and transmits over the active encrypted channel.
  Future<void> sendJson(Map<String, Object?> json) {
    return sendMessage(Uint8List.fromList(utf8.encode(jsonEncode(json))));
  }

  /// Executes the five-stage first-time Mobile pairing flow (`handshake -> proof ->
  /// approval -> hello -> ready`) strictly over Relay (never LAN).
  Future<HandshakeControlFrameSessionWelcome> pairMobile({
    required MobilePairPayload payload,
    required String deviceName,
    required DevicePlatform platform,
    void Function(String verificationCode)? onVerificationCode,
    int? nowMs,
  }) {
    return _pairOrUpdateRelayMobile(
      payload: payload,
      deviceName: deviceName,
      platform: platform,
      isRelayUpdate: false,
      onVerificationCode: onVerificationCode,
      nowMs: nowMs,
    );
  }

  /// Executes the five-stage Mobile relay-update flow (`device.updateRelay`)
  /// strictly over the new Relay (never LAN).
  Future<HandshakeControlFrameSessionWelcome> updateRelayMobile({
    required MobilePairPayload payload,
    required String deviceName,
    required DevicePlatform platform,
    void Function(String verificationCode)? onVerificationCode,
    int? nowMs,
  }) {
    return _pairOrUpdateRelayMobile(
      payload: payload,
      deviceName: deviceName,
      platform: platform,
      isRelayUpdate: true,
      onVerificationCode: onVerificationCode,
      nowMs: nowMs,
    );
  }

  Future<HandshakeControlFrameSessionWelcome> _pairOrUpdateRelayMobile({
    required MobilePairPayload payload,
    required String deviceName,
    required DevicePlatform platform,
    required bool isRelayUpdate,
    void Function(String verificationCode)? onVerificationCode,
    int? nowMs,
  }) async {
    _ensureNotClosed();
    if (role != DeviceRole.mobile) {
      throw const SecureLinkException(
        SecureLinkErrorCode.rolePlatformMismatch,
        'pairMobile/updateRelayMobile requires SecureLink role == DeviceRole.mobile.',
      );
    }
    if (!isPlatformAllowedForRole(role, platform)) {
      throw SecureLinkException(
        SecureLinkErrorCode.rolePlatformMismatch,
        'Platform "${platform.wireValue}" is not permitted for role "${role.wireValue}".',
      );
    }
    if (deviceName.trim().isEmpty) {
      throw const SecureLinkException(
        SecureLinkErrorCode.invalidPairingPayload,
        'deviceName must not be empty.',
      );
    }

    validateMobilePairPayload(
      payload,
      nowMs: nowMs,
      allowInsecureLoopback: relayClient.allowInsecureLoopback,
    );

    final hostPublicKey = NoisePublicKey.fromBase64Url(payload.hostKey);
    if (hostPublicKey == localKeyPair.publicKey) {
      throw const SecureLinkException(
        SecureLinkErrorCode.selfConnectionForbidden,
        'Device cannot pair with its own static public key.',
      );
    }

    final hostId = await hostPublicKey.fingerprintHex();
    _ensureNotClosed();
    if (_cancelPairing != null) {
      throw const SecureLinkException(
        SecureLinkErrorCode.invalidState,
        'A pairing attempt is already in progress.',
      );
    }
    _hostPublicKey = hostPublicKey;
    _relayUrl = payload.relayUrl;
    _relayToken = payload.relayToken;
    _ensureIncomingControllerOpen();

    _emitState(
      const SecureLinkState(
        status: SecureLinkStatus.connecting,
        handshakeStage: HandshakeStage.handshake,
        activeChannel: TransportChannel.relay,
      ),
    );

    RelayPeerSession? pendingChannel;
    NoiseFramedSession? session;
    _cancelPairing = () async {
      final framed = session;
      if (framed != null) {
        await framed.close(WebSocketStatus.normalClosure, 'pairing cancelled');
      } else {
        await pendingChannel?.close(
          WebSocketStatus.normalClosure,
          'pairing cancelled',
        );
      }
    };
    try {
      // Strictly Relay only — Mobile pairing and relay update MUST NEVER use LAN.
      final relayChannel = await relayClient.connectPeer(
        relayUrl: payload.relayUrl,
        relayToken: payload.relayToken,
        hostId: hostId,
        timeout: handshakeStepTimeout,
      );
      pendingChannel = relayChannel;
      if (_closed) {
        await relayChannel.close(
          WebSocketStatus.normalClosure,
          'pairing cancelled',
        );
        _ensureNotClosed();
      }

      final NoiseMsg0Payload msg0Payload = isRelayUpdate
          ? NoiseMsg0PayloadDeviceUpdateRelay(
              deviceName: deviceName,
              role: role,
              platform: platform,
              secret: payload.secret,
            )
          : NoiseMsg0PayloadDevicePair(
              deviceName: deviceName,
              role: role,
              platform: platform,
              secret: payload.secret,
            );

      final msg0Bytes = utf8.encode(jsonEncode(msg0Payload.toJson()));
      final (
        framedSession,
        msg1Plaintext,
      ) = await NoiseFramedSession.handshakeInitiator(
        channel: relayChannel,
        localKeyPair: localKeyPair,
        remotePublicKey: hostPublicKey,
        msg0Payload: msg0Bytes,
        prologue: prologue,
        role: role,
        stepTimeout: handshakeStepTimeout,
      );
      session = framedSession;

      _ensureNotClosed();
      _checkMsg1Revocation(msg1Plaintext);

      // Stage 2: proof — expose 6-digit code derived from handshake_hash.
      final code = session.verificationCode;
      _emitState(
        SecureLinkState(
          status: SecureLinkStatus.connecting,
          handshakeStage: HandshakeStage.proof,
          activeChannel: TransportChannel.relay,
          verificationCode: code,
        ),
      );
      onVerificationCode?.call(code);

      _ensureNotClosed();
      await session.sendJson(
        const HandshakeControlFrameDeviceConfirm().toJson(),
      );
      final checkFrame = await session.nextHandshakeControlFrame(
        timeout: handshakeStepTimeout,
      );
      _ensureNotClosed();
      if (checkFrame is HandshakeControlFrameDeviceRejected) {
        throw SecureLinkException(
          SecureLinkErrorCode.rejected,
          checkFrame.reason ?? 'Host rejected pairing request.',
        );
      }
      if (checkFrame is HandshakeControlFrameDeviceRevoked) {
        throw const SecureLinkException(
          SecureLinkErrorCode.revoked,
          'Device access has been revoked by the host.',
        );
      }
      if (checkFrame is! HandshakeControlFrameDeviceCheck) {
        throw SecureLinkException(
          SecureLinkErrorCode.protocolError,
          'Expected device.check during proof stage, got "${checkFrame.type}".',
        );
      }

      // Stage 3: approval — await human confirmation of 6-digit code on Host.
      _emitState(
        SecureLinkState(
          status: SecureLinkStatus.awaitingApproval,
          handshakeStage: HandshakeStage.approval,
          activeChannel: TransportChannel.relay,
          verificationCode: code,
        ),
      );

      final decisionFrame = await session.nextHandshakeControlFrame(
        timeout: approvalTimeout,
      );
      _ensureNotClosed();
      final HandshakeControlFrameDeviceApproved approval;
      if (decisionFrame is HandshakeControlFrameDeviceApproved) {
        approval = decisionFrame;
      } else if (decisionFrame is HandshakeControlFrameDeviceRejected) {
        throw SecureLinkException(
          SecureLinkErrorCode.rejected,
          decisionFrame.reason ?? 'Pairing rejected on host.',
        );
      } else if (decisionFrame is HandshakeControlFrameDeviceRevoked) {
        throw const SecureLinkException(
          SecureLinkErrorCode.revoked,
          'Device access has been revoked by the host.',
        );
      } else {
        throw SecureLinkException(
          SecureLinkErrorCode.protocolError,
          'Expected device.approved during approval stage, got "${decisionFrame.type}".',
        );
      }

      // Stage 4: hello -> welcome
      _emitState(
        SecureLinkState(
          status: SecureLinkStatus.connecting,
          handshakeStage: HandshakeStage.hello,
          activeChannel: TransportChannel.relay,
          verificationCode: code,
          approval: approval,
        ),
      );

      final welcome = await _exchangeHelloWelcome(session);

      // Stage 5: ready
      _ensureNotClosed();
      _cachedLanAddresses = List<String>.of(welcome.lanAddresses);
      _activateSession(session, welcome: welcome, approval: approval);
      return welcome;
    } catch (err) {
      if (session != null && !identical(session, _activeSession)) {
        await session.close();
      }
      _emitTerminalOrDisconnectedError(err);
      _ensureNotClosed();
      rethrow;
    } finally {
      _cancelPairing = null;
    }
  }

  /// Connects to an already-paired Host using:
  /// - 220ms concurrent LAN head-start (`lanAttemptTimeout` = 500ms);
  /// - Automatic Relay fallback if LAN fails early or doesn't win within 220ms;
  /// - Optional seamless race hot-switch from Relay -> LAN if a slower LAN attempt
  ///   succeeds before its 500ms timeout expires.
  Future<HandshakeControlFrameSessionWelcome> connect({
    required NoisePublicKey hostPublicKey,
    String? relayUrl,
    String? relayToken,
    List<String> lanAddresses = const <String>[],
    bool revocationNotice = true,
    bool enableRaceLanUpgrade = true,
    Duration? relayConnectTimeout,
  }) async {
    _ensureNotClosed();
    if (hostPublicKey == localKeyPair.publicKey) {
      throw const SecureLinkException(
        SecureLinkErrorCode.selfConnectionForbidden,
        'Device cannot connect to its own static public key.',
      );
    }

    final hasRelay =
        relayUrl != null &&
        relayUrl.trim().isNotEmpty &&
        relayToken != null &&
        relayToken.trim().isNotEmpty;
    if (hasRelay) {
      // Validate Relay URL upfront so insecure/malformed URLs fail loudly.
      normalizeRelayUrl(
        relayUrl,
        allowInsecureLoopback: relayClient.allowInsecureLoopback,
      );
    }

    final validLanUris = <Uri>[];
    final seenLan = <String>{};
    for (final raw in lanAddresses) {
      try {
        final parsed = validateLanWebSocketUrl(raw);
        final key = parsed.toString();
        if (seenLan.add(key)) {
          validLanUris.add(parsed);
        }
      } on RelayUrlException {
        // Skip malformed cached LAN addresses if other candidates exist.
      }
    }

    if (validLanUris.isEmpty && !hasRelay) {
      throw const SecureLinkException(
        SecureLinkErrorCode.noEndpoint,
        'No valid LAN addresses or Relay configuration provided for connect().',
      );
    }

    _hostPublicKey = hostPublicKey;
    _relayUrl = hasRelay ? relayUrl : null;
    _relayToken = hasRelay ? relayToken : null;
    _cachedLanAddresses = validLanUris.map((u) => u.toString()).toList();
    _revocationNotice = revocationNotice;
    _ensureIncomingControllerOpen();

    _activeConnectCancel?.cancel();
    final raceCancel = _AttemptCancelSignal();
    _activeConnectCancel = raceCancel;

    _emitState(
      SecureLinkState(
        status: SecureLinkStatus.connecting,
        handshakeStage: HandshakeStage.handshake,
        activeChannel: validLanUris.isNotEmpty
            ? TransportChannel.lan
            : TransportChannel.relay,
      ),
    );

    final hostId = await hostPublicKey.fingerprintHex();
    final winner = Completer<_EstablishedSession>();
    var aborted = false;
    var relayStarted = false;
    var remainingLan = validLanUris.length;
    var remainingTotal = validLanUris.length + (hasRelay ? 1 : 0);
    Object? lastError;
    Object? relayError;
    Timer? headStartTimer;

    void abortWithTerminal(SecureLinkException err) {
      aborted = true;
      headStartTimer?.cancel();
      raceCancel.cancel();
      if (!winner.isCompleted) {
        winner.completeError(err);
      }
    }

    void maybeStartRelay() {
      if (!hasRelay ||
          relayStarted ||
          aborted ||
          winner.isCompleted ||
          _closed) {
        return;
      }
      relayStarted = true;
      unawaited(() async {
        try {
          final established = await _attemptRelayPairedConnect(
            relayUrl: relayUrl,
            relayToken: relayToken,
            hostId: hostId,
            hostPublicKey: hostPublicKey,
            revocationNotice: revocationNotice,
            timeout: relayConnectTimeout ?? handshakeStepTimeout,
            cancel: raceCancel,
          );
          if (aborted || _closed) {
            await established.session.close();
            return;
          }
          if (!winner.isCompleted) {
            headStartTimer?.cancel();
            if (!enableRaceLanUpgrade) {
              raceCancel.cancel();
            }
            // Activate synchronously before completing `winner` so a LAN attempt
            // finishing in the very next microtask observes ready/relay state and
            // can immediately race hot-switch without losing the window.
            _mergeWelcomeLanAddresses(established.welcome.lanAddresses);
            _activateSession(established.session, welcome: established.welcome);
            winner.complete(established);
          } else {
            await established.session.close();
          }
        } catch (err) {
          if (err is SecureLinkException && err.isTerminal) {
            abortWithTerminal(err);
            return;
          }
          relayError = err;
          lastError = err;
          remainingTotal -= 1;
          if (remainingTotal <= 0 && !winner.isCompleted && !aborted) {
            winner.completeError(_wrapConnectFailure(relayError ?? lastError));
          }
        }
      }());
    }

    if (validLanUris.isNotEmpty) {
      for (final lanUri in validLanUris) {
        unawaited(() async {
          try {
            final established = await _attemptLanPairedConnect(
              lanUri: lanUri,
              hostPublicKey: hostPublicKey,
              revocationNotice: revocationNotice,
              timeout: lanAttemptTimeout,
              cancel: raceCancel,
            );
            if (aborted || _closed) {
              await established.session.close();
              return;
            }
            if (!winner.isCompleted) {
              headStartTimer?.cancel();
              raceCancel.cancel();
              _mergeWelcomeLanAddresses(established.welcome.lanAddresses);
              _activateSession(
                established.session,
                welcome: established.welcome,
              );
              winner.complete(established);
              return;
            }
            // Race hot-switch: Relay won first, then LAN succeeded within 500ms!
            if (enableRaceLanUpgrade &&
                _state.status == SecureLinkStatus.ready &&
                _activeSession?.channel == TransportChannel.relay) {
              raceCancel.cancel();
              _mergeWelcomeLanAddresses(established.welcome.lanAddresses);
              _activateSession(
                established.session,
                welcome: established.welcome,
                approval: _state.approval,
              );
              return;
            }
            await established.session.close();
          } catch (err) {
            if (err is SecureLinkException && err.isTerminal) {
              abortWithTerminal(err);
              return;
            }
            lastError = err;
            remainingLan -= 1;
            remainingTotal -= 1;
            if (remainingLan <= 0 && !winner.isCompleted && !aborted) {
              headStartTimer?.cancel();
              maybeStartRelay();
            }
            if (remainingTotal <= 0 && !winner.isCompleted && !aborted) {
              winner.completeError(
                _wrapConnectFailure(relayError ?? lastError),
              );
            }
          }
        }());
      }

      if (hasRelay) {
        headStartTimer = Timer(lanHeadStart, maybeStartRelay);
      }
    } else {
      maybeStartRelay();
    }

    try {
      final established = await winner.future;
      headStartTimer?.cancel();
      if (_closed) {
        await established.session.close();
        throw const SecureLinkException(
          SecureLinkErrorCode.closed,
          'SecureLink closed during connect().',
        );
      }
      return _state.welcome ?? established.welcome;
    } catch (err) {
      headStartTimer?.cancel();
      raceCancel.cancel();
      _emitTerminalOrDisconnectedError(err);
      rethrow;
    }
  }

  /// Seamlessly hot-switches an active `ready` session onto direct LAN without
  /// closing [incomingMessages] or dropping the active session if LAN is unreachable.
  ///
  /// Returns `true` if the channel switched to LAN, or `false` if LAN failed and
  /// the existing channel was preserved.
  Future<bool> tryHotSwitchToLan({
    List<String>? lanAddresses,
    Duration? timeout,
  }) async {
    _ensureNotClosed();
    if (_state.status != SecureLinkStatus.ready || _hostPublicKey == null) {
      throw const SecureLinkException(
        SecureLinkErrorCode.invalidState,
        'Hot switch requires SecureLink to be in ready state.',
      );
    }
    if (_activeSession?.channel == TransportChannel.lan &&
        lanAddresses == null) {
      return true;
    }

    final candidates = lanAddresses ?? _cachedLanAddresses;
    final validLanUris = <Uri>[];
    for (final raw in candidates) {
      try {
        validLanUris.add(validateLanWebSocketUrl(raw));
      } on RelayUrlException {
        // Ignore malformed entries.
      }
    }
    if (validLanUris.isEmpty) {
      return false;
    }

    final cancel = _AttemptCancelSignal();
    final winner = Completer<_EstablishedSession?>();
    var remaining = validLanUris.length;
    var aborted = false;

    for (final uri in validLanUris) {
      unawaited(() async {
        try {
          final established = await _attemptLanPairedConnect(
            lanUri: uri,
            hostPublicKey: _hostPublicKey!,
            revocationNotice: _revocationNotice,
            timeout: timeout ?? lanAttemptTimeout,
            cancel: cancel,
          );
          if (aborted || _closed || winner.isCompleted) {
            await established.session.close();
            return;
          }
          cancel.cancel();
          winner.complete(established);
        } catch (err) {
          if (err is SecureLinkException && err.isTerminal) {
            aborted = true;
            cancel.cancel();
            if (!winner.isCompleted) {
              winner.completeError(err);
            }
            return;
          }
          remaining -= 1;
          if (remaining <= 0 && !winner.isCompleted && !aborted) {
            winner.complete(null);
          }
        }
      }());
    }

    try {
      final established = await winner.future;
      if (established == null) {
        return false;
      }
      if (_closed || _state.status != SecureLinkStatus.ready) {
        await established.session.close();
        return false;
      }
      _mergeWelcomeLanAddresses(established.welcome.lanAddresses);
      _activateSession(
        established.session,
        welcome: established.welcome,
        approval: _state.approval,
      );
      return true;
    } catch (err) {
      if (err is SecureLinkException && err.isTerminal) {
        _emitTerminalOrDisconnectedError(err);
      }
      rethrow;
    }
  }

  /// Seamlessly hot-switches an active `ready` session onto Relay without closing
  /// [incomingMessages]. Keeps the existing session alive if Relay setup fails.
  Future<HandshakeControlFrameSessionWelcome> hotSwitchToRelay({
    String? relayUrl,
    String? relayToken,
    Duration? timeout,
  }) async {
    _ensureNotClosed();
    if (_state.status != SecureLinkStatus.ready || _hostPublicKey == null) {
      throw const SecureLinkException(
        SecureLinkErrorCode.invalidState,
        'Hot switch requires SecureLink to be in ready state.',
      );
    }
    final targetUrl = relayUrl ?? _relayUrl;
    final targetToken = relayToken ?? _relayToken;
    if (targetUrl == null ||
        targetUrl.trim().isEmpty ||
        targetToken == null ||
        targetToken.trim().isEmpty) {
      throw const SecureLinkException(
        SecureLinkErrorCode.noEndpoint,
        'Relay URL and token are required for hotSwitchToRelay().',
      );
    }

    final hostId = await _hostPublicKey!.fingerprintHex();
    final cancel = _AttemptCancelSignal();
    try {
      final established = await _attemptRelayPairedConnect(
        relayUrl: targetUrl,
        relayToken: targetToken,
        hostId: hostId,
        hostPublicKey: _hostPublicKey!,
        revocationNotice: _revocationNotice,
        timeout: timeout ?? handshakeStepTimeout,
        cancel: cancel,
      );
      if (_closed || _state.status != SecureLinkStatus.ready) {
        await established.session.close();
        throw const SecureLinkException(
          SecureLinkErrorCode.closed,
          'SecureLink closed during hotSwitchToRelay().',
        );
      }
      _relayUrl = targetUrl;
      _relayToken = targetToken;
      _mergeWelcomeLanAddresses(established.welcome.lanAddresses);
      _activateSession(
        established.session,
        welcome: established.welcome,
        approval: _state.approval,
      );
      return established.welcome;
    } catch (err) {
      if (err is SecureLinkException && err.isTerminal) {
        _emitTerminalOrDisconnectedError(err);
      }
      rethrow;
    }
  }

  @override
  Future<void> close([String? reason]) async {
    if (_closed) {
      return;
    }
    _closed = true;
    _activeConnectCancel?.cancel();
    _activeConnectCancel = null;

    await _cancelPairing?.call();
    final session = _activeSession;
    _activeSession = null;
    if (session != null) {
      session.detachMessageSink();
      await session.close(WebSocketStatus.normalClosure, reason ?? 'closed');
    }

    if (_state.status != SecureLinkStatus.revoked &&
        _state.status != SecureLinkStatus.incompatible &&
        _state.status != SecureLinkStatus.disconnected) {
      _emitState(
        SecureLinkState.disconnected(disconnectReason: reason ?? 'closed'),
      );
    }
    if (!_incomingMessagesController.isClosed) {
      await _incomingMessagesController.close();
    }
    if (!_statesController.isClosed) {
      await _statesController.close();
    }
  }

  Future<_EstablishedSession> _attemptLanPairedConnect({
    required Uri lanUri,
    required NoisePublicKey hostPublicKey,
    required bool revocationNotice,
    required Duration timeout,
    required _AttemptCancelSignal cancel,
  }) async {
    if (cancel.isCancelled || _closed) {
      throw const SecureLinkException(
        SecureLinkErrorCode.closed,
        'LAN attempt cancelled before starting.',
      );
    }
    final deadline = DateTime.now().add(timeout);
    Duration remaining() {
      final diff = deadline.difference(DateTime.now());
      return diff.isNegative ? Duration.zero : diff;
    }

    final channel = await LanWebSocketChannel.connect(
      lanUri,
      timeout: remaining(),
      pingInterval: lanPingInterval,
      customClient: customLanHttpClient,
    );
    return _completePairedSessionOnChannel(
      channel: channel,
      hostPublicKey: hostPublicKey,
      revocationNotice: revocationNotice,
      remainingTimeout: remaining,
      cancel: cancel,
    );
  }

  Future<_EstablishedSession> _attemptRelayPairedConnect({
    required String relayUrl,
    required String relayToken,
    required HostId hostId,
    required NoisePublicKey hostPublicKey,
    required bool revocationNotice,
    required Duration timeout,
    required _AttemptCancelSignal cancel,
  }) async {
    if (cancel.isCancelled || _closed) {
      throw const SecureLinkException(
        SecureLinkErrorCode.closed,
        'Relay attempt cancelled before starting.',
      );
    }
    final channel = await relayClient.connectPeer(
      relayUrl: relayUrl,
      relayToken: relayToken,
      hostId: hostId,
      timeout: timeout,
    );
    return _completePairedSessionOnChannel(
      channel: channel,
      hostPublicKey: hostPublicKey,
      revocationNotice: revocationNotice,
      remainingTimeout: () => handshakeStepTimeout,
      cancel: cancel,
    );
  }

  Future<_EstablishedSession> _completePairedSessionOnChannel({
    required BinaryFrameChannel channel,
    required NoisePublicKey hostPublicKey,
    required bool revocationNotice,
    required Duration Function() remainingTimeout,
    required _AttemptCancelSignal cancel,
  }) async {
    if (cancel.isCancelled || _closed) {
      await channel.close(WebSocketStatus.normalClosure, 'attempt cancelled');
      throw const SecureLinkException(
        SecureLinkErrorCode.closed,
        'Connect attempt cancelled.',
      );
    }

    var handedOff = false;
    cancel.onCancel(() {
      if (!handedOff) {
        unawaited(
          channel
              .close(WebSocketStatus.normalClosure, 'superseded')
              .catchError((Object _) {}),
        );
      }
    });

    final msg0 = NoiseMsg0PayloadDeviceConnect(
      revocationNotice: revocationNotice ? true : null,
    );
    final msg0Bytes = utf8.encode(jsonEncode(msg0.toJson()));

    NoiseFramedSession? session;
    try {
      final (
        framedSession,
        msg1Plaintext,
      ) = await NoiseFramedSession.handshakeInitiator(
        channel: channel,
        localKeyPair: localKeyPair,
        remotePublicKey: hostPublicKey,
        msg0Payload: msg0Bytes,
        prologue: prologue,
        role: role,
        stepTimeout: remainingTimeout(),
      );
      session = framedSession;

      _checkMsg1Revocation(msg1Plaintext);

      final welcome = await _exchangeHelloWelcome(
        session,
        stepTimeout: remainingTimeout(),
      );
      handedOff = true;
      return _EstablishedSession(session: session, welcome: welcome);
    } catch (_) {
      handedOff = true;
      if (session != null) {
        await session.close();
      } else {
        await channel.close();
      }
      rethrow;
    }
  }

  Future<HandshakeControlFrameSessionWelcome> _exchangeHelloWelcome(
    NoiseFramedSession session, {
    Duration? stepTimeout,
  }) async {
    final hello = HandshakeControlFrameSessionHello(
      minVersion: minProtocolVersion,
      maxVersion: maxProtocolVersion,
      role: role,
      capabilities: capabilities,
    );
    await session.sendJson(hello.toJson());

    final response = await session.nextHandshakeControlFrame(
      timeout: stepTimeout ?? handshakeStepTimeout,
    );
    if (response is HandshakeControlFrameSessionWelcome) {
      return response;
    }
    if (response is HandshakeControlFrameSessionIncompatible) {
      throw SecureLinkException(
        SecureLinkErrorCode.incompatible,
        'Protocol version incompatible: host supports v${response.minVersion}..v${response.maxVersion}.',
        minVersion: response.minVersion,
        maxVersion: response.maxVersion,
      );
    }
    if (response is HandshakeControlFrameDeviceRevoked) {
      throw const SecureLinkException(
        SecureLinkErrorCode.revoked,
        'Device access has been revoked by the host.',
      );
    }
    if (response is HandshakeControlFrameDeviceRejected) {
      throw SecureLinkException(
        SecureLinkErrorCode.rejected,
        response.reason ?? 'Host rejected session.',
      );
    }
    throw SecureLinkException(
      SecureLinkErrorCode.protocolError,
      'Expected session.welcome during hello stage, got "${response.type}".',
    );
  }

  void _activateSession(
    NoiseFramedSession newSession, {
    required HandshakeControlFrameSessionWelcome welcome,
    HandshakeControlFrameDeviceApproved? approval,
  }) {
    _ensureIncomingControllerOpen();
    final previous = _activeSession;
    if (previous != null) {
      // Detach first so closing the superseded channel never emits disconnected.
      previous.detachMessageSink();
    }
    _activeSession = newSession;

    newSession.attachMessageSink(
      onMessage: (bytes) {
        if (!identical(_activeSession, newSession) || _closed) {
          return;
        }
        if (_isLiveDeviceRevokedFrame(bytes)) {
          _handleActiveSessionRevoked();
          return;
        }
        if (!_incomingMessagesController.isClosed) {
          _incomingMessagesController.add(bytes);
        }
      },
      onError: (Object err, StackTrace st) {
        if (!identical(_activeSession, newSession) || _closed) {
          return;
        }
        _handleActiveSessionClosed(reason: 'transport error', error: err);
      },
      onDone: () {
        if (!identical(_activeSession, newSession) || _closed) {
          return;
        }
        _handleActiveSessionClosed(reason: 'remote closed');
      },
    );

    _emitState(
      SecureLinkState(
        status: SecureLinkStatus.ready,
        handshakeStage: HandshakeStage.ready,
        activeChannel: newSession.channel,
        verificationCode: newSession.verificationCode,
        approval: approval ?? _state.approval,
        welcome: welcome,
      ),
    );

    if (previous != null) {
      unawaited(() async {
        await previous.drainOutbound();
        await previous.close(WebSocketStatus.normalClosure, 'hot switched');
      }());
    }
  }

  bool _isLiveDeviceRevokedFrame(Uint8List bytes) {
    // Fast-path: normal RPC responses/events can be large; `{"type":"device.revoked"}` is tiny.
    if (bytes.length > 256) {
      return false;
    }
    try {
      final decoded = jsonDecode(utf8.decode(bytes));
      if (decoded is! Map<String, Object?> || decoded.containsKey('jsonrpc')) {
        return false;
      }
      return HandshakeControlFrame.fromJson(decoded)
          is HandshakeControlFrameDeviceRevoked;
    } catch (_) {
      return false;
    }
  }

  void _handleActiveSessionRevoked() {
    if (_closed) {
      return;
    }
    final session = _activeSession;
    _activeSession = null;
    if (session != null) {
      session.detachMessageSink();
      unawaited(
        session.close(WebSocketStatus.policyViolation, 'device revoked'),
      );
    }
    _emitState(
      const SecureLinkState(
        status: SecureLinkStatus.revoked,
        disconnectReason: 'Device access has been revoked by the host.',
        error: SecureLinkException(
          SecureLinkErrorCode.revoked,
          'Device access has been revoked by the host.',
        ),
      ),
    );
    if (!_incomingMessagesController.isClosed) {
      unawaited(_incomingMessagesController.close());
    }
  }

  void _handleActiveSessionClosed({required String reason, Object? error}) {
    if (_closed) {
      return;
    }
    final session = _activeSession;
    _activeSession = null;
    if (session != null) {
      session.detachMessageSink();
      unawaited(session.close());
    }
    _emitState(
      SecureLinkState.disconnected(disconnectReason: reason, error: error),
    );
    if (!_incomingMessagesController.isClosed) {
      unawaited(_incomingMessagesController.close());
    }
  }

  void _mergeWelcomeLanAddresses(List<String> incoming) {
    if (incoming.isEmpty) {
      return;
    }
    final merged = <String>[];
    final seen = <String>{};
    for (final raw in incoming) {
      try {
        final normalized = validateLanWebSocketUrl(raw).toString();
        if (seen.add(normalized)) {
          merged.add(normalized);
        }
      } on RelayUrlException {
        // Ignore invalid LAN URLs from welcome.
      }
    }
    if (merged.isNotEmpty) {
      _cachedLanAddresses = merged;
    }
  }

  void _emitTerminalOrDisconnectedError(Object err) {
    if (_closed) {
      return;
    }
    if (err is SecureLinkException) {
      if (err.code == SecureLinkErrorCode.revoked) {
        _emitState(
          SecureLinkState(
            status: SecureLinkStatus.revoked,
            disconnectReason: err.message,
            error: err,
          ),
        );
        return;
      }
      if (err.code == SecureLinkErrorCode.incompatible) {
        _emitState(
          SecureLinkState(
            status: SecureLinkStatus.incompatible,
            incompatibleMinVersion: err.minVersion,
            incompatibleMaxVersion: err.maxVersion,
            disconnectReason: err.message,
            error: err,
          ),
        );
        return;
      }
    }
    _emitState(
      SecureLinkState.disconnected(
        disconnectReason: err.toString(),
        error: err,
      ),
    );
  }

  void _emitState(SecureLinkState next) {
    _state = next;
    if (!_statesController.isClosed) {
      _statesController.add(next);
    }
  }

  void _ensureIncomingControllerOpen() {
    if (!_closed && _incomingMessagesController.isClosed) {
      _incomingMessagesController = StreamController<Uint8List>.broadcast();
    }
  }

  void _ensureNotClosed() {
    if (_closed) {
      throw const SecureLinkException(
        SecureLinkErrorCode.closed,
        'SecureLink has been closed.',
      );
    }
  }

  void _checkMsg1Revocation(Uint8List msg1Plaintext) {
    if (msg1Plaintext.isEmpty) {
      return;
    }
    final map = _decodeJsonObject(msg1Plaintext);
    final payload = NoiseMsg1Payload.fromJson(map);
    if (payload is NoiseMsg1PayloadDeviceRevoked) {
      throw const SecureLinkException(
        SecureLinkErrorCode.revoked,
        'Device access has been revoked by the host.',
      );
    }
  }

  SecureLinkException _wrapConnectFailure(Object? err) {
    if (err is SecureLinkException) {
      return err;
    }
    return SecureLinkException(
      SecureLinkErrorCode.connectionFailed,
      'All LAN and Relay connection attempts failed: $err',
      cause: err,
    );
  }
}

Map<String, Object?> _decodeJsonObject(Uint8List bytes) {
  try {
    final decoded = jsonDecode(utf8.decode(bytes));
    if (decoded is! Map<String, Object?>) {
      throw const FormatException('Expected JSON object frame.');
    }
    return decoded;
  } catch (err) {
    throw SecureLinkException(
      SecureLinkErrorCode.protocolError,
      'Invalid JSON control frame payload: $err',
      cause: err,
    );
  }
}
