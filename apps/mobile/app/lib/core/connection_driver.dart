import 'dart:async';

import 'package:pigcode_transport/pigcode_transport.dart';

/// Handle for a live `relay.watch` host online-status subscription.
abstract interface class RelayWatchHandle {
  RelayHostStatusUpdate get currentStatus;

  Stream<RelayHostStatusUpdate> get updates;

  Future<void> get done;

  Future<void> close();
}

/// Production [RelayWatchHandle] wrapping [RelayStatusWatcher].
final class _RelayStatusWatcherHandle implements RelayWatchHandle {
  _RelayStatusWatcherHandle(this._watcher);

  final RelayStatusWatcher _watcher;

  @override
  RelayHostStatusUpdate get currentStatus => _watcher.currentStatus;

  @override
  Stream<RelayHostStatusUpdate> get updates => _watcher.updates;

  @override
  Future<void> get done => _watcher.done;

  @override
  Future<void> close() => _watcher.close();
}

/// Abstract connection driver wrapping [SecureLink] lifecycle operations so
/// state machines and widget tests can inject deterministic fakes backed by
/// `FakeRpcTransport` while production runs real Noise IK / LAN / Relay links.
abstract interface class HostConnectionDriver {
  SecureLinkState get state;

  Stream<SecureLinkState> get states;

  RpcTransport get rpcTransport;

  List<String> get cachedLanAddresses;

  Future<HandshakeControlFrameSessionWelcome> pairMobile({
    required MobilePairPayload payload,
    required String deviceName,
    required DevicePlatform platform,
    void Function(String verificationCode)? onVerificationCode,
    int? nowMs,
  });

  Future<HandshakeControlFrameSessionWelcome> updateRelayMobile({
    required MobilePairPayload payload,
    required String deviceName,
    required DevicePlatform platform,
    void Function(String verificationCode)? onVerificationCode,
    int? nowMs,
  });

  Future<HandshakeControlFrameSessionWelcome> connect({
    required NoisePublicKey hostPublicKey,
    String? relayUrl,
    String? relayToken,
    List<String> lanAddresses = const <String>[],
    bool revocationNotice = true,
  });

  Future<bool> tryHotSwitchToLan({List<String>? lanAddresses});

  Future<void> close([String? reason]);
}

/// Factory creating [HostConnectionDriver] instances and `relay.watch` handles.
abstract interface class HostConnectionDriverFactory {
  HostConnectionDriver createDriver({
    required NoiseStaticKeyPair localKeyPair,
    bool allowInsecureLoopback = false,
  });

  Future<RelayWatchHandle> watchHostStatus({
    required String relayUrl,
    required String relayToken,
    required HostId hostId,
    bool allowInsecureLoopback = false,
  });
}

/// Production [HostConnectionDriver] powered by [SecureLink].
final class SecureLinkConnectionDriver implements HostConnectionDriver {
  SecureLinkConnectionDriver(this._link);

  final SecureLink _link;

  @override
  SecureLinkState get state => _link.state;

  @override
  Stream<SecureLinkState> get states => _link.states;

  @override
  RpcTransport get rpcTransport => _link;

  @override
  List<String> get cachedLanAddresses => _link.cachedLanAddresses;

  @override
  Future<HandshakeControlFrameSessionWelcome> pairMobile({
    required MobilePairPayload payload,
    required String deviceName,
    required DevicePlatform platform,
    void Function(String verificationCode)? onVerificationCode,
    int? nowMs,
  }) {
    return _link.pairMobile(
      payload: payload,
      deviceName: deviceName,
      platform: platform,
      onVerificationCode: onVerificationCode,
      nowMs: nowMs,
    );
  }

  @override
  Future<HandshakeControlFrameSessionWelcome> updateRelayMobile({
    required MobilePairPayload payload,
    required String deviceName,
    required DevicePlatform platform,
    void Function(String verificationCode)? onVerificationCode,
    int? nowMs,
  }) {
    return _link.updateRelayMobile(
      payload: payload,
      deviceName: deviceName,
      platform: platform,
      onVerificationCode: onVerificationCode,
      nowMs: nowMs,
    );
  }

  @override
  Future<HandshakeControlFrameSessionWelcome> connect({
    required NoisePublicKey hostPublicKey,
    String? relayUrl,
    String? relayToken,
    List<String> lanAddresses = const <String>[],
    bool revocationNotice = true,
  }) {
    return _link.connect(
      hostPublicKey: hostPublicKey,
      relayUrl: relayUrl,
      relayToken: relayToken,
      lanAddresses: lanAddresses,
      revocationNotice: revocationNotice,
    );
  }

  @override
  Future<bool> tryHotSwitchToLan({List<String>? lanAddresses}) {
    return _link.tryHotSwitchToLan(lanAddresses: lanAddresses);
  }

  @override
  Future<void> close([String? reason]) => _link.close(reason);
}

/// Production factory building real [SecureLink] and [RelayClient] sessions.
final class SecureLinkDriverFactory implements HostConnectionDriverFactory {
  const SecureLinkDriverFactory();

  @override
  HostConnectionDriver createDriver({
    required NoiseStaticKeyPair localKeyPair,
    bool allowInsecureLoopback = false,
  }) {
    final relayClient = RelayClient(
      allowInsecureLoopback: allowInsecureLoopback,
    );
    final link = SecureLink(
      localKeyPair: localKeyPair,
      role: DeviceRole.mobile,
      relayClient: relayClient,
    );
    return SecureLinkConnectionDriver(link);
  }

  @override
  Future<RelayWatchHandle> watchHostStatus({
    required String relayUrl,
    required String relayToken,
    required HostId hostId,
    bool allowInsecureLoopback = false,
  }) async {
    final client = RelayClient(allowInsecureLoopback: allowInsecureLoopback);
    final watcher = await client.watchHostStatus(
      relayUrl: relayUrl,
      relayToken: relayToken,
      hostId: hostId,
    );
    return _RelayStatusWatcherHandle(watcher);
  }
}
