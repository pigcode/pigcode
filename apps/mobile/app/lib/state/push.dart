import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../core/apns_bridge.dart';
import '../core/formatters.dart';
import 'providers.dart';

const String _pushPreferencesStorageKey = 'pigcode.mobile.push.prefs.v1';

/// Per-host APNs offline push notification preferences persisted in [KeyValueSecureStore].
final class HostPushPreferences {
  const HostPushPreferences({
    this.enabled = false,
    this.notifyApprovals = true,
    this.notifyRunCompleted = true,
    this.notifyRunFailed = true,
  });

  factory HostPushPreferences.fromJson(Map<String, Object?> json) {
    return HostPushPreferences(
      enabled: json['enabled'] == true,
      notifyApprovals: json['notifyApprovals'] != false,
      notifyRunCompleted: json['notifyRunCompleted'] != false,
      notifyRunFailed: json['notifyRunFailed'] != false,
    );
  }

  final bool enabled;
  final bool notifyApprovals;
  final bool notifyRunCompleted;
  final bool notifyRunFailed;

  Map<String, Object?> toJson() => <String, Object?>{
    'enabled': enabled,
    'notifyApprovals': notifyApprovals,
    'notifyRunCompleted': notifyRunCompleted,
    'notifyRunFailed': notifyRunFailed,
  };

  HostPushPreferences copyWith({
    bool? enabled,
    bool? notifyApprovals,
    bool? notifyRunCompleted,
    bool? notifyRunFailed,
  }) {
    return HostPushPreferences(
      enabled: enabled ?? this.enabled,
      notifyApprovals: notifyApprovals ?? this.notifyApprovals,
      notifyRunCompleted: notifyRunCompleted ?? this.notifyRunCompleted,
      notifyRunFailed: notifyRunFailed ?? this.notifyRunFailed,
    );
  }
}

/// Immutable APNs offline push state across all paired hosts.
final class PushState {
  const PushState({
    this.preferencesByHost = const <HostId, HostPushPreferences>{},
    this.registeredHosts = const <HostId, bool>{},
    this.busyHosts = const <HostId>{},
    this.deviceToken,
    this.environment = RelayApnsEnvironment.production,
    this.bundleId,
    this.pendingDeepLink,
    this.errorMessage,
    this.statusNotice,
  });

  final Map<HostId, HostPushPreferences> preferencesByHost;
  final Map<HostId, bool> registeredHosts;
  final Set<HostId> busyHosts;
  final String? deviceToken;
  final RelayApnsEnvironment environment;
  final String? bundleId;
  final ApnsNotificationTap? pendingDeepLink;
  final String? errorMessage;
  final String? statusNotice;

  HostPushPreferences preferencesFor(HostId hostId) =>
      preferencesByHost[hostId] ?? const HostPushPreferences();

  bool isBusy(HostId hostId) => busyHosts.contains(hostId);

  bool isRegistered(HostId hostId) => registeredHosts[hostId] == true;

  PushState copyWith({
    Map<HostId, HostPushPreferences>? preferencesByHost,
    Map<HostId, bool>? registeredHosts,
    Set<HostId>? busyHosts,
    String? deviceToken,
    bool clearDeviceToken = false,
    RelayApnsEnvironment? environment,
    String? bundleId,
    ApnsNotificationTap? pendingDeepLink,
    bool clearPendingDeepLink = false,
    String? errorMessage,
    bool clearErrorMessage = false,
    String? statusNotice,
    bool clearStatusNotice = false,
  }) {
    return PushState(
      preferencesByHost: preferencesByHost ?? this.preferencesByHost,
      registeredHosts: registeredHosts ?? this.registeredHosts,
      busyHosts: busyHosts ?? this.busyHosts,
      deviceToken: clearDeviceToken ? null : (deviceToken ?? this.deviceToken),
      environment: environment ?? this.environment,
      bundleId: bundleId ?? this.bundleId,
      pendingDeepLink: clearPendingDeepLink
          ? null
          : (pendingDeepLink ?? this.pendingDeepLink),
      errorMessage: clearErrorMessage
          ? null
          : (errorMessage ?? this.errorMessage),
      statusNotice: clearStatusNotice
          ? null
          : (statusNotice ?? this.statusNotice),
    );
  }
}

