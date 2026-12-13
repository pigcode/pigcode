import 'dart:convert';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../core/secure_store.dart';
import 'providers.dart';

const String _devicePrivateKeyStorageKey =
    'pigcode.mobile.device_private_key_v1';
const String _hostProfilesStorageKey = 'pigcode.mobile.host_profiles_v1';
const String _selectedHostStorageKey = 'pigcode.mobile.selected_host_id_v1';
const String _relayTokenStoragePrefix = 'pigcode.mobile.relay_token_v1.';

/// Persisted metadata and credentials for a paired Pigcode Host.
final class HostProfile {
  const HostProfile({
    required this.hostId,
    required this.hostName,
    required this.hostPublicKey,
    required this.relayUrl,
    required this.relayToken,
    this.relayRevision,
    this.lanAddresses = const <String>[],
    required this.pairedAt,
    this.deviceId,
    this.revoked = false,
    this.revokedAt,
  });

  factory HostProfile.fromMetadataJson(
    Map<String, Object?> json, {
    required String relayToken,
  }) {
    final rawLan = json['lanAddresses'];
    final lanAddresses = rawLan is List<Object?>
        ? rawLan.whereType<String>().toList(growable: false)
        : const <String>[];
    return HostProfile(
      hostId: json['hostId']! as String,
      hostName: json['hostName']! as String,
      hostPublicKey: json['hostPublicKey']! as String,
      relayUrl: json['relayUrl']! as String,
      relayToken: relayToken,
      relayRevision: json['relayRevision'] as String?,
      lanAddresses: lanAddresses,
      pairedAt: json['pairedAt']! as String,
      deviceId: json['deviceId'] as String?,
      revoked: (json['revoked'] as bool?) ?? false,
      revokedAt: json['revokedAt'] as String?,
    );
  }

  final HostId hostId;
  final String hostName;
  final String hostPublicKey;
  final String relayUrl;
  final String relayToken;
  final String? relayRevision;
  final List<String> lanAddresses;
  final String pairedAt;
  final DeviceId? deviceId;
  final bool revoked;
  final String? revokedAt;

  /// Serializes only non-secret metadata; [relayToken] is stored separately.
  Map<String, Object?> toMetadataJson() => <String, Object?>{
    'hostId': hostId,
    'hostName': hostName,
    'hostPublicKey': hostPublicKey,
    'relayUrl': relayUrl,
    if (relayRevision != null) 'relayRevision': relayRevision,
    'lanAddresses': lanAddresses,
    'pairedAt': pairedAt,
    if (deviceId != null) 'deviceId': deviceId,
    'revoked': revoked,
    if (revokedAt != null) 'revokedAt': revokedAt,
  };

  HostProfile copyWith({
    String? hostName,
    String? hostPublicKey,
    String? relayUrl,
    String? relayToken,
    String? relayRevision,
    bool clearRelayRevision = false,
    List<String>? lanAddresses,
    String? pairedAt,
    DeviceId? deviceId,
    bool? revoked,
    String? revokedAt,
    bool clearRevokedAt = false,
  }) {
    return HostProfile(
      hostId: hostId,
      hostName: hostName ?? this.hostName,
      hostPublicKey: hostPublicKey ?? this.hostPublicKey,
      relayUrl: relayUrl ?? this.relayUrl,
      relayToken: relayToken ?? this.relayToken,
      relayRevision: clearRelayRevision
          ? null
          : (relayRevision ?? this.relayRevision),
      lanAddresses: lanAddresses ?? this.lanAddresses,
      pairedAt: pairedAt ?? this.pairedAt,
      deviceId: deviceId ?? this.deviceId,
      revoked: revoked ?? this.revoked,
      revokedAt: clearRevokedAt ? null : (revokedAt ?? this.revokedAt),
    );
  }

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      (other is HostProfile &&
          hostId == other.hostId &&
          hostName == other.hostName &&
          hostPublicKey == other.hostPublicKey &&
          relayUrl == other.relayUrl &&
          relayToken == other.relayToken &&
          relayRevision == other.relayRevision &&
          _listEquals(lanAddresses, other.lanAddresses) &&
          pairedAt == other.pairedAt &&
          deviceId == other.deviceId &&
          revoked == other.revoked &&
          revokedAt == other.revokedAt);

  @override
  int get hashCode => Object.hash(
    hostId,
    hostName,
    hostPublicKey,
    relayUrl,
    relayToken,
    relayRevision,
    Object.hashAll(lanAddresses),
    pairedAt,
    deviceId,
    revoked,
    revokedAt,
  );
}

bool _listEquals(List<String> a, List<String> b) {
  if (a.length != b.length) {
    return false;
  }
  for (var i = 0; i < a.length; i++) {
    if (a[i] != b[i]) {
      return false;
    }
  }
  return true;
}

