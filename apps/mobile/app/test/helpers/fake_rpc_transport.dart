import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:pigcode_mobile/core/apns_bridge.dart';
import 'package:pigcode_mobile/core/connection_driver.dart';
import 'package:pigcode_mobile/core/image_attachment_picker.dart';
import 'package:pigcode_mobile/core/secure_store.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

/// In-memory [KeyValueSecureStore] fake for unit and widget tests.
final class InMemorySecureStore implements KeyValueSecureStore {
  InMemorySecureStore([Map<String, String>? initial])
    : data = Map<String, String>.of(initial ?? const <String, String>{});

  final Map<String, String> data;

  @override
  Future<String?> read(String key) async => data[key];

  @override
  Future<void> write(String key, String value) async {
    data[key] = value;
  }

  @override
  Future<void> delete(String key) async {
    data.remove(key);
  }
}

/// Programmable in-memory [RpcTransport] test double capturing JSON-RPC 2.0
/// requests and injecting deterministic responses and server notifications.
final class FakeRpcTransport implements RpcTransport {
  FakeRpcTransport({bool syncDelivery = false})
    : _incoming = StreamController<Uint8List>.broadcast(sync: syncDelivery);

  final StreamController<Uint8List> _incoming;
  final List<RpcRequest> sentRequests = <RpcRequest>[];
  FutureOr<void> Function(RpcRequest request, FakeRpcTransport transport)?
  onRequest;
  bool _closed = false;

  @override
  Stream<Uint8List> get incomingMessages => _incoming.stream;

  @override
  bool get isClosed => _closed;

  @override
  Future<void> sendMessage(Uint8List payload) async {
    if (_closed) {
      throw StateError('FakeRpcTransport is closed.');
    }
    final map = jsonDecode(utf8.decode(payload)) as Map<String, Object?>;
    final request = RpcRequest.fromJson(map);
    sentRequests.add(request);
    final handler = onRequest;
    if (handler != null) {
      await handler(request, this);
    }
  }

  void respondSuccess(String requestId, Object? result) {
    deliverMessage(RpcSuccess(id: requestId, result: result));
  }

  void respondFailure(
    String requestId, {
    required ErrorCode code,
    required String message,
    bool retryable = false,
    Object? details,
  }) {
    deliverMessage(
      RpcFailure(
        id: requestId,
        error: RpcError(
          code: code,
          message: message,
          retryable: retryable,
          details: details,
        ),
      ),
    );
  }

  void deliverNotification(String method, Map<String, Object?> params) {
    deliverMessage(RpcNotification(method: method, params: params));
  }

  void deliverTerminalOutput({
    required String sessionId,
    required int seq,
    required String data,
  }) {
    deliverNotification(
      RpcNotifications.terminalOutput,
      TerminalOutputNotification(
        sessionId: sessionId,
        seq: seq,
        data: data,
      ).toJson(),
    );
  }

  void deliverTerminalExit({required String sessionId, int? exitCode}) {
    deliverNotification(
      RpcNotifications.terminalExit,
      TerminalExitNotification(
        sessionId: sessionId,
        exitCode: exitCode,
      ).toJson(),
    );
  }

  void deliverMessage(RpcMessage message) {
    if (_closed || _incoming.isClosed) {
      return;
    }
    _incoming.add(
      Uint8List.fromList(utf8.encode(jsonEncode(message.toJson()))),
    );
  }

  void simulateDisconnect() {
    if (_closed) {
      return;
    }
    _closed = true;
    if (!_incoming.isClosed) {
      unawaited(_incoming.close());
    }
  }

  @override
  Future<void> close() async {
    simulateDisconnect();
  }
}

/// Controllable in-memory `relay.watch` handle for host availability tests.
final class FakeRelayWatchHandle implements RelayWatchHandle {
  FakeRelayWatchHandle(RelayHostStatusUpdate initial) : _current = initial;