/// Riverpod notifier orchestrating iOS APNs registration, per-host notification
/// preferences persisted in [KeyValueSecureStore], `push.register` /
/// `push.unregister` RPC sync, and notification-tap deep-link delivery.
final class PushNotifier extends Notifier<PushState> {
  StreamSubscription<ApnsTokenEvent>? _tokenSub;
  StreamSubscription<String>? _errorSub;
  StreamSubscription<ApnsNotificationTap>? _tapSub;
  int _lastSyncedSessionId = 0;
  bool _disposed = false;

  @override
  PushState build() {
    _disposed = false;
    final bridge = ref.read(apnsBridgeProvider);

    _tokenSub = bridge.tokenUpdates.listen(_onTokenUpdate);
    _errorSub = bridge.registrationErrors.listen(_onRegistrationError);
    _tapSub = bridge.notificationTaps.listen(_onNotificationTap);

    ref.listen<HostConnectionState>(connectionProvider, (previous, next) {
      if (_disposed) {
        return;
      }
      if (next.isReady &&
          next.activeHostId != null &&
          next.rpcSessionId != _lastSyncedSessionId) {
        _lastSyncedSessionId = next.rpcSessionId;
        unawaited(_syncHostRegistrationIfEnabled(next.activeHostId!));
      } else if (!next.isReady) {
        _lastSyncedSessionId = 0;
      }
    });

    ref.onDispose(() {
      _disposed = true;
      unawaited(_tokenSub?.cancel());
      unawaited(_errorSub?.cancel());
      unawaited(_tapSub?.cancel());
    });

    Future<void>.microtask(_hydrate);

    return const PushState(
      environment: kDebugMode
          ? RelayApnsEnvironment.sandbox
          : RelayApnsEnvironment.production,
    );
  }

  Future<void> _hydrate() async {
    await _loadStoredPreferences();
    if (_disposed) {
      return;
    }
    final bridge = ref.read(apnsBridgeProvider);
    final initialTap = await bridge.getInitialNotificationTap();
    if (!_disposed && initialTap != null && initialTap.hasTarget) {
      state = state.copyWith(pendingDeepLink: initialTap);
    }

    // On cold restart with persisted APNs enabled, iOS will not re-emit a
    // device token until registerForRemoteNotifications() is invoked again.
    final anyEnabled = state.preferencesByHost.values.any((p) => p.enabled);
    if (!_disposed && anyEnabled && state.deviceToken == null) {
      final refreshed = await bridge.refreshRegistrationIfAuthorized();
      if (!_disposed && refreshed.supported && refreshed.granted) {
        state = state.copyWith(
          deviceToken: refreshed.cachedToken ?? state.deviceToken,
          environment: refreshed.environment,
          bundleId: refreshed.bundleId ?? state.bundleId,
        );
      }
    }

    final connection = ref.read(connectionProvider);
    if (!_disposed && connection.isReady && connection.activeHostId != null) {
      _lastSyncedSessionId = connection.rpcSessionId;
      await _syncHostRegistrationIfEnabled(connection.activeHostId!);
    }
  }

  Future<void> _loadStoredPreferences() async {
    try {
      final raw = await ref
          .read(secureStoreProvider)
          .read(_pushPreferencesStorageKey);
      if (_disposed || raw == null || raw.trim().isEmpty) {
        return;
      }
      final decoded = jsonDecode(raw);
      if (decoded is! Map<String, Object?>) {
        return;
      }
      final loaded = <HostId, HostPushPreferences>{};
      for (final entry in decoded.entries) {
        final value = entry.value;
        if (value is Map<String, Object?>) {
          loaded[entry.key] = HostPushPreferences.fromJson(value);
        }
      }
      state = state.copyWith(
        preferencesByHost: Map<HostId, HostPushPreferences>.unmodifiable(
          loaded,
        ),
      );
    } catch (_) {
      // Ignore corrupt preference cache; start from clean defaults.
    }
  }