/// Immutable state managed by [HostProfilesNotifier].
final class HostProfilesState {
  const HostProfilesState({
    this.initialized = false,
    this.isLoading = false,
    this.deviceKeyPair,
    this.deviceFingerprint,
    this.hosts = const <HostProfile>[],
    this.selectedHostId,
    this.errorMessage,
  });

  final bool initialized;
  final bool isLoading;
  final NoiseStaticKeyPair? deviceKeyPair;
  final DeviceId? deviceFingerprint;
  final List<HostProfile> hosts;
  final HostId? selectedHostId;
  final String? errorMessage;

  HostProfile? get selectedHost {
    final target = selectedHostId;
    if (target == null) {
      return null;
    }
    return findById(target);
  }

  HostProfile? findById(HostId hostId) {
    for (final host in hosts) {
      if (host.hostId == hostId) {
        return host;
      }
    }
    return null;
  }

  HostProfilesState copyWith({
    bool? initialized,
    bool? isLoading,
    NoiseStaticKeyPair? deviceKeyPair,
    DeviceId? deviceFingerprint,
    List<HostProfile>? hosts,
    HostId? selectedHostId,
    bool clearSelectedHostId = false,
    String? errorMessage,
    bool clearErrorMessage = false,
  }) {
    return HostProfilesState(
      initialized: initialized ?? this.initialized,
      isLoading: isLoading ?? this.isLoading,
      deviceKeyPair: deviceKeyPair ?? this.deviceKeyPair,
      deviceFingerprint: deviceFingerprint ?? this.deviceFingerprint,
      hosts: hosts ?? this.hosts,
      selectedHostId: clearSelectedHostId
          ? null
          : (selectedHostId ?? this.selectedHostId),
      errorMessage: clearErrorMessage
          ? null
          : (errorMessage ?? this.errorMessage),
    );
  }
}

/// Riverpod notifier owning paired Host profiles, static X25519 device identity,
/// and per-host relay tokens persisted through [KeyValueSecureStore].
final class HostProfilesNotifier extends Notifier<HostProfilesState> {
  Future<void>? _initFuture;
  Future<void> _pendingWrite = Future<void>.value();
  bool _disposed = false;

  @override
  HostProfilesState build() {
    _disposed = false;
    ref.onDispose(() {
      _disposed = true;
    });
    return const HostProfilesState();
  }

  /// Loads persisted device identity, paired hosts, and relay tokens once.
  Future<void> initialize() {
    if (state.initialized) {
      return Future<void>.value();
    }
    return _initFuture ??= _runInitialize();
  }

  Future<void> _runInitialize() async {
    if (!_disposed) {
      state = state.copyWith(isLoading: true, clearErrorMessage: true);
    }
    try {
      final store = ref.read(secureStoreProvider);
      final keyPair = await _loadOrCreateDeviceKeyPair(store);
      final fingerprint = await keyPair.fingerprintHex();
      final hosts = await _loadProfiles(store);
      final savedSelected = await store.read(_selectedHostStorageKey);

      HostId? selectedHostId;
      if (savedSelected != null &&
          hosts.any((host) => host.hostId == savedSelected)) {
        selectedHostId = savedSelected;
      } else if (hosts.isNotEmpty) {
        selectedHostId = hosts.first.hostId;
      }

      if (_disposed) {
        return;
      }
      state = HostProfilesState(
        initialized: true,
        isLoading: false,
        deviceKeyPair: keyPair,
        deviceFingerprint: fingerprint,
        hosts: List<HostProfile>.unmodifiable(hosts),
        selectedHostId: selectedHostId,
      );
    } catch (_) {
      _initFuture = null;
      if (!_disposed) {
        state = state.copyWith(
          isLoading: false,
          errorMessage: '读取已配对主机配置失败，请解锁设备后重试。',
        );
      }
      rethrow;
    }
  }

  /// Returns the persistent static X25519 keypair for this mobile device.
  Future<NoiseStaticKeyPair> ensureDeviceKeyPair() async {
    await initialize();
    final existing = state.deviceKeyPair;
    if (existing != null) {
      return existing;
    }
    final store = ref.read(secureStoreProvider);
    final created = await _loadOrCreateDeviceKeyPair(store);
    final fingerprint = await created.fingerprintHex();
    if (!_disposed) {
      state = state.copyWith(
        deviceKeyPair: created,
        deviceFingerprint: fingerprint,
      );
    }
    return created;
  }

  // Every mutation replaces a shared list. Build it from the latest committed
  // state, not from the snapshot another async write is still replacing.
  Future<T> _mutate<T>(Future<T> Function() operation) {
    final next = _pendingWrite.then((_) async {
      await initialize();
      return operation();
    });
    // Only the caller of a failed operation receives its error. A subsequent
    // repair, retry or removal must still be able to run.
    _pendingWrite = next.then<void>((_) {}, onError: (Object _) {});
    return next;
  }