  RelayHostStatusUpdate _current;
  final StreamController<RelayHostStatusUpdate> _updates =
      StreamController<RelayHostStatusUpdate>.broadcast();
  final Completer<void> _done = Completer<void>();
  bool closed = false;

  @override
  RelayHostStatusUpdate get currentStatus => _current;

  @override
  Stream<RelayHostStatusUpdate> get updates => _updates.stream;

  @override
  Future<void> get done => _done.future;

  void emitStatus(RelayHostStatusState state, {int? lastOnlineAt}) {
    if (closed || _updates.isClosed) {
      return;
    }
    final next = RelayHostStatusUpdate(
      hostId: _current.hostId,
      state: state,
      lastOnlineAt: lastOnlineAt,
    );
    _current = next;
    _updates.add(next);
  }

  @override
  Future<void> close() async {
    if (closed) {
      return;
    }
    closed = true;
    if (!_updates.isClosed) {
      await _updates.close();
    }
    if (!_done.isCompleted) {
      _done.complete();
    }
  }
}

/// Deterministic in-memory [HostConnectionDriver] backed by [FakeRpcTransport].
final class FakeHostConnectionDriver implements HostConnectionDriver {
  FakeHostConnectionDriver({
    required this.transport,
    this.verificationCode = '042719',
    this.relayRevision = 'rev-001',
    this.connectChannel = TransportChannel.lan,
    this.welcomeLanAddresses = const <String>['ws://192.168.1.20:39871/ws'],
    this.welcomeRuntime = 'pigcode-host 0.1.0',
    this.deviceId =
        'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
    this.pairingGate,
    this.connectGate,
    this.closeGate,
    this.connectError,
    this.hotSwitchLanResult = true,
  });

  final FakeRpcTransport transport;
  final String verificationCode;
  final String relayRevision;
  final TransportChannel connectChannel;
  final List<String> welcomeLanAddresses;
  final String welcomeRuntime;
  final DeviceId deviceId;

  /// Optional completer allowing tests to pause pairing at `awaitingApproval`
  /// while asserting the 6-digit verification code in UI before approving/rejecting.
  final Completer<void>? pairingGate;

  /// Optional completer allowing tests to pause [connect] in flight to test
  /// disconnect / host-switch race cancellation.
  final Completer<void>? connectGate;

  /// Optional completer allowing tests to pause [close] in flight to test
  /// teardown/cancellation races (e.g. pairing cancellation during promotion).
  final Completer<void>? closeGate;

  /// Optional exception thrown when [connect] is invoked (e.g. revoked/offline).
  final Object? connectError;

  final bool hotSwitchLanResult;

  final StreamController<SecureLinkState> _states =
      StreamController<SecureLinkState>.broadcast();
  SecureLinkState _state = const SecureLinkState.disconnected();
  List<String> _cachedLanAddresses = const <String>[];
  bool closed = false;
  int connectCalls = 0;
  int pairCalls = 0;
  int updateRelayCalls = 0;

  @override
  SecureLinkState get state => _state;

  @override
  Stream<SecureLinkState> get states => _states.stream;

  @override
  RpcTransport get rpcTransport => transport;

  @override
  List<String> get cachedLanAddresses =>
      List<String>.unmodifiable(_cachedLanAddresses);

  void emitState(SecureLinkState next) {
    _state = next;
    if (!_states.isClosed) {
      _states.add(next);
    }
  }

  void simulateDisconnect([String reason = 'remote closed']) {
    transport.simulateDisconnect();
    emitState(SecureLinkState.disconnected(disconnectReason: reason));
  }

  void simulateRevoked() {
    transport.simulateDisconnect();
    emitState(
      const SecureLinkState(
        status: SecureLinkStatus.revoked,
        disconnectReason: 'Device access has been revoked by the host.',
      ),
    );
  }

  @override
  Future<HandshakeControlFrameSessionWelcome> pairMobile({
    required MobilePairPayload payload,
    required String deviceName,
    required DevicePlatform platform,
    void Function(String verificationCode)? onVerificationCode,
    int? nowMs,
  }) async {
    pairCalls += 1;
    return _performPairing(
      payload: payload,
      onVerificationCode: onVerificationCode,
    );
  }