  Future<void> _persistPreferences(
    Map<HostId, HostPushPreferences> prefs,
  ) async {
    final encoded = jsonEncode(<String, Object?>{
      for (final entry in prefs.entries) entry.key: entry.value.toJson(),
    });
    await ref
        .read(secureStoreProvider)
        .write(_pushPreferencesStorageKey, encoded);
  }

  void _onTokenUpdate(ApnsTokenEvent event) {
    if (_disposed) {
      return;
    }
    state = state.copyWith(
      deviceToken: event.deviceToken,
      environment: event.environment,
      bundleId: event.bundleId,
      clearErrorMessage: true,
    );
    final connection = ref.read(connectionProvider);
    if (connection.isReady && connection.activeHostId != null) {
      unawaited(_syncHostRegistrationIfEnabled(connection.activeHostId!));
    }
  }

  void _onRegistrationError(String message) {
    if (_disposed) {
      return;
    }
    state = state.copyWith(errorMessage: 'APNs 注册失败：$message');
  }

  void _onNotificationTap(ApnsNotificationTap tap) {
    if (_disposed || !tap.hasTarget) {
      return;
    }
    state = state.copyWith(pendingDeepLink: tap);
  }

  /// Consumes the pending notification tap deep-link (if any) once routed.
  ApnsNotificationTap? consumePendingDeepLink() {
    final tap = state.pendingDeepLink;
    if (tap != null) {
      state = state.copyWith(clearPendingDeepLink: true);
    }
    return tap;
  }

  /// Clears transient error and status banners.
  void clearFeedback() {
    state = state.copyWith(clearErrorMessage: true, clearStatusNotice: true);
  }

  /// Toggles APNs offline push notifications for [hostId].
  Future<void> setHostPushEnabled(HostId hostId, bool enabled) async {
    if (state.isBusy(hostId)) {
      return;
    }
    final nextBusy = Set<HostId>.of(state.busyHosts)..add(hostId);
    state = state.copyWith(
      busyHosts: Set<HostId>.unmodifiable(nextBusy),
      clearErrorMessage: true,
      clearStatusNotice: true,
    );

    try {
      if (enabled) {
        final bridge = ref.read(apnsBridgeProvider);
        final permission = await bridge.requestPermissionAndRegister();
        if (_disposed) {
          return;
        }
        if (!permission.supported) {
          state = state.copyWith(
            errorMessage: permission.message ?? '当前设备不支持 APNs 离线推送。',
          );
          return;
        }
        if (!permission.granted) {
          state = state.copyWith(
            errorMessage: permission.message ?? '请在系统设置中允许通知权限后再开启离线推送。',
          );
          return;
        }

        final updatedPrefs = Map<HostId, HostPushPreferences>.of(
          state.preferencesByHost,
        );
        final current = updatedPrefs[hostId] ?? const HostPushPreferences();
        updatedPrefs[hostId] = current.copyWith(enabled: true);
        await _persistPreferences(updatedPrefs);
        if (_disposed) {
          return;
        }

        final token = permission.cachedToken ?? state.deviceToken;
        state = state.copyWith(
          preferencesByHost: Map<HostId, HostPushPreferences>.unmodifiable(
            updatedPrefs,
          ),
          deviceToken: token,
          environment: permission.environment,
          bundleId: permission.bundleId ?? state.bundleId,
        );

        await _syncHostRegistrationIfEnabled(hostId);
      } else {
        final updatedPrefs = Map<HostId, HostPushPreferences>.of(
          state.preferencesByHost,
        );
        final current = updatedPrefs[hostId] ?? const HostPushPreferences();
        updatedPrefs[hostId] = current.copyWith(enabled: false);
        await _persistPreferences(updatedPrefs);
        if (_disposed) {
          return;
        }
        state = state.copyWith(
          preferencesByHost: Map<HostId, HostPushPreferences>.unmodifiable(
            updatedPrefs,
          ),
        );

        final connection = ref.read(connectionProvider);
        final rpc = ref.read(connectionProvider.notifier).rpcClient;
        if (connection.isReady &&
            connection.activeHostId == hostId &&
            rpc != null) {
          try {
            await rpc.pushUnregister();
          } catch (err) {
            if (!_disposed) {
              state = state.copyWith(errorMessage: describeError(err));
            }
          }
        }

        if (!_disposed) {
          final nextRegistered = Map<HostId, bool>.of(state.registeredHosts)
            ..[hostId] = false;
          state = state.copyWith(
            registeredHosts: Map<HostId, bool>.unmodifiable(nextRegistered),
            statusNotice: '已关闭此主机的离线推送提醒',
          );
        }
      }
    } finally {
      if (!_disposed) {
        final remainingBusy = Set<HostId>.of(state.busyHosts)..remove(hostId);
        state = state.copyWith(
          busyHosts: Set<HostId>.unmodifiable(remainingBusy),
        );
      }
    }
  }

