import 'dart:async';
import 'dart:math';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../core/connection_driver.dart';
import '../core/formatters.dart';
import 'providers.dart';

/// High-level online status light shown across Host and Thread headers.
enum ConnectionBadge {
  lan('直连 LAN'),
  relay('经中继'),
  connecting('连接中'),
  awaitingApproval('审批中'),
  revoked('已撤销'),
  incompatible('不兼容'),
  offline('离线');

  const ConnectionBadge(this.label);

  final String label;
}

/// Lifecycle stages of an interactive pairing or relay-update flow.
enum PairingStageStatus {
  idle,
  connecting,
  awaitingApproval,
  completing,
  saving,
  succeeded,
  failed,
  cancelled,
}

/// Immutable state describing the active 5-stage pairing or relay-update flow.
final class PairingSessionState {
  const PairingSessionState({
    this.stage = PairingStageStatus.idle,
    this.isRelayUpdate = false,
    this.targetHostId,
    this.hostName,
    this.relayUrl,
    this.verificationCode,
    this.expiresAtMs,
    this.errorMessage,
  });

  final PairingStageStatus stage;
  final bool isRelayUpdate;
  final HostId? targetHostId;
  final String? hostName;
  final String? relayUrl;
  final String? verificationCode;
  final int? expiresAtMs;
  final String? errorMessage;

  bool get isSaving => stage == PairingStageStatus.saving;

  bool get isBusy =>
      stage == PairingStageStatus.connecting ||
      stage == PairingStageStatus.awaitingApproval ||
      stage == PairingStageStatus.completing ||
      isSaving;

  PairingSessionState copyWith({
    PairingStageStatus? stage,
    bool? isRelayUpdate,
    HostId? targetHostId,
    String? hostName,
    String? relayUrl,
    String? verificationCode,
    bool clearVerificationCode = false,
    int? expiresAtMs,
    String? errorMessage,
    bool clearErrorMessage = false,
  }) {
    return PairingSessionState(
      stage: stage ?? this.stage,
      isRelayUpdate: isRelayUpdate ?? this.isRelayUpdate,
      targetHostId: targetHostId ?? this.targetHostId,
      hostName: hostName ?? this.hostName,
      relayUrl: relayUrl ?? this.relayUrl,
      verificationCode: clearVerificationCode
          ? null
          : (verificationCode ?? this.verificationCode),
      expiresAtMs: expiresAtMs ?? this.expiresAtMs,
      errorMessage: clearErrorMessage
          ? null
          : (errorMessage ?? this.errorMessage),
    );
  }
}

/// Persistent user-facing notice emitted when a Host revokes this mobile device.
final class RevokedHostNotice {
  const RevokedHostNotice({
    required this.hostId,
    required this.hostName,
    required this.message,
  });

  final HostId hostId;
  final String hostName;
  final String message;
}

/// Immutable connection & status snapshot owned by [ConnectionNotifier].
final class HostConnectionState {
  const HostConnectionState({
    this.activeHostId,
    this.activeHostName,
    this.linkStatus = SecureLinkStatus.disconnected,
    this.activeChannel,
    this.welcome,
    this.hostStatus,
    this.rpcSessionId = 0,
    this.reconnectAttempt = 0,
    this.reconnecting = false,
    this.errorMessage,
    this.pairing = const PairingSessionState(),
    this.revokedNotice,
    this.hostRelayStatuses = const <HostId, RelayHostStatusUpdate>{},
  });

  final HostId? activeHostId;
  final String? activeHostName;
  final SecureLinkStatus linkStatus;
  final TransportChannel? activeChannel;
  final HandshakeControlFrameSessionWelcome? welcome;
  final HostStatusResult? hostStatus;
  final int rpcSessionId;
  final int reconnectAttempt;
  final bool reconnecting;
  final String? errorMessage;
  final PairingSessionState pairing;
  final RevokedHostNotice? revokedNotice;
  final Map<HostId, RelayHostStatusUpdate> hostRelayStatuses;

  bool get isReady => linkStatus == SecureLinkStatus.ready && rpcSessionId > 0;

  /// Canonical status badge for the active Host connection.
  ConnectionBadge get badge {
    if (pairing.stage == PairingStageStatus.awaitingApproval) {
      return ConnectionBadge.awaitingApproval;
    }
    return switch (linkStatus) {
      SecureLinkStatus.ready =>
        activeChannel == TransportChannel.lan
            ? ConnectionBadge.lan
            : ConnectionBadge.relay,
      SecureLinkStatus.connecting => ConnectionBadge.connecting,
      SecureLinkStatus.awaitingApproval => ConnectionBadge.awaitingApproval,
      SecureLinkStatus.revoked => ConnectionBadge.revoked,
      SecureLinkStatus.incompatible => ConnectionBadge.incompatible,
      SecureLinkStatus.disconnected => ConnectionBadge.offline,
    };
  }