  // The keychain has no multi-key transaction. Keep the prior values in memory
  // until the token, metadata and optional selection have all been committed.
  Future<void> _persistProfileChange(Map<String, String?> updates) async {
    final store = ref.read(secureStoreProvider);
    final applied = <MapEntry<String, String?>>[];
    Future<void> put(String key, String? value) =>
        value == null ? store.delete(key) : store.write(key, value);
    try {
      for (final entry in updates.entries) {
        final previous = await store.read(entry.key);
        if (previous == entry.value) continue;
        await put(entry.key, entry.value);
        applied.add(MapEntry(entry.key, previous));
      }
    } catch (_) {
      for (final entry in applied.reversed) {
        try {
          await put(entry.key, entry.value);
        } catch (_) {
          // A locked keychain may also reject rollback. Still restore the
          // remaining keys and surface the original failure to the caller.
        }
      }
      rethrow;
    }
  }

  /// Persists a newly paired (or re-paired) Host and selects it.
  Future<HostProfile> savePairedHost({
    required HostId hostId,
    required String hostName,
    required String hostPublicKey,
    required String relayUrl,
    required String relayToken,
    String? relayRevision,
    List<String> lanAddresses = const <String>[],
    DeviceId? deviceId,
    bool select = true,
  }) => _mutate(() async {
    final nowIso = ref.read(clockProvider)().toUtc().toIso8601String();
    final profile = HostProfile(
      hostId: hostId,
      hostName: hostName,
      hostPublicKey: hostPublicKey,
      relayUrl: relayUrl,
      relayToken: relayToken,
      relayRevision: relayRevision,
      lanAddresses: List<String>.unmodifiable(lanAddresses),
      pairedAt: nowIso,
      deviceId: deviceId,
      revoked: false,
    );

    final next = <HostProfile>[
      profile,
      for (final existing in state.hosts)
        if (existing.hostId != hostId) existing,
    ];
    final nextSelected = select ? hostId : (state.selectedHostId ?? hostId);
    await _persistProfileChange({
      '$_relayTokenStoragePrefix$hostId': relayToken,
      _hostProfilesStorageKey: _metadata(next),
      _selectedHostStorageKey: nextSelected,
    });

    if (!_disposed) {
      state = state.copyWith(
        hosts: List<HostProfile>.unmodifiable(next),
        selectedHostId: nextSelected,
        clearErrorMessage: true,
      );
    }
    return profile;
  });

  /// Updates an existing Host's relay configuration and persists the new token.
  Future<HostProfile?> updateRelayConfig({
    required HostId hostId,
    required String relayUrl,
    required String relayToken,
    String? relayRevision,
    String? hostName,
    List<String>? lanAddresses,
  }) => _mutate(() async {
    final existing = state.findById(hostId);
    if (existing == null) {
      return null;
    }
    final updated = existing.copyWith(
      relayUrl: relayUrl,
      relayToken: relayToken,
      relayRevision: relayRevision ?? existing.relayRevision,
      hostName: hostName ?? existing.hostName,
      lanAddresses: lanAddresses != null
          ? List<String>.unmodifiable(lanAddresses)
          : existing.lanAddresses,
      revoked: false,
      clearRevokedAt: true,
    );

    final next = state.hosts
        .map((host) => host.hostId == hostId ? updated : host)
        .toList(growable: false);
    await _persistProfileChange({
      '$_relayTokenStoragePrefix$hostId': relayToken,
      _hostProfilesStorageKey: _metadata(next),
    });

    if (!_disposed) {
      state = state.copyWith(
        hosts: List<HostProfile>.unmodifiable(next),
        clearErrorMessage: true,
      );
    }
    return updated;
  });

  /// Updates cached LAN addresses and live metadata learned from `session.welcome`.
  Future<void> updateRuntimeMetadata({
    required HostId hostId,
    List<String>? lanAddresses,
    String? hostName,
    DeviceId? deviceId,
  }) => _mutate(() async {
    final existing = state.findById(hostId);
    if (existing == null) {
      return;
    }
    final nextLan = lanAddresses != null && lanAddresses.isNotEmpty
        ? List<String>.unmodifiable(lanAddresses)
        : existing.lanAddresses;
    final nextName = (hostName != null && hostName.trim().isNotEmpty)
        ? hostName
        : existing.hostName;
    final nextDeviceId = deviceId ?? existing.deviceId;
    final updated = existing.copyWith(
      lanAddresses: nextLan,
      hostName: nextName,
      deviceId: nextDeviceId,
    );
    if (updated == existing) {
      return;
    }

    final store = ref.read(secureStoreProvider);
    final next = state.hosts
        .map((host) => host.hostId == hostId ? updated : host)
        .toList(growable: false);
    await store.write(_hostProfilesStorageKey, _metadata(next));

    if (!_disposed) {
      state = state.copyWith(hosts: List<HostProfile>.unmodifiable(next));
    }
  });