  /// Updates granular APNs event filters (`notifyApprovals`,
  /// `notifyRunCompleted`, `notifyRunFailed`) for [hostId].
  Future<void> updateHostPreferences(
    HostId hostId, {
    bool? notifyApprovals,
    bool? notifyRunCompleted,
    bool? notifyRunFailed,
  }) async {
    final updatedPrefs = Map<HostId, HostPushPreferences>.of(
      state.preferencesByHost,
    );
    final current = updatedPrefs[hostId] ?? const HostPushPreferences();
    final next = current.copyWith(
      notifyApprovals: notifyApprovals,
      notifyRunCompleted: notifyRunCompleted,
      notifyRunFailed: notifyRunFailed,
    );
    updatedPrefs[hostId] = next;
    await _persistPreferences(updatedPrefs);
    if (_disposed) {
      return;
    }
    state = state.copyWith(
      preferencesByHost: Map<HostId, HostPushPreferences>.unmodifiable(
        updatedPrefs,
      ),
      clearErrorMessage: true,
    );
    if (next.enabled) {
      await _syncHostRegistrationIfEnabled(hostId);
    }
  }

  Future<void> _syncHostRegistrationIfEnabled(HostId hostId) async {
    final prefs = state.preferencesFor(hostId);
    if (!prefs.enabled) {
      return;
    }
    final connection = ref.read(connectionProvider);
    final rpc = ref.read(connectionProvider.notifier).rpcClient;
    if (!connection.isReady ||
        connection.activeHostId != hostId ||
        rpc == null) {
      return;
    }
    final token = state.deviceToken;
    if (token == null || token.isEmpty) {
      if (!_disposed) {
        state = state.copyWith(statusNotice: '已开启离线推送，等待系统分配 APNs 设备令牌…');
      }
      return;
    }
    try {
      final result = await rpc.pushRegister(
        PushRegisterParams(
          deviceToken: token,
          environment: state.environment,
          bundleId: state.bundleId,
          notifyApprovals: prefs.notifyApprovals,
          notifyRunCompleted: prefs.notifyRunCompleted,
          notifyRunFailed: prefs.notifyRunFailed,
        ),
      );
      if (_disposed) {
        return;
      }
      final nextRegistered = Map<HostId, bool>.of(state.registeredHosts)
        ..[hostId] = result.registered;
      state = state.copyWith(
        registeredHosts: Map<HostId, bool>.unmodifiable(nextRegistered),
        clearErrorMessage: true,
        statusNotice: result.apnsEnabled
            ? '离线推送已注册到主机'
            : '偏好已保存，当前中继尚未开启 APNs 推送服务',
      );
    } catch (err) {
      if (!_disposed) {
        state = state.copyWith(errorMessage: describeError(err));
      }
    }
  }
}

final NotifierProvider<PushNotifier, PushState> pushProvider =
    NotifierProvider<PushNotifier, PushState>(PushNotifier.new);