  HostConnectionState copyWith({
    HostId? activeHostId,
    bool clearActiveHost = false,
    String? activeHostName,
    SecureLinkStatus? linkStatus,
    TransportChannel? activeChannel,
    bool clearActiveChannel = false,
    HandshakeControlFrameSessionWelcome? welcome,
    bool clearWelcome = false,
    HostStatusResult? hostStatus,
    bool clearHostStatus = false,
    int? rpcSessionId,
    int? reconnectAttempt,
    bool? reconnecting,
    String? errorMessage,
    bool clearErrorMessage = false,
    PairingSessionState? pairing,
    RevokedHostNotice? revokedNotice,
    bool clearRevokedNotice = false,
    Map<HostId, RelayHostStatusUpdate>? hostRelayStatuses,
  }) {
    return HostConnectionState(
      activeHostId: clearActiveHost
          ? null
          : (activeHostId ?? this.activeHostId),
      activeHostName: clearActiveHost
          ? null
          : (activeHostName ?? this.activeHostName),
      linkStatus: linkStatus ?? this.linkStatus,
      activeChannel: clearActiveChannel
          ? null
          : (activeChannel ?? this.activeChannel),
      welcome: clearWelcome ? null : (welcome ?? this.welcome),
      hostStatus: clearHostStatus ? null : (hostStatus ?? this.hostStatus),
      rpcSessionId: rpcSessionId ?? this.rpcSessionId,
      reconnectAttempt: reconnectAttempt ?? this.reconnectAttempt,
      reconnecting: reconnecting ?? this.reconnecting,
      errorMessage: clearErrorMessage
          ? null
          : (errorMessage ?? this.errorMessage),
      pairing: pairing ?? this.pairing,
      revokedNotice: clearRevokedNotice
          ? null
          : (revokedNotice ?? this.revokedNotice),
      hostRelayStatuses: hostRelayStatuses ?? this.hostRelayStatuses,
    );
  }
}

final class _WatcherEntry {
  _WatcherEntry({
    required this.relayUrl,
    required this.relayToken,
    required this.handle,
    required this.subscription,
  });

  final String relayUrl;
  final String relayToken;
  final RelayWatchHandle handle;
  final StreamSubscription<RelayHostStatusUpdate> subscription;
}

/// Manages 5-stage pairing, LAN race / Relay auto-reconnect, `relay.watch`
/// availability monitoring, `relay.acknowledge`, and `device.revoked` handling.
final class ConnectionNotifier extends Notifier<HostConnectionState> {
  HostConnectionDriver? _activeDriver;
  StreamSubscription<SecureLinkState>? _activeStateSub;
  PigcodeRpcClient? _rpcClient;
  int _nextRpcSessionId = 0;

  HostConnectionDriver? _pairingDriver;
  StreamSubscription<SecureLinkState>? _pairingStateSub;
  int _pairingGeneration = 0;
  bool _pairingCancelled = false;

  Timer? _reconnectTimer;
  int _connectGeneration = 0;
  ({HostId hostId, Object ticket, Future<bool> result})? _pendingConnect;
  bool _manualDisconnect = false;
  bool _disposed = false;

  final Map<HostId, _WatcherEntry> _watchers = <HostId, _WatcherEntry>{};
  final Set<HostId> _startingWatchers = <HostId>{};

  /// Live JSON-RPC 2.0 client when connected in `ready` state, or `null`.
  PigcodeRpcClient? get rpcClient => _rpcClient;

  @override
  HostConnectionState build() {
    _disposed = false;

    ref.listen<HostProfilesState>(hostProfilesProvider, (previous, next) {
      if (_disposed) {
        return;
      }
      if (next.initialized) {
        unawaited(_syncHostWatchers(next.hosts));
      }
      final activeId = state.activeHostId;
      if (activeId != null && next.findById(activeId) == null) {
        unawaited(disconnect());
      }
    });

    ref.onDispose(() {
      _disposed = true;
      _pendingConnect = null;
      _reconnectTimer?.cancel();
      _reconnectTimer = null;
      unawaited(_teardownActiveConnection(clearHost: false));
      unawaited(_teardownPairingDriver());
      unawaited(_closeAllWatchers());
    });

    return const HostConnectionState();
  }

  /// Initializes host profiles and begins watching paired host availability.
  /// Connects automatically to the previously selected non-revoked host if any.
  Future<void> bootstrap({bool autoConnect = true}) async {
    await ref.read(hostProfilesProvider.notifier).initialize();
    if (_disposed) {
      return;
    }
    final profiles = ref.read(hostProfilesProvider);
    unawaited(_syncHostWatchers(profiles.hosts));

    if (autoConnect) {
      final selected = profiles.selectedHost;
      if (selected != null && !selected.revoked) {
        unawaited(connectToHost(selected.hostId));
      }
    }
  }

  /// Parses raw QR / pasted JSON and executes the 5-stage mobile pairing flow.
  Future<HostProfile?> pairWithRawJson(
    String rawJson, {
    String? deviceName,
  }) async {
    if (state.pairing.isSaving) return null;
    final allowLoopback = ref.read(allowInsecureLoopbackProvider);
    final nowMs = ref.read(clockProvider)().millisecondsSinceEpoch;
    final MobilePairPayload payload;
    try {
      payload = parseMobilePairPayloadJson(
        rawJson,
        nowMs: nowMs,
        allowInsecureLoopback: allowLoopback,
      );
    } catch (err) {
      if (!_disposed) {
        state = state.copyWith(
          pairing: PairingSessionState(
            stage: PairingStageStatus.failed,
            errorMessage: describeError(err),
          ),
        );
      }
      return null;
    }
    return pairWithPayload(payload, deviceName: deviceName);
  }

  /// Executes 5-stage pairing (`handshake -> proof -> approval -> hello -> ready`)
  /// using an already-parsed [MobilePairPayload].
  Future<HostProfile?> pairWithPayload(
    MobilePairPayload payload, {
    String? deviceName,
  }) {
    return _runPairingFlow(
      payload: payload,
      isRelayUpdate: false,
      targetHostId: null,
      deviceName: deviceName,
    );
  }