  @override
  Future<HandshakeControlFrameSessionWelcome> updateRelayMobile({
    required MobilePairPayload payload,
    required String deviceName,
    required DevicePlatform platform,
    void Function(String verificationCode)? onVerificationCode,
    int? nowMs,
  }) async {
    updateRelayCalls += 1;
    return _performPairing(
      payload: payload,
      onVerificationCode: onVerificationCode,
    );
  }

  Future<HandshakeControlFrameSessionWelcome> _performPairing({
    required MobilePairPayload payload,
    void Function(String verificationCode)? onVerificationCode,
  }) async {
    emitState(
      const SecureLinkState(
        status: SecureLinkStatus.connecting,
        handshakeStage: HandshakeStage.handshake,
        activeChannel: TransportChannel.relay,
      ),
    );
    onVerificationCode?.call(verificationCode);
    emitState(
      SecureLinkState(
        status: SecureLinkStatus.awaitingApproval,
        handshakeStage: HandshakeStage.approval,
        activeChannel: TransportChannel.relay,
        verificationCode: verificationCode,
      ),
    );

    if (pairingGate != null) {
      await pairingGate!.future;
    }
    if (closed) {
      throw const SecureLinkException(
        SecureLinkErrorCode.closed,
        'Pairing closed.',
      );
    }

    final hostKey = NoisePublicKey.fromBase64Url(payload.hostKey);
    final hostId = await hostKey.fingerprintHex();
    final approval = HandshakeControlFrameDeviceApproved(
      hostId: hostId,
      hostName: payload.hostName,
      relayRevision: relayRevision,
    );
    emitState(
      SecureLinkState(
        status: SecureLinkStatus.connecting,
        handshakeStage: HandshakeStage.hello,
        activeChannel: TransportChannel.relay,
        verificationCode: verificationCode,
        approval: approval,
      ),
    );

    final welcome = HandshakeControlFrameSessionWelcome(
      version: ProtocolConstants.protocolVersion,
      hostId: hostId,
      hostName: payload.hostName,
      deviceId: deviceId,
      runtime: welcomeRuntime,
      role: DeviceRole.mobile,
      lanAddresses: welcomeLanAddresses,
    );
    _cachedLanAddresses = List<String>.of(welcomeLanAddresses);
    emitState(
      SecureLinkState(
        status: SecureLinkStatus.ready,
        handshakeStage: HandshakeStage.ready,
        activeChannel: TransportChannel.relay,
        verificationCode: verificationCode,
        approval: approval,
        welcome: welcome,
      ),
    );
    return welcome;
  }

  @override
  Future<HandshakeControlFrameSessionWelcome> connect({
    required NoisePublicKey hostPublicKey,
    String? relayUrl,
    String? relayToken,
    List<String> lanAddresses = const <String>[],
    bool revocationNotice = true,
  }) async {
    connectCalls += 1;
    emitState(
      SecureLinkState(
        status: SecureLinkStatus.connecting,
        handshakeStage: HandshakeStage.handshake,
        activeChannel: connectChannel,
      ),
    );
    if (connectGate != null) {
      await connectGate!.future;
    }
    if (connectError != null) {
      final err = connectError!;
      if (err is SecureLinkException &&
          err.code == SecureLinkErrorCode.revoked) {
        emitState(
          SecureLinkState(
            status: SecureLinkStatus.revoked,
            disconnectReason: err.message,
            error: err,
          ),
        );
      } else {
        emitState(
          SecureLinkState.disconnected(
            disconnectReason: err.toString(),
            error: err,
          ),
        );
      }
      throw err;
    }

    final hostId = await hostPublicKey.fingerprintHex();
    final welcome = HandshakeControlFrameSessionWelcome(
      version: ProtocolConstants.protocolVersion,
      hostId: hostId,
      hostName: '测试主机',
      deviceId: deviceId,
      runtime: welcomeRuntime,
      role: DeviceRole.mobile,
      lanAddresses: welcomeLanAddresses,
    );
    _cachedLanAddresses = List<String>.of(welcomeLanAddresses);
    emitState(
      SecureLinkState(
        status: SecureLinkStatus.ready,
        handshakeStage: HandshakeStage.ready,
        activeChannel: connectChannel,
        welcome: welcome,
      ),
    );
    return welcome;
  }

