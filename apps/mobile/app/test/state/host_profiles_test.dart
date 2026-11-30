import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/state/providers.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  group('HostProfilesNotifier', () {
    test(
      'persists static X25519 device identity and host relay tokens securely',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 11);
        final hostId = await hostKey.fingerprintHex();

        final container1 = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container1.dispose);

        final notifier1 = container1.read(hostProfilesProvider.notifier);
        await notifier1.initialize();
        final deviceKey1 = await notifier1.ensureDeviceKeyPair();
        final deviceFp1 = await deviceKey1.fingerprintHex();

        final saved = await notifier1.savePairedHost(
          hostId: hostId,
          hostName: '工作站主机',
          hostPublicKey: hostKey.publicKeyBase64Url,
          relayUrl: 'wss://relay.example.com/ws/v1/connect',
          relayToken: 'super-secret-relay-token',
          relayRevision: 'rev-1',
          lanAddresses: const <String>['ws://192.168.1.99:39871/ws'],
          deviceId: deviceFp1,
        );

        expect(saved.hostId, equals(hostId));
        expect(saved.relayToken, equals('super-secret-relay-token'));
        expect(
          store.data['pigcode.mobile.host_profiles_v1'],
          isNot(contains('super-secret-relay-token')),
        );
        expect(
          store.data['pigcode.mobile.relay_token_v1.$hostId'],
          equals('super-secret-relay-token'),
        );

        // Reload in a brand new ProviderContainer to verify full persistence.
        final container2 = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container2.dispose);

        final notifier2 = container2.read(hostProfilesProvider.notifier);
        await notifier2.initialize();
        final state2 = container2.read(hostProfilesProvider);
        expect(state2.deviceFingerprint, equals(deviceFp1));
        expect(
          state2.deviceKeyPair?.publicKeyBase64Url,
          equals(deviceKey1.publicKeyBase64Url),
        );
        expect(state2.hosts, hasLength(1));
        expect(state2.selectedHostId, equals(hostId));
        expect(
          state2.hosts.first.relayToken,
          equals('super-secret-relay-token'),
        );
        expect(
          state2.hosts.first.lanAddresses,
          equals(<String>['ws://192.168.1.99:39871/ws']),
        );
      },
    );

    test(
      'supports relay config update, revocation marking, and host removal cleanup',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 19);
        final hostId = await hostKey.fingerprintHex();

        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        final notifier = container.read(hostProfilesProvider.notifier);
        await notifier.savePairedHost(
          hostId: hostId,
          hostName: 'NAS 主机',
          hostPublicKey: hostKey.publicKeyBase64Url,
          relayUrl: 'wss://old.example.com/ws/v1/connect',
          relayToken: 'old-token',
          relayRevision: 'rev-1',
        );

        await notifier.markHostRevoked(hostId);
        expect(
          container.read(hostProfilesProvider).findById(hostId)?.revoked,
          isTrue,
        );

        final updated = await notifier.updateRelayConfig(
          hostId: hostId,
          relayUrl: 'wss://new.example.com/ws/v1/connect',
          relayToken: 'new-token',
          relayRevision: 'rev-2',
        );
        expect(
          updated?.relayUrl,
          equals('wss://new.example.com/ws/v1/connect'),
        );
        expect(updated?.relayToken, equals('new-token'));
        expect(updated?.relayRevision, equals('rev-2'));
        expect(updated?.revoked, isFalse);
        expect(
          store.data['pigcode.mobile.relay_token_v1.$hostId'],
          equals('new-token'),
        );

        await notifier.removeHost(hostId);
        expect(container.read(hostProfilesProvider).hosts, isEmpty);
        expect(container.read(hostProfilesProvider).selectedHostId, isNull);
        expect(
          store.data.containsKey('pigcode.mobile.relay_token_v1.$hostId'),
          isFalse,
        );
      },
    );
  });
}