  /// Parses raw QR / pasted JSON and updates an existing Host's relay config.
  Future<HostProfile?> updateRelayWithRawJson({
    required HostId hostId,
    required String rawJson,
    String? deviceName,
  }) async {
    if (state.pairing.isSaving) return null;
    final allowLoopback = ref.read(allowInsecureLoopbackProvider);
    final nowMs = ref.read(clockProvider)().millisecondsSinceEpoch;
    final MobilePairPayload payload;
    try {
      payload = parseMobilePairPayloadJson(
        rawJson,
        nowMs: nowMs,
        allowInsecureLoopback: allowLoopback,
      );
    } catch (err) {
      if (!_disposed) {
        state = state.copyWith(
          pairing: PairingSessionState(
            stage: PairingStageStatus.failed,
            isRelayUpdate: true,
            targetHostId: hostId,
            errorMessage: describeError(err),
          ),
        );
      }
      return null;
    }
    return _runPairingFlow(
      payload: payload,
      isRelayUpdate: true,
      targetHostId: hostId,
      deviceName: deviceName,
    );
  }

  Future<HostProfile?> _runPairingFlow({
    required MobilePairPayload payload,
    required bool isRelayUpdate,
    required HostId? targetHostId,
    String? deviceName,
  }) async {
    if (state.pairing.isSaving) return null;
    final pairingGen = ++_pairingGeneration;
    _pairingCancelled = false;
    await _teardownPairingDriver();
    if (_disposed || _pairingCancelled || pairingGen != _pairingGeneration) {
      return null;
    }

    final effectiveDeviceName =
        (deviceName != null && deviceName.trim().isNotEmpty)
        ? deviceName.trim()
        : ref.read(deviceNameProvider);
    final platform = ref.read(devicePlatformProvider);
    final allowLoopback = ref.read(allowInsecureLoopbackProvider);
    final nowMs = ref.read(clockProvider)().millisecondsSinceEpoch;

    if (isRelayUpdate && targetHostId != null) {
      final payloadHostId = await NoisePublicKey.fromBase64Url(
        payload.hostKey,
      ).fingerprintHex();
      if (_disposed || _pairingCancelled || pairingGen != _pairingGeneration) {
        return null;
      }
      if (payloadHostId != targetHostId) {
        state = state.copyWith(
          pairing: PairingSessionState(
            stage: PairingStageStatus.failed,
            isRelayUpdate: true,
            targetHostId: targetHostId,
            errorMessage: '二维码对应的主机与当前待更新中继的主机不一致。',
          ),
        );
        return null;
      }
    }

    if (!_disposed && pairingGen == _pairingGeneration) {
      state = state.copyWith(
        pairing: PairingSessionState(
          stage: PairingStageStatus.connecting,
          isRelayUpdate: isRelayUpdate,
          targetHostId: targetHostId,
          hostName: payload.hostName,
          relayUrl: payload.relayUrl,
          expiresAtMs: payload.expiresAt,
        ),
        clearErrorMessage: true,
      );
    }

    final NoiseStaticKeyPair keyPair;
    try {
      keyPair = await ref
          .read(hostProfilesProvider.notifier)
          .ensureDeviceKeyPair();
    } catch (_) {
      if (!_disposed && pairingGen == _pairingGeneration) {
        state = state.copyWith(
          pairing: state.pairing.copyWith(
            stage: PairingStageStatus.failed,
            errorMessage: '无法读取设备密钥，请解锁手机后重试。',
          ),
        );
      }
      return null;
    }
    if (_disposed || _pairingCancelled || pairingGen != _pairingGeneration) {
      return null;
    }

    final driver = ref
        .read(connectionDriverFactoryProvider)
        .createDriver(
          localKeyPair: keyPair,
          allowInsecureLoopback: allowLoopback,
        );
    _pairingDriver = driver;

    final stateSub = driver.states.listen((linkState) {
      if (_disposed || _pairingCancelled || pairingGen != _pairingGeneration) {
        return;
      }
      if (linkState.status == SecureLinkStatus.awaitingApproval ||
          (linkState.verificationCode != null &&
              linkState.handshakeStage == HandshakeStage.proof)) {
        state = state.copyWith(
          pairing: state.pairing.copyWith(
            stage: PairingStageStatus.awaitingApproval,
            verificationCode: linkState.verificationCode,
            clearErrorMessage: true,
          ),
        );
      } else if (linkState.handshakeStage == HandshakeStage.hello) {
        state = state.copyWith(
          pairing: state.pairing.copyWith(
            stage: PairingStageStatus.completing,
            verificationCode: linkState.verificationCode,
          ),
        );
      }
    });
    _pairingStateSub = stateSub;

    try {
      void handleCode(String code) {
        if (_disposed ||
            _pairingCancelled ||
            pairingGen != _pairingGeneration) {
          return;
        }
        state = state.copyWith(
          pairing: state.pairing.copyWith(
            stage: PairingStageStatus.awaitingApproval,
            verificationCode: code,
            clearErrorMessage: true,
          ),
        );
      }

      final welcome = isRelayUpdate
          ? await driver.updateRelayMobile(
              payload: payload,
              deviceName: effectiveDeviceName,
              platform: platform,
              onVerificationCode: handleCode,
              nowMs: nowMs,
            )
          : await driver.pairMobile(
              payload: payload,
              deviceName: effectiveDeviceName,
              platform: platform,
              onVerificationCode: handleCode,
              nowMs: nowMs,
            );

      if (_disposed || _pairingCancelled || pairingGen != _pairingGeneration) {
        await stateSub.cancel();
        if (identical(_pairingStateSub, stateSub)) {
          _pairingStateSub = null;
        }
        if (identical(_pairingDriver, driver)) {
          _pairingDriver = null;
        }
        await driver.close('pairing cancelled');
        return null;
      }

      // Once the host has accepted us, committing the credentials is a single
      // non-cancellable step. Stop listening to handshake progress first.
      state = state.copyWith(
        pairing: state.pairing.copyWith(
          stage: PairingStageStatus.saving,
          clearVerificationCode: true,
        ),
      );
      await stateSub.cancel();
      if (_disposed) return null;
      _pairingStateSub = null;
      final approval = driver.state.approval;
      final relayRevision = approval?.relayRevision;
      final profilesNotifier = ref.read(hostProfilesProvider.notifier);

      final HostProfile savedProfile;
      if (isRelayUpdate && targetHostId != null) {
        savedProfile =
            await profilesNotifier.updateRelayConfig(
              hostId: targetHostId,
              relayUrl: payload.relayUrl,
              relayToken: payload.relayToken,
              relayRevision: relayRevision,
              hostName: welcome.hostName,
              lanAddresses: welcome.lanAddresses,
            ) ??
            await profilesNotifier.savePairedHost(
              hostId: welcome.hostId,
              hostName: welcome.hostName,
              hostPublicKey: payload.hostKey,
              relayUrl: payload.relayUrl,
              relayToken: payload.relayToken,
              relayRevision: relayRevision,
              lanAddresses: welcome.lanAddresses,
              deviceId: welcome.deviceId,
            );
      } else {
        savedProfile = await profilesNotifier.savePairedHost(
          hostId: welcome.hostId,
          hostName: welcome.hostName,
          hostPublicKey: payload.hostKey,
          relayUrl: payload.relayUrl,
          relayToken: payload.relayToken,
          relayRevision: relayRevision,
          lanAddresses: welcome.lanAddresses,
          deviceId: welcome.deviceId,
        );
      }

      if (identical(_pairingDriver, driver)) {
        _pairingDriver = null;
      }

      if (_disposed || _pairingCancelled || pairingGen != _pairingGeneration) {
        await driver.close('pairing superseded');
        return null;
      }

      state = state.copyWith(
        pairing: state.pairing.copyWith(stage: PairingStageStatus.completing),
      );
      final promoted = await _promoteDriverToActive(
        driver: driver,
        profile: savedProfile,
        welcome: welcome,
        relayRevisionToAck: relayRevision,
        pairingGeneration: pairingGen,
      );
      if (_disposed || _pairingCancelled || pairingGen != _pairingGeneration) {
        return null;
      }
      if (!promoted) {
        state = state.copyWith(
          pairing: state.pairing.copyWith(
            stage: PairingStageStatus.failed,
            errorMessage: '配对信息已保存，请在主机列表重新连接。',
          ),
        );
        return null;
      }

      state = state.copyWith(
        pairing: PairingSessionState(
          stage: PairingStageStatus.succeeded,
          isRelayUpdate: isRelayUpdate,
          targetHostId: savedProfile.hostId,
          hostName: savedProfile.hostName,
          relayUrl: savedProfile.relayUrl,
        ),
        clearRevokedNotice: true,
      );
      return savedProfile;
    } catch (err) {
      await stateSub.cancel();
      if (identical(_pairingStateSub, stateSub)) {
        _pairingStateSub = null;
      }
      if (identical(_pairingDriver, driver)) {
        _pairingDriver = null;
      }
      if (!identical(_activeDriver, driver)) {
        await driver.close('pairing failed');
      }
      if (_disposed || pairingGen != _pairingGeneration) {
        return null;
      }
      if (_pairingCancelled) {
        state = state.copyWith(
          pairing: const PairingSessionState(
            stage: PairingStageStatus.cancelled,
          ),
        );
        return null;
      }
      state = state.copyWith(
        pairing: state.pairing.copyWith(
          stage: PairingStageStatus.failed,
          clearVerificationCode: true,
          errorMessage: state.pairing.isSaving
              ? '无法保存配对信息，请检查设备存储后重试。'
              : describeError(err),
        ),
      );
      return null;
    }
  }