  @override
  Future<bool> tryHotSwitchToLan({List<String>? lanAddresses}) async {
    if (!hotSwitchLanResult) {
      return false;
    }
    emitState(
      SecureLinkState(
        status: SecureLinkStatus.ready,
        handshakeStage: HandshakeStage.ready,
        activeChannel: TransportChannel.lan,
        verificationCode: _state.verificationCode,
        approval: _state.approval,
        welcome: _state.welcome,
      ),
    );
    return true;
  }

  @override
  Future<void> close([String? reason]) async {
    if (closed) {
      return;
    }
    closed = true;
    if (closeGate != null) {
      await closeGate!.future;
    }
    await transport.close();
    if (!_states.isClosed) {
      await _states.close();
    }
  }
}

/// Injectable [HostConnectionDriverFactory] dispensing scripted drivers & watchers.
final class FakeHostConnectionDriverFactory
    implements HostConnectionDriverFactory {
  FakeHostConnectionDriverFactory({
    required this.driverBuilder,
    this.watcherBuilder,
    this.asyncWatcherBuilder,
  });

  final FakeHostConnectionDriver Function(int index) driverBuilder;
  final FakeRelayWatchHandle Function(HostId hostId)? watcherBuilder;
  final Future<FakeRelayWatchHandle> Function(
    String relayUrl,
    String relayToken,
    HostId hostId,
  )?
  asyncWatcherBuilder;

  final List<FakeHostConnectionDriver> createdDrivers =
      <FakeHostConnectionDriver>[];
  final Map<HostId, FakeRelayWatchHandle> watchers =
      <HostId, FakeRelayWatchHandle>{};

  @override
  HostConnectionDriver createDriver({
    required NoiseStaticKeyPair localKeyPair,
    bool allowInsecureLoopback = false,
  }) {
    final driver = driverBuilder(createdDrivers.length);
    createdDrivers.add(driver);
    return driver;
  }

  @override
  Future<RelayWatchHandle> watchHostStatus({
    required String relayUrl,
    required String relayToken,
    required HostId hostId,
    bool allowInsecureLoopback = false,
  }) async {
    final handle = asyncWatcherBuilder != null
        ? await asyncWatcherBuilder!(relayUrl, relayToken, hostId)
        : (watcherBuilder?.call(hostId) ??
              FakeRelayWatchHandle(
                RelayHostStatusUpdate(
                  hostId: hostId,
                  state: RelayHostStatusState.online,
                  lastOnlineAt: 1796023000000,
                ),
              ));
    watchers[hostId] = handle;
    return handle;
  }
}

/// Valid minimal 1×1 transparent PNG payload for deterministic widget image tests.
final Uint8List validTestPngBytes = base64Decode(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==',
);

/// Deterministic [ImageAttachmentPicker] fake returning scripted image batches.
final class FakeImageAttachmentPicker implements ImageAttachmentPicker {
  FakeImageAttachmentPicker({
    List<List<PickedImageAttachment>>? scriptedBatches,
  }) : _batches = List<List<PickedImageAttachment>>.of(
         scriptedBatches ?? const <List<PickedImageAttachment>>[],
       );

  final List<List<PickedImageAttachment>> _batches;
  final List<({ImageAttachmentPickSource source, int maxRemaining})> calls =
      <({ImageAttachmentPickSource source, int maxRemaining})>[];

  void enqueue(List<PickedImageAttachment> batch) {
    _batches.add(batch);
  }