  /// Marks a paired Host as revoked after receiving `device.revoked` or `DEVICE_REVOKED`.
  Future<void> markHostRevoked(HostId hostId) => _mutate(() async {
    final existing = state.findById(hostId);
    if (existing == null || existing.revoked) {
      return;
    }
    final nowIso = ref.read(clockProvider)().toUtc().toIso8601String();
    final updated = existing.copyWith(revoked: true, revokedAt: nowIso);
    final store = ref.read(secureStoreProvider);
    final next = state.hosts
        .map((host) => host.hostId == hostId ? updated : host)
        .toList(growable: false);
    await store.write(_hostProfilesStorageKey, _metadata(next));

    if (!_disposed) {
      state = state.copyWith(hosts: List<HostProfile>.unmodifiable(next));
    }
  });

  /// Permanently removes a Host profile and deletes its stored relay token.
  Future<void> removeHost(HostId hostId) => _mutate(() async {
    final next = state.hosts
        .where((host) => host.hostId != hostId)
        .toList(growable: false);
    HostId? nextSelected = state.selectedHostId;
    if (nextSelected == hostId) {
      nextSelected = next.isNotEmpty ? next.first.hostId : null;
    }
    await _persistProfileChange({
      _hostProfilesStorageKey: _metadata(next),
      _selectedHostStorageKey: nextSelected,
      '$_relayTokenStoragePrefix$hostId': null,
    });

    if (!_disposed) {
      state = state.copyWith(
        hosts: List<HostProfile>.unmodifiable(next),
        selectedHostId: nextSelected,
        clearSelectedHostId: nextSelected == null,
      );
    }
  });

  /// Selects the active Host ID and persists the choice.
  Future<void> selectHost(HostId? hostId) => _mutate(() async {
    if (hostId != null && state.findById(hostId) == null) {
      return;
    }
    final store = ref.read(secureStoreProvider);
    if (hostId != null) {
      await store.write(_selectedHostStorageKey, hostId);
    } else {
      await store.delete(_selectedHostStorageKey);
    }
    if (!_disposed) {
      state = state.copyWith(
        selectedHostId: hostId,
        clearSelectedHostId: hostId == null,
      );
    }
  });

  Future<NoiseStaticKeyPair> _loadOrCreateDeviceKeyPair(
    KeyValueSecureStore store,
  ) async {
    final storedKey = await store.read(_devicePrivateKeyStorageKey);
    if (storedKey != null && storedKey.trim().isNotEmpty) {
      try {
        return await NoiseStaticKeyPair.fromPrivateKeyBase64Url(
          storedKey.trim(),
        );
      } catch (_) {
        // Corrupted key material: fall through to regenerate cleanly.
      }
    }
    final generated = await NoiseStaticKeyPair.generate();
    await store.write(
      _devicePrivateKeyStorageKey,
      generated.privateKeyBase64Url,
    );
    return generated;
  }

  Future<List<HostProfile>> _loadProfiles(KeyValueSecureStore store) async {
    final raw = await store.read(_hostProfilesStorageKey);
    if (raw == null || raw.trim().isEmpty) {
      return const <HostProfile>[];
    }
    final Object? decoded;
    try {
      decoded = jsonDecode(raw);
    } catch (_) {
      return const <HostProfile>[];
    }
    if (decoded is! List<Object?>) {
      return const <HostProfile>[];
    }
    final result = <HostProfile>[];
    for (final entry in decoded) {
      if (entry is! Map<String, Object?>) {
        continue;
      }
      final hostId = entry['hostId'];
      if (hostId is! String || hostId.isEmpty) {
        continue;
      }
      // A temporary keychain error must not turn into a missing host on the
      // next metadata write. It can be retried by initialize().
      final token = await store.read('$_relayTokenStoragePrefix$hostId') ?? '';
      try {
        result.add(HostProfile.fromMetadataJson(entry, relayToken: token));
      } catch (_) {
        // Ignore malformed legacy/corrupt records.
      }
    }
    return result;
  }

  String _metadata(List<HostProfile> hosts) => jsonEncode(
    hosts.map((host) => host.toMetadataJson()).toList(growable: false),
  );
}

/// Global Riverpod provider for paired Host profiles and device identity.
final NotifierProvider<HostProfilesNotifier, HostProfilesState>
hostProfilesProvider =
    NotifierProvider<HostProfilesNotifier, HostProfilesState>(
      HostProfilesNotifier.new,
    );