  /// Aborts an in-progress pairing session.
  Future<void> cancelPairing() async {
    if (_disposed || state.pairing.isSaving) return;
    final generation = ++_pairingGeneration;
    _pairingCancelled = true;
    await _teardownPairingDriver();
    if (!_disposed && generation == _pairingGeneration) {
      state = state.copyWith(
        pairing: const PairingSessionState(stage: PairingStageStatus.cancelled),
      );
    }
  }

  /// Resets the pairing UI state back to idle.
  void resetPairingState() {
    if (!_disposed && !state.pairing.isBusy) {
      state = state.copyWith(pairing: const PairingSessionState());
    }
  }

  /// Connects to an already-paired Host using LAN concurrent head-start + Relay fallback.
  Future<bool> connectToHost(HostId hostId, {bool restart = false}) async {
    final pending = _pendingConnect;
    if (!restart && pending != null && pending.hostId == hostId) {
      return pending.result;
    }

    // The active driver generation only changes after selection succeeds.
    // An earlier disconnect or host switch must also cancel the preparation.
    final ticket = Object();
    final result = _connectToHost(hostId, ticket);
    _pendingConnect = (hostId: hostId, ticket: ticket, result: result);
    try {
      return await result;
    } finally {
      if (identical(_pendingConnect?.ticket, ticket)) {
        _pendingConnect = null;
      }
    }
  }