  @override
  Future<List<PickedImageAttachment>> pickImages({
    required ImageAttachmentPickSource source,
    required int maxRemaining,
  }) async {
    calls.add((source: source, maxRemaining: maxRemaining));
    if (_batches.isEmpty) {
      return const <PickedImageAttachment>[];
    }
    return _batches.removeAt(0);
  }
}

/// Deterministic [ApnsPlatformBridge] fake for APNs registration & deep-link tests.
final class FakeApnsPlatformBridge implements ApnsPlatformBridge {
  FakeApnsPlatformBridge({
    this.isSupported = true,
    this.grantPermission = true,
    this.environment = RelayApnsEnvironment.sandbox,
    this.bundleId = 'com.pigcode.mobile',
    this.cachedToken,
    this.initialTap,
    this.unsupportedMessage,
  });

  @override
  bool isSupported;
  bool grantPermission;
  RelayApnsEnvironment environment;
  String? bundleId;
  String? cachedToken;
  ApnsNotificationTap? initialTap;
  String? unsupportedMessage;

  int requestPermissionCalls = 0;
  int refreshRegistrationCalls = 0;
  int unregisterCalls = 0;
  void Function(FakeApnsPlatformBridge bridge)? onRefreshRegistration;

  final StreamController<ApnsTokenEvent> _tokenController =
      StreamController<ApnsTokenEvent>.broadcast();
  final StreamController<String> _errorController =
      StreamController<String>.broadcast();
  final StreamController<ApnsNotificationTap> _tapController =
      StreamController<ApnsNotificationTap>.broadcast();

  @override
  Stream<ApnsTokenEvent> get tokenUpdates => _tokenController.stream;

  @override
  Stream<String> get registrationErrors => _errorController.stream;

  @override
  Stream<ApnsNotificationTap> get notificationTaps => _tapController.stream;

  void emitToken(
    String deviceToken, {
    RelayApnsEnvironment? environment,
    String? bundleId,
  }) {
    cachedToken = deviceToken;
    if (!_tokenController.isClosed) {
      _tokenController.add(
        ApnsTokenEvent(
          deviceToken: deviceToken,
          environment: environment ?? this.environment,
          bundleId: bundleId ?? this.bundleId,
        ),
      );
    }
  }

  void emitRegistrationError(String message) {
    if (!_errorController.isClosed) {
      _errorController.add(message);
    }
  }

  void emitNotificationTap(ApnsNotificationTap tap) {
    if (!_tapController.isClosed) {
      _tapController.add(tap);
    }
  }

  @override
  Future<ApnsPermissionResult> requestPermissionAndRegister() async {
    requestPermissionCalls += 1;
    if (!isSupported) {
      return ApnsPermissionResult(
        granted: false,
        supported: false,
        environment: environment,
        bundleId: bundleId,
        message: unsupportedMessage ?? '当前设备暂不支持 APNs 离线推送。',
      );
    }
    return ApnsPermissionResult(
      granted: grantPermission,
      supported: true,
      environment: environment,
      bundleId: bundleId,
      cachedToken: grantPermission ? cachedToken : null,
    );
  }

  @override
  Future<ApnsPermissionResult> refreshRegistrationIfAuthorized() async {
    refreshRegistrationCalls += 1;
    onRefreshRegistration?.call(this);
    if (!isSupported) {
      return ApnsPermissionResult(
        granted: false,
        supported: false,
        environment: environment,
        bundleId: bundleId,
      );
    }
    return ApnsPermissionResult(
      granted: grantPermission,
      supported: true,
      environment: environment,
      bundleId: bundleId,
      cachedToken: grantPermission ? cachedToken : null,
    );
  }

  @override
  Future<void> unregister() async {
    unregisterCalls += 1;
    cachedToken = null;
  }

  @override
  Future<ApnsNotificationTap?> getInitialNotificationTap() async {
    final tap = initialTap;
    initialTap = null;
    return tap;
  }

  @override
  void dispose() {
    unawaited(_tokenController.close());
    unawaited(_errorController.close());
    unawaited(_tapController.close());
  }
}