  Future<bool> _connectToHost(HostId hostId, Object ticket) async {
    bool current() => !_disposed && identical(_pendingConnect?.ticket, ticket);
    final profiles = ref.read(hostProfilesProvider.notifier);
    try {
      await profiles.initialize();
      if (!current() ||
          ref.read(hostProfilesProvider).findById(hostId) == null) {
        return false;
      }
      await profiles.selectHost(hostId);
    } catch (_) {
      if (current()) {
        state = state.copyWith(errorMessage: '无法读取或保存主机配置，请解锁设备后重试。');
      }
      return false;
    }
    if (!current()) return false;
    final profile = ref.read(hostProfilesProvider).findById(hostId);
    if (profile == null) {
      return false;
    }
    if (profile.revoked) {
      _manualDisconnect = true;
      _connectGeneration += 1;
      // R10-P2-9: Transition `linkStatus` out of `ready` BEFORE closing the
      // active RPC client so listeners such as `ApprovalNotifier` detach
      // `_boundSessionId` before `rpc.close()` rejects in-flight RPCs.
      if (!_disposed) {
        state = state.copyWith(
          activeHostId: profile.hostId,
          activeHostName: profile.hostName,
          linkStatus: SecureLinkStatus.revoked,
          clearActiveChannel: true,
          clearWelcome: true,
          clearHostStatus: true,
          reconnecting: false,
          revokedNotice: RevokedHostNotice(
            hostId: profile.hostId,
            hostName: profile.hostName,
            message: '此手机端设备已被主机「${profile.hostName}」撤销，请移除后重新配对。',
          ),
        );
      }
      await _teardownActiveConnection(clearHost: false);
      return false;
    }

    _manualDisconnect = false;
    _reconnectTimer?.cancel();
    _reconnectTimer = null;
    final generation = ++_connectGeneration;
    state = state.copyWith(
      activeHostId: profile.hostId,
      activeHostName: profile.hostName,
      linkStatus: SecureLinkStatus.connecting,
      clearActiveChannel: true,
      clearWelcome: true,
      clearHostStatus: true,
      reconnecting: false,
      clearErrorMessage: true,
      clearRevokedNotice:
          state.revokedNotice != null &&
          state.revokedNotice!.hostId == profile.hostId,
    );
    await _teardownActiveConnection(clearHost: false);

    if (_disposed || generation != _connectGeneration) {
      return false;
    }

    final keyPair = await ref
        .read(hostProfilesProvider.notifier)
        .ensureDeviceKeyPair();
    if (_disposed || generation != _connectGeneration) {
      return false;
    }

    final allowLoopback = ref.read(allowInsecureLoopbackProvider);
    final driver = ref
        .read(connectionDriverFactoryProvider)
        .createDriver(
          localKeyPair: keyPair,
          allowInsecureLoopback: allowLoopback,
        );
    _activeDriver = driver;

    try {
      final hostPublicKey = NoisePublicKey.fromBase64Url(profile.hostPublicKey);
      final welcome = await driver.connect(
        hostPublicKey: hostPublicKey,
        relayUrl: profile.relayUrl,
        relayToken: profile.relayToken,
        lanAddresses: profile.lanAddresses,
        revocationNotice: true,
      );

      if (_disposed || generation != _connectGeneration) {
        if (identical(_activeDriver, driver)) {
          _activeDriver = null;
        }
        await driver.close('superseded');
        return false;
      }

      await ref
          .read(hostProfilesProvider.notifier)
          .updateRuntimeMetadata(
            hostId: profile.hostId,
            lanAddresses: welcome.lanAddresses,
            hostName: welcome.hostName,
            deviceId: welcome.deviceId,
          );

      if (_disposed || generation != _connectGeneration) {
        if (identical(_activeDriver, driver)) {
          _activeDriver = null;
        }
        await driver.close('superseded');
        return false;
      }

      final refreshedProfile = ref
          .read(hostProfilesProvider)
          .findById(profile.hostId);
      if (refreshedProfile == null || refreshedProfile.revoked) {
        if (identical(_activeDriver, driver)) {
          _activeDriver = null;
        }
        await driver.close('host removed or revoked');
        return false;
      }

      await _attachReadyDriver(
        driver: driver,
        profile: refreshedProfile,
        welcome: welcome,
        generation: generation,
      );
      return true;
    } catch (err) {
      if (_disposed || generation != _connectGeneration) {
        if (identical(_activeDriver, driver)) {
          _activeDriver = null;
        }
        await driver.close('superseded');
        return false;
      }
      await _teardownActiveConnection(clearHost: false);
      if (_disposed || generation != _connectGeneration) {
        return false;
      }

      if (err is SecureLinkException &&
          err.code == SecureLinkErrorCode.revoked) {
        await handleDeviceRevoked(profile.hostId, hostName: profile.hostName);
        return false;
      }
      if (err is SecureLinkException &&
          err.code == SecureLinkErrorCode.incompatible) {
        state = state.copyWith(
          activeHostId: profile.hostId,
          activeHostName: profile.hostName,
          linkStatus: SecureLinkStatus.incompatible,
          clearActiveChannel: true,
          reconnecting: false,
          errorMessage: describeError(err),
        );
        return false;
      }

      state = state.copyWith(
        activeHostId: profile.hostId,
        activeHostName: profile.hostName,
        linkStatus: SecureLinkStatus.disconnected,
        clearActiveChannel: true,
        errorMessage: describeError(err),
      );
      _scheduleReconnect(profile.hostId);
      return false;
    }
  }

  /// Triggers an immediate reconnect attempt for the active Host.
  Future<bool> reconnectNow() async {
    final target =
        state.activeHostId ?? ref.read(hostProfilesProvider).selectedHostId;
    if (target == null) {
      return false;
    }
    return connectToHost(target, restart: true);
  }

  /// Attempts to hot-switch an active Relay connection onto direct LAN.
  Future<bool> tryUpgradeToLan() async {
    final driver = _activeDriver;
    if (driver == null || !state.isReady) {
      return false;
    }
    try {
      return await driver.tryHotSwitchToLan();
    } catch (_) {
      return false;
    }
  }

  /// Disconnects cleanly and cancels automatic reconnection.
  Future<void> disconnect() async {
    _manualDisconnect = true;
    _pendingConnect = null;
    _connectGeneration += 1;
    _reconnectTimer?.cancel();
    _reconnectTimer = null;
    // R9-P2-13 (D4-P2-3): Transition `linkStatus` to `disconnected` BEFORE
    // closing the RPC client (matching `connectToHost`) so listeners such as
    // `ApprovalNotifier` detach `_boundSessionId` before `rpc.close()` rejects
    // any in-flight approval/question calls with closed-transport errors.
    if (!_disposed) {
      state = state.copyWith(
        linkStatus: SecureLinkStatus.disconnected,
        clearActiveChannel: true,
        clearWelcome: true,
        clearHostStatus: true,
        reconnecting: false,
        reconnectAttempt: 0,
      );
    }
    await _teardownActiveConnection(clearHost: false);
  }

  /// Handles `device.revoked` handshake frames or `DEVICE_REVOKED` RPC errors.
  Future<void> handleDeviceRevoked(HostId hostId, {String? hostName}) async {
    final isActive = state.activeHostId == hostId;
    if (isActive) {
      _manualDisconnect = true;
      if (_pendingConnect?.hostId == hostId) {
        _pendingConnect = null;
      }
      _connectGeneration += 1;
      _reconnectTimer?.cancel();
      _reconnectTimer = null;
    }

    await ref.read(hostProfilesProvider.notifier).markHostRevoked(hostId);
    final profile = ref.read(hostProfilesProvider).findById(hostId);
    final displayName =
        hostName ?? profile?.hostName ?? shortFingerprint(hostId);

    // R10-P2-9: Transition `linkStatus` to `revoked` BEFORE closing RPC /
    // watcher transports so `ApprovalNotifier` detaches `_boundSessionId`
    // before `rpc.close()` rejects in-flight approval/question calls.
    final stillActive = state.activeHostId == hostId;
    if (!_disposed) {
      state = state.copyWith(
        activeHostId: stillActive ? hostId : state.activeHostId,
        activeHostName: stillActive ? displayName : state.activeHostName,
        linkStatus: stillActive ? SecureLinkStatus.revoked : state.linkStatus,
        clearActiveChannel: stillActive,
        clearWelcome: stillActive,
        clearHostStatus: stillActive,
        reconnecting: stillActive ? false : state.reconnecting,
        reconnectAttempt: stillActive ? 0 : state.reconnectAttempt,
        errorMessage: stillActive
            ? '设备访问权限已被主机撤销，请移除后重新配对。'
            : state.errorMessage,
        revokedNotice: RevokedHostNotice(
          hostId: hostId,
          hostName: displayName,
          message: '主机「$displayName」已撤销此手机端的访问权限，本地连接已停止，建议清理该主机记录或重新扫码配对。',
        ),
      );
    }

    if (stillActive) {
      await _teardownActiveConnection(clearHost: false);
    }
    await _closeWatcher(hostId);
  }

  /// Dismisses the top-level revoked host alert banner.
  void dismissRevokedNotice() {
    if (!_disposed && state.revokedNotice != null) {
      state = state.copyWith(clearRevokedNotice: true);
    }
  }

  /// Removes a Host profile (also clearing any matching revoked alert and connection).
  Future<void> removeHostAndCleanup(HostId hostId) async {
    if (state.activeHostId == hostId) {
      await disconnect();
      if (!_disposed) {
        state = state.copyWith(clearActiveHost: true);
      }
    }
    await ref.read(hostProfilesProvider.notifier).removeHost(hostId);
    await _closeWatcher(hostId);
    if (!_disposed && state.revokedNotice?.hostId == hostId) {
      state = state.copyWith(clearRevokedNotice: true);
    }
  }

  Future<bool> _promoteDriverToActive({
    required HostConnectionDriver driver,
    required HostProfile profile,
    required HandshakeControlFrameSessionWelcome welcome,
    String? relayRevisionToAck,
    int? pairingGeneration,
  }) async {
    _manualDisconnect = false;
    _pendingConnect = null;
    _reconnectTimer?.cancel();
    _reconnectTimer = null;
    final generation = ++_connectGeneration;
    if (!_disposed) {
      state = state.copyWith(
        linkStatus: SecureLinkStatus.connecting,
        clearActiveChannel: true,
        clearWelcome: true,
        clearHostStatus: true,
        reconnecting: false,
      );
    }
    await _teardownActiveConnection(clearHost: false);

    if (_disposed ||
        generation != _connectGeneration ||
        (pairingGeneration != null &&
            (_pairingCancelled || pairingGeneration != _pairingGeneration))) {
      await driver.close('superseded');
      if (!_disposed && generation == _connectGeneration) {
        state = state.copyWith(
          linkStatus: SecureLinkStatus.disconnected,
          clearActiveChannel: true,
          clearWelcome: true,
          clearHostStatus: true,
          reconnecting: false,
        );
      }
      return false;
    }

    _activeDriver = driver;
    await _attachReadyDriver(
      driver: driver,
      profile: profile,
      welcome: welcome,
      generation: generation,
      relayRevisionToAck: relayRevisionToAck,
    );
    return true;
  }

  Future<void> _attachReadyDriver({
    required HostConnectionDriver driver,
    required HostProfile profile,
    required HandshakeControlFrameSessionWelcome welcome,
    required int generation,
    String? relayRevisionToAck,
  }) async {
    final rpc = PigcodeRpcClient(transport: driver.rpcTransport);
    _rpcClient = rpc;
    final sessionId = ++_nextRpcSessionId;

    _activeStateSub = driver.states.listen((linkState) {
      if (_disposed || generation != _connectGeneration) {
        return;
      }
      if (linkState.status == SecureLinkStatus.ready) {
        final nextWelcome = linkState.welcome ?? state.welcome;
        state = state.copyWith(
          linkStatus: SecureLinkStatus.ready,
          activeChannel: linkState.activeChannel,
          welcome: nextWelcome,
          reconnectAttempt: 0,
          reconnecting: false,
          clearErrorMessage: true,
        );
        if (nextWelcome != null && nextWelcome.lanAddresses.isNotEmpty) {
          unawaited(
            ref
                .read(hostProfilesProvider.notifier)
                .updateRuntimeMetadata(
                  hostId: profile.hostId,
                  lanAddresses: nextWelcome.lanAddresses,
                  hostName: nextWelcome.hostName,
                  deviceId: nextWelcome.deviceId,
                ),
          );
        }
      } else if (linkState.status == SecureLinkStatus.revoked) {
        unawaited(
          handleDeviceRevoked(profile.hostId, hostName: profile.hostName),
        );
      } else if (linkState.status == SecureLinkStatus.incompatible) {
        state = state.copyWith(
          linkStatus: SecureLinkStatus.incompatible,
          clearActiveChannel: true,
          reconnecting: false,
          errorMessage: '协议版本不兼容，请升级主机或手机端。',
        );
        unawaited(_teardownActiveConnection(clearHost: false));
      } else if (linkState.status == SecureLinkStatus.disconnected) {
        _handleUnexpectedDisconnect(
          hostId: profile.hostId,
          generation: generation,
        );
      }
    });

    if (!_disposed) {
      state = state.copyWith(
        activeHostId: profile.hostId,
        activeHostName: welcome.hostName,
        linkStatus: SecureLinkStatus.ready,
        activeChannel: driver.state.activeChannel ?? TransportChannel.relay,
        welcome: welcome,
        rpcSessionId: sessionId,
        reconnectAttempt: 0,
        reconnecting: false,
        clearErrorMessage: true,
      );
    }

    if (relayRevisionToAck != null && relayRevisionToAck.trim().isNotEmpty) {
      unawaited(
        rpc
            .relayAcknowledge(
              RelayAcknowledgeParams(relayRevision: relayRevisionToAck),
            )
            .catchError((Object _) {
              return RelayAcknowledgeResult(
                acknowledged: false,
                relayRevision: relayRevisionToAck,
              );
            }),
      );
    }

    unawaited(
      _refreshHostStatusBestEffort(rpc, generation, hostId: profile.hostId),
    );
  }

  Future<void> _refreshHostStatusBestEffort(
    PigcodeRpcClient rpc,
    int generation, {
    required HostId hostId,
  }) async {
    try {
      final status = await rpc.hostStatus();
      if (_disposed || generation != _connectGeneration) {
        return;
      }
      state = state.copyWith(
        hostStatus: status,
        activeHostName: status.hostName,
      );
    } on RpcRemoteException catch (err) {
      if (err.code == ErrorCode.deviceRevoked) {
        await handleDeviceRevoked(hostId);
      }
    } catch (_) {
      // Best-effort status check; sidebar/thread RPCs still function.
    }
  }

  void _handleUnexpectedDisconnect({
    required HostId hostId,
    required int generation,
  }) {
    if (_disposed || generation != _connectGeneration || _manualDisconnect) {
      return;
    }
    state = state.copyWith(
      linkStatus: SecureLinkStatus.disconnected,
      clearActiveChannel: true,
      clearHostStatus: true,
      errorMessage: '连接已断开，正在尝试重连…',
    );
    unawaited(_teardownActiveConnection(clearHost: false));
    _scheduleReconnect(hostId);
  }

  void _scheduleReconnect(HostId hostId) {
    if (_disposed || _manualDisconnect) {
      return;
    }
    final profile = ref.read(hostProfilesProvider).findById(hostId);
    if (profile == null || profile.revoked) {
      return;
    }
    _reconnectTimer?.cancel();
    final attempt = state.reconnectAttempt + 1;
    final baseDelay = ref.read(reconnectBaseDelayProvider);
    final multiplier = pow(2, min(attempt - 1, 3)).toInt();
    final delay = Duration(
      milliseconds: min(baseDelay.inMilliseconds * multiplier, 15000),
    );

    state = state.copyWith(reconnectAttempt: attempt, reconnecting: true);

    _reconnectTimer = Timer(delay, () {
      if (_disposed || _manualDisconnect) {
        return;
      }
      if (state.activeHostId == hostId && !state.isReady) {
        unawaited(connectToHost(hostId));
      }
    });
  }

  Future<void> _syncHostWatchers(List<HostProfile> hosts) async {
    final desired = <HostId, HostProfile>{
      for (final host in hosts)
        if (!host.revoked &&
            host.relayUrl.trim().isNotEmpty &&
            host.relayToken.trim().isNotEmpty)
          host.hostId: host,
    };

    final existingIds = _watchers.keys.toList(growable: false);
    for (final hostId in existingIds) {
      final target = desired[hostId];
      final current = _watchers[hostId];
      if (target == null ||
          current == null ||
          current.relayUrl != target.relayUrl ||
          current.relayToken != target.relayToken) {
        await _closeWatcher(hostId);
      }
    }

    for (final entry in desired.entries) {
      final hostId = entry.key;
      final profile = entry.value;
      if (_watchers.containsKey(hostId) || _startingWatchers.contains(hostId)) {
        continue;
      }
      _startingWatchers.add(hostId);
      unawaited(_startWatcherForHost(profile));
    }
  }

  Future<void> _startWatcherForHost(HostProfile profile) async {
    var needsResync = false;
    try {
      final allowLoopback = ref.read(allowInsecureLoopbackProvider);
      final handle = await ref
          .read(connectionDriverFactoryProvider)
          .watchHostStatus(
            relayUrl: profile.relayUrl,
            relayToken: profile.relayToken,
            hostId: profile.hostId,
            allowInsecureLoopback: allowLoopback,
          );
      if (_disposed) {
        await handle.close();
        return;
      }

      final current = ref.read(hostProfilesProvider).findById(profile.hostId);
      final isStale =
          current == null ||
          current.revoked ||
          current.relayUrl != profile.relayUrl ||
          current.relayToken != profile.relayToken;
      if (isStale) {
        await handle.close();
        if (current != null &&
            !current.revoked &&
            current.relayUrl.trim().isNotEmpty &&
            current.relayToken.trim().isNotEmpty) {
          needsResync = true;
        }
        return;
      }

      final existing = _watchers.remove(profile.hostId);
      if (existing != null) {
        await existing.subscription.cancel();
        await existing.handle.close();
      }
      if (_disposed) {
        await handle.close();
        return;
      }
      final latestCurrent = ref
          .read(hostProfilesProvider)
          .findById(profile.hostId);
      if (latestCurrent == null ||
          latestCurrent.revoked ||
          latestCurrent.relayUrl != profile.relayUrl ||
          latestCurrent.relayToken != profile.relayToken) {
        await handle.close();
        if (latestCurrent != null &&
            !latestCurrent.revoked &&
            latestCurrent.relayUrl.trim().isNotEmpty &&
            latestCurrent.relayToken.trim().isNotEmpty) {
          needsResync = true;
        }
        return;
      }

      _updateHostRelayStatus(handle.currentStatus);
      final sub = handle.updates.listen(
        (update) {
          if (_disposed ||
              !identical(_watchers[profile.hostId]?.handle, handle)) {
            return;
          }
          _updateHostRelayStatus(update);
          if (update.state == RelayHostStatusState.online &&
              state.activeHostId == profile.hostId &&
              !state.isReady &&
              !_manualDisconnect &&
              state.linkStatus == SecureLinkStatus.disconnected) {
            _reconnectTimer?.cancel();
            unawaited(connectToHost(profile.hostId));
          }
        },
        onError: (Object _) {
          if (identical(_watchers[profile.hostId]?.handle, handle)) {
            unawaited(_closeWatcher(profile.hostId));
          }
        },
        onDone: () {
          if (identical(_watchers[profile.hostId]?.handle, handle)) {
            unawaited(_closeWatcher(profile.hostId));
          }
        },
      );

      _watchers[profile.hostId] = _WatcherEntry(
        relayUrl: profile.relayUrl,
        relayToken: profile.relayToken,
        handle: handle,
        subscription: sub,
      );
    } catch (_) {
      // Relay watch is best-effort for online indicator dots.
      if (!_disposed) {
        final current = ref.read(hostProfilesProvider).findById(profile.hostId);
        if (current != null &&
            !current.revoked &&
            (current.relayUrl != profile.relayUrl ||
                current.relayToken != profile.relayToken)) {
          needsResync = true;
        }
      }
    } finally {
      _startingWatchers.remove(profile.hostId);
      if (needsResync && !_disposed) {
        unawaited(_syncHostWatchers(ref.read(hostProfilesProvider).hosts));
      }
    }
  }

  void _updateHostRelayStatus(RelayHostStatusUpdate update) {
    if (_disposed) {
      return;
    }
    final next = Map<HostId, RelayHostStatusUpdate>.of(state.hostRelayStatuses)
      ..[update.hostId] = update;
    state = state.copyWith(
      hostRelayStatuses: Map<HostId, RelayHostStatusUpdate>.unmodifiable(next),
    );
  }

  Future<void> _closeWatcher(HostId hostId) async {
    final entry = _watchers.remove(hostId);
    if (entry != null) {
      await entry.subscription.cancel();
      await entry.handle.close();
    }
    if (!_disposed && state.hostRelayStatuses.containsKey(hostId)) {
      final next = Map<HostId, RelayHostStatusUpdate>.of(
        state.hostRelayStatuses,
      )..remove(hostId);
      state = state.copyWith(
        hostRelayStatuses: Map<HostId, RelayHostStatusUpdate>.unmodifiable(
          next,
        ),
      );
    }
  }

  Future<void> _closeAllWatchers() async {
    final entries = _watchers.values.toList(growable: false);
    _watchers.clear();
    for (final entry in entries) {
      await entry.subscription.cancel();
      await entry.handle.close();
    }
  }

  Future<void> _teardownActiveConnection({required bool clearHost}) async {
    // Detach every resource before awaiting cleanup. A new connection may
    // already own these fields when a subscription finishes cancelling.
    final sub = _activeStateSub;
    final rpc = _rpcClient;
    final driver = _activeDriver;
    _activeStateSub = null;
    _rpcClient = null;
    _activeDriver = null;
    if (sub != null) {
      await sub.cancel();
    }
    if (rpc != null) {
      await rpc.close(closeTransport: false);
    }
    if (driver != null) {
      await driver.close('teardown');
    }
    if (!_disposed && clearHost) {
      state = state.copyWith(clearActiveHost: true);
    }
  }

  Future<void> _teardownPairingDriver() async {
    final sub = _pairingStateSub;
    final driver = _pairingDriver;
    _pairingStateSub = null;
    _pairingDriver = null;
    if (sub != null) {
      await sub.cancel();
    }
    if (driver != null) {
      await driver.close('pairing closed');
    }
  }
}

/// Global Riverpod provider for active Host connectivity, pairing, and watchers.
final NotifierProvider<ConnectionNotifier, HostConnectionState>
connectionProvider = NotifierProvider<ConnectionNotifier, HostConnectionState>(
  ConnectionNotifier.new,
);
