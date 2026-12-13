import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  group('ConnectionNotifier', () {
    test(
      'executes 5-stage pairing with 6-digit code, persists host, and sends relay.acknowledge',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 23);
        final hostId = await hostKey.fingerprintHex();
        final pairingGate = Completer<void>();
        final transport = FakeRpcTransport();
        transport.onRequest = (req, t) {
          if (req.method == RpcMethods.relayAcknowledge) {
            t.respondSuccess(
              req.id,
              const RelayAcknowledgeResult(
                acknowledged: true,
                relayRevision: 'rev-pair-42',
              ).toJson(),
            );
          } else if (req.method == RpcMethods.hostStatus) {
            t.respondSuccess(
              req.id,
              HostStatusResult(
                hostId: hostId,
                hostName: 'MacBook Pro 主机',
                protocolVersion: 1,
                runtime: 'pigcode-host 0.1.0',
                activeRuns: 0,
                pendingRequests: 0,
              ).toJson(),
            );
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(
            transport: transport,
            verificationCode: '042719',
            relayRevision: 'rev-pair-42',
            pairingGate: pairingGate,
          ),
        );

        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        final notifier = container.read(connectionProvider.notifier);
        final pairFuture = notifier.pairWithRawJson(
          buildTestMobilePairJson(hostKeyPair: hostKey),
        );

        await Future<void>.delayed(const Duration(milliseconds: 20));
        final awaitingState = container.read(connectionProvider);
        expect(
          awaitingState.pairing.stage,
          equals(PairingStageStatus.awaitingApproval),
        );
        expect(awaitingState.pairing.verificationCode, equals('042719'));
        expect(awaitingState.badge, equals(ConnectionBadge.awaitingApproval));

        pairingGate.complete();
        final profile = await pairFuture;
        await Future<void>.delayed(const Duration(milliseconds: 20));

        expect(profile, isNotNull);
        expect(profile!.hostId, equals(hostId));

        final readyState = container.read(connectionProvider);
        expect(readyState.isReady, isTrue);
        expect(readyState.badge, equals(ConnectionBadge.relay));
        expect(readyState.pairing.stage, equals(PairingStageStatus.succeeded));
        expect(
          transport.sentRequests.any(
            (req) => req.method == RpcMethods.relayAcknowledge,
          ),
          isTrue,
        );
      },
    );

    test('rejects expired pairing JSON cleanly', () async {
      final store = InMemorySecureStore();
      final hostKey = await testHostKeyPair(seedByte: 25);
      final factory = FakeHostConnectionDriverFactory(
        driverBuilder: (_) =>
            FakeHostConnectionDriver(transport: FakeRpcTransport()),
      );

      final container = ProviderContainer(
        overrides: <Override>[
          secureStoreProvider.overrideWithValue(store),
          connectionDriverFactoryProvider.overrideWithValue(factory),
          clockProvider.overrideWithValue(() => fixedTestNow),
        ],
      );
      addTearDown(container.dispose);

      final expiredJson = buildTestMobilePairJson(
        hostKeyPair: hostKey,
        expiresAtMs: fixedTestNow
            .subtract(const Duration(seconds: 5))
            .millisecondsSinceEpoch,
      );
      final result = await container
          .read(connectionProvider.notifier)
          .pairWithRawJson(expiredJson);

      expect(result, isNull);
      final state = container.read(connectionProvider);
      expect(state.pairing.stage, equals(PairingStageStatus.failed));
      expect(state.pairing.errorMessage, contains('过期'));
    });

    test('粘贴不完整的 JSON 不会在配对错误里回显中继令牌', () async {
      final container = ProviderContainer(
        overrides: [
          secureStoreProvider.overrideWithValue(InMemorySecureStore()),
        ],
      );
      addTearDown(container.dispose);
      final notifier = container.read(connectionProvider.notifier);
      const raw = '{"relayToken":"private-fixture",';
      expect(await notifier.pairWithRawJson(raw), isNull);
      var pairing = container.read(connectionProvider).pairing;
      expect(pairing.errorMessage, isNot(contains('private-fixture')));
      expect(pairing.errorMessage, contains('配对'));
      expect(
        await notifier.updateRelayWithRawJson(hostId: 'test', rawJson: raw),
        isNull,
      );
      pairing = container.read(connectionProvider).pairing;
      expect(pairing.isRelayUpdate, isTrue);
      expect(pairing.errorMessage, isNot(contains('private-fixture')));
    });

    test(
      'connects over Relay, hot-switches to LAN, auto-reconnects on drop, and handles device.revoked',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 31);
        final hostId = await hostKey.fingerprintHex();
        var attempt = 0;
        final drivers = <FakeHostConnectionDriver>[];

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) {
            attempt += 1;
            final transport = FakeRpcTransport();
            transport.onRequest = (req, t) {
              if (req.method == RpcMethods.hostStatus) {
                t.respondSuccess(
                  req.id,
                  HostStatusResult(
                    hostId: hostId,
                    hostName: '测试主机',
                    protocolVersion: 1,
                    runtime: 'pigcode-host 0.1.0',
                    activeRuns: 0,
                    pendingRequests: 0,
                  ).toJson(),
                );
              }
            };
            final driver = FakeHostConnectionDriver(
              transport: transport,
              connectChannel: attempt == 1
                  ? TransportChannel.relay
                  : TransportChannel.lan,
              connectError: attempt == 3
                  ? const SecureLinkException(
                      SecureLinkErrorCode.revoked,
                      'Revoked by host',
                    )
                  : null,
            );
            drivers.add(driver);
            return driver;
          },
        );

        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            clockProvider.overrideWithValue(() => fixedTestNow),
            reconnectBaseDelayProvider.overrideWithValue(
              const Duration(milliseconds: 25),
            ),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '测试主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-1',
            );

        final notifier = container.read(connectionProvider.notifier);
        final connected = await notifier.connectToHost(hostId);
        expect(connected, isTrue);
        expect(
          container.read(connectionProvider).badge,
          equals(ConnectionBadge.relay),
        );

        // Hot-switch to direct LAN.
        final switched = await notifier.tryUpgradeToLan();
        expect(switched, isTrue);
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(
          container.read(connectionProvider).badge,
          equals(ConnectionBadge.lan),
        );

        // Unexpected disconnect triggers automatic reconnect on driver #2.
        drivers.first.simulateDisconnect('network lost');
        await Future<void>.delayed(Duration.zero);
        expect(
          container.read(connectionProvider).errorMessage,
          '连接已断开，正在尝试重连…',
        );
        await Future<void>.delayed(const Duration(milliseconds: 80));
        expect(drivers.length, greaterThanOrEqualTo(2));
        expect(container.read(connectionProvider).isReady, isTrue);

        // Next connect encounters device.revoked -> marks profile revoked & emits notice.
        await notifier.disconnect();
        final revokedConnect = await notifier.connectToHost(hostId);
        expect(revokedConnect, isFalse);
        final revokedState = container.read(connectionProvider);
        expect(revokedState.badge, equals(ConnectionBadge.revoked));
        expect(revokedState.revokedNotice?.hostId, equals(hostId));
        expect(
          container.read(hostProfilesProvider).findById(hostId)?.revoked,
          isTrue,
        );

        // Cleanup removes host and clears alert.
        await notifier.removeHostAndCleanup(hostId);
        expect(container.read(hostProfilesProvider).hosts, isEmpty);
        expect(container.read(connectionProvider).revokedNotice, isNull);
      },
    );

    test(
      'monitors relay.watch availability updates and rejects mismatched host on updateRelayWithRawJson',
      () async {
        final store = InMemorySecureStore();
        final hostKeyA = await testHostKeyPair(seedByte: 37);
        final hostKeyB = await testHostKeyPair(seedByte: 39);
        final hostIdA = await hostKeyA.fingerprintHex();
        final watcherHandle = FakeRelayWatchHandle(
          RelayHostStatusUpdate(
            hostId: hostIdA,
            state: RelayHostStatusState.offline,
          ),
        );
        var driverAttempt = 0;

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) {
            driverAttempt += 1;
            final transport = FakeRpcTransport();
            transport.onRequest = (req, t) {
              if (req.method == RpcMethods.relayAcknowledge) {
                t.respondSuccess(
                  req.id,
                  const RelayAcknowledgeResult(
                    acknowledged: true,
                    relayRevision: 'rev-updated-2',
                  ).toJson(),
                );
              } else if (req.method == RpcMethods.hostStatus) {
                t.respondSuccess(
                  req.id,
                  HostStatusResult(
                    hostId: hostIdA,
                    hostName: '主机 A',
                    protocolVersion: 1,
                    runtime: 'pigcode-host',
                    activeRuns: 0,
                    pendingRequests: 0,
                  ).toJson(),
                );
              }
            };
            return FakeHostConnectionDriver(
              transport: transport,
              relayRevision: 'rev-updated-2',
              connectError: driverAttempt == 1
                  ? const SecureLinkException(
                      SecureLinkErrorCode.connectionFailed,
                      'All LAN and Relay connection attempts failed',
                      cause: RelayException(
                        RelayErrorCode.hostOffline,
                        'Host offline',
                      ),
                    )
                  : null,
            );
          },
          watcherBuilder: (_) => watcherHandle,
        );

        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            clockProvider.overrideWithValue(() => fixedTestNow),
            reconnectBaseDelayProvider.overrideWithValue(
              const Duration(seconds: 30),
            ),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostIdA,
              hostName: '主机 A',
              hostPublicKey: hostKeyA.publicKeyBase64Url,
              relayUrl: 'wss://old-relay.example.com/ws/v1/connect',
              relayToken: 'tok-old',
            );

        final notifier = container.read(connectionProvider.notifier);
        await notifier.bootstrap(autoConnect: true);
        await Future<void>.delayed(const Duration(milliseconds: 25));

        expect(
          container.read(connectionProvider).hostRelayStatuses[hostIdA]?.state,
          equals(RelayHostStatusState.offline),
        );
        expect(container.read(connectionProvider).isReady, isFalse);

        // Relay watch notifies host came online -> triggers immediate reconnect!
        expect(
          container.read(connectionProvider).errorMessage,
          contains('启动主机'),
        );
        watcherHandle.emitStatus(RelayHostStatusState.online);
        await Future<void>.delayed(const Duration(milliseconds: 40));
        expect(
          container.read(connectionProvider).hostRelayStatuses[hostIdA]?.state,
          equals(RelayHostStatusState.online),
        );
        expect(container.read(connectionProvider).isReady, isTrue);

        // Updating relay with a different host's QR payload must be rejected.
        final wrongHostJson = buildTestMobilePairJson(
          hostKeyPair: hostKeyB,
          hostName: '主机 B',
          relayUrl: 'wss://new-relay.example.com/ws/v1/connect',
          relayToken: 'tok-new',
        );
        final rejected = await notifier.updateRelayWithRawJson(
          hostId: hostIdA,
          rawJson: wrongHostJson,
        );
        expect(rejected, isNull);
        expect(
          container.read(connectionProvider).pairing.errorMessage,
          contains('不一致'),
        );

        // Updating relay with matching host succeeds and updates profile.
        final matchingJson = buildTestMobilePairJson(
          hostKeyPair: hostKeyA,
          hostName: '主机 A',
          relayUrl: 'wss://new-relay.example.com/ws/v1/connect',
          relayToken: 'tok-new',
        );
        final updated = await notifier.updateRelayWithRawJson(
          hostId: hostIdA,
          rawJson: matchingJson,
        );
        expect(
          updated?.relayUrl,
          equals('wss://new-relay.example.com/ws/v1/connect'),
        );
        expect(updated?.relayToken, equals('tok-new'));
      },
    );

    test(
      'closes stale relay.watch handle on host removal or relay rotation and resyncs new relay',
      () async {
        final store = InMemorySecureStore();
        final hostKey1 = await testHostKeyPair(seedByte: 43);
        final hostKey2 = await testHostKeyPair(seedByte: 45);
        final hostId1 = await hostKey1.fingerprintHex();
        final hostId2 = await hostKey2.fingerprintHex();

        final host1WatchGate = Completer<void>();
        final host1StaleHandle = FakeRelayWatchHandle(
          RelayHostStatusUpdate(
            hostId: hostId1,
            state: RelayHostStatusState.online,
          ),
        );

        final host2OldWatchGate = Completer<void>();
        final host2OldHandle = FakeRelayWatchHandle(
          RelayHostStatusUpdate(
            hostId: hostId2,
            state: RelayHostStatusState.offline,
          ),
        );
        final host2NewHandle = FakeRelayWatchHandle(
          RelayHostStatusUpdate(
            hostId: hostId2,
            state: RelayHostStatusState.online,
          ),
        );
        final watchedRelayUrls = <String>[];

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) =>
              FakeHostConnectionDriver(transport: FakeRpcTransport()),
          asyncWatcherBuilder: (relayUrl, relayToken, hostId) async {
            watchedRelayUrls.add('$hostId@$relayUrl');
            if (hostId == hostId1) {
              await host1WatchGate.future;
              return host1StaleHandle;
            }
            if (relayUrl.contains('old-relay')) {
              await host2OldWatchGate.future;
              return host2OldHandle;
            }
            return host2NewHandle;
          },
        );

        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        // Initialize connectionProvider so its hostProfiles listener is active.
        container.read(connectionProvider);
        final profilesNotifier = container.read(hostProfilesProvider.notifier);

        await profilesNotifier.savePairedHost(
          hostId: hostId1,
          hostName: '待删除主机',
          hostPublicKey: hostKey1.publicKeyBase64Url,
          relayUrl: 'wss://relay1.example.com/ws/v1/connect',
          relayToken: 'tok-1',
        );
        await profilesNotifier.savePairedHost(
          hostId: hostId2,
          hostName: '待轮换中继主机',
          hostPublicKey: hostKey2.publicKeyBase64Url,
          relayUrl: 'wss://old-relay.example.com/ws/v1/connect',
          relayToken: 'tok-old',
        );
        await Future<void>.delayed(const Duration(milliseconds: 15));

        // Scenario A: remove host1 while watchHostStatus is still pending.
        await profilesNotifier.removeHost(hostId1);
        host1WatchGate.complete();
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(host1StaleHandle.closed, isTrue);
        expect(
          container
              .read(connectionProvider)
              .hostRelayStatuses
              .containsKey(hostId1),
          isFalse,
        );

        // Scenario B: rotate host2 relay while old watchHostStatus is pending.
        await profilesNotifier.updateRelayConfig(
          hostId: hostId2,
          relayUrl: 'wss://new-relay.example.com/ws/v1/connect',
          relayToken: 'tok-new',
        );
        host2OldWatchGate.complete();
        await Future<void>.delayed(const Duration(milliseconds: 30));

        expect(host2OldHandle.closed, isTrue);
        expect(host2NewHandle.closed, isFalse);
        expect(
          watchedRelayUrls,
          contains('$hostId2@wss://new-relay.example.com/ws/v1/connect'),
        );
        expect(
          container.read(connectionProvider).hostRelayStatuses[hostId2]?.state,
          equals(RelayHostStatusState.online),
        );
      },
    );

    test(
      'concurrent pairing invocations isolate generations so stale failure never aborts newer pairing',
      () async {
        final store = InMemorySecureStore();
        final hostKey1 = await testHostKeyPair(seedByte: 47);
        final hostKey2 = await testHostKeyPair(seedByte: 49);
        final gate1 = Completer<void>();
        final gate2 = Completer<void>();

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (index) {
            final transport = FakeRpcTransport();
            transport.onRequest = (req, t) {
              if (req.method == RpcMethods.relayAcknowledge) {
                t.respondSuccess(
                  req.id,
                  const RelayAcknowledgeResult(
                    acknowledged: true,
                    relayRevision: 'rev-gen-2',
                  ).toJson(),
                );
              }
            };
            return FakeHostConnectionDriver(
              transport: transport,
              verificationCode: index == 0 ? '111111' : '222222',
              relayRevision: 'rev-gen-2',
              pairingGate: index == 0 ? gate1 : gate2,
            );
          },
        );

        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        final notifier = container.read(connectionProvider.notifier);
        final pair1 = notifier.pairWithPayload(
          buildTestMobilePairPayload(hostKeyPair: hostKey1, hostName: '旧配对主机'),
        );
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(
          container.read(connectionProvider).pairing.verificationCode,
          equals('111111'),
        );

        // Start a second pairing while the first is still awaiting approval.
        final pair2 = notifier.pairWithPayload(
          buildTestMobilePairPayload(hostKeyPair: hostKey2, hostName: '新配对主机'),
        );
        await Future<void>.delayed(const Duration(milliseconds: 20));

        // Complete gate1 -> driver1 was closed by teardown and throws, but must NOT
        // corrupt pairing #2.
        gate1.complete();
        expect(await pair1, isNull);
        await Future<void>.delayed(const Duration(milliseconds: 15));

        expect(
          container.read(connectionProvider).pairing.stage,
          equals(PairingStageStatus.awaitingApproval),
        );
        expect(
          container.read(connectionProvider).pairing.verificationCode,
          equals('222222'),
        );

        gate2.complete();
        final saved = await pair2;
        expect(saved?.hostName, equals('新配对主机'));
        expect(
          container.read(connectionProvider).pairing.stage,
          equals(PairingStageStatus.succeeded),
        );
        expect(container.read(connectionProvider).isReady, isTrue);
      },
    );

    test('结束旧配对的操作迟到时，保留新配对的审批状态', () async {
      final host = await testHostKeyPair(seedByte: 41);
      final payload = buildTestMobilePairPayload(hostKeyPair: host);
      final closing = Completer<void>();
      final gates = [Completer<void>(), Completer<void>()];
      final ready = [Completer<void>(), Completer<void>()];
      final container = ProviderContainer(
        overrides: [
          secureStoreProvider.overrideWithValue(InMemorySecureStore()),
          clockProvider.overrideWithValue(() => fixedTestNow),
          connectionDriverFactoryProvider.overrideWithValue(
            FakeHostConnectionDriverFactory(
              driverBuilder: (index) => FakeHostConnectionDriver(
                transport: FakeRpcTransport(),
                pairingGate: gates[index],
                closeGate: index == 0 ? closing : null,
                verificationCode: index == 0 ? '111111' : '222222',
              ),
            ),
          ),
        ],
      );
      addTearDown(container.dispose);
      container.listen(connectionProvider, (_, next) {
        final code = next.pairing.verificationCode;
        if (code == null) return;
        final gate = ready[code == '111111' ? 0 : 1];
        if (!gate.isCompleted) gate.complete();
      });
      final notifier = container.read(connectionProvider.notifier);
      final old = notifier.pairWithPayload(payload);
      await ready[0].future.timeout(const Duration(seconds: 2));
      final cancelling = notifier.cancelPairing();
      final latest = notifier.pairWithPayload(payload);
      await ready[1].future.timeout(const Duration(seconds: 2));
      closing.complete();
      await cancelling;
      final pairing = container.read(connectionProvider).pairing;
      expect(pairing.stage, PairingStageStatus.awaitingApproval);
      expect(pairing.verificationCode, '222222');
      await notifier.cancelPairing();
      for (final gate in gates) {
        gate.complete();
      }
      expect(await old, isNull);
      expect(await latest, isNull);
    });

    test(
      'a cold notification shares the in-flight startup connection to its host',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 50);
        final hostId = await hostKey.fingerprintHex();
        final startupStarted = Completer<void>();
        final handshake = Completer<void>();
        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (index) {
            if (index == 0) {
              startupStarted.complete();
            }
            return FakeHostConnectionDriver(
              transport: FakeRpcTransport(),
              connectGate: handshake,
            );
          },
        );
        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '测试主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-cold-start',
            );

        final notifier = container.read(connectionProvider.notifier);
        await notifier.bootstrap();
        await startupStarted.future;
        final connectionForNotification = notifier.connectToHost(hostId);
        await Future<void>.delayed(Duration.zero);
        handshake.complete();

        expect(await connectionForNotification, isTrue);
        expect(factory.createdDrivers, hasLength(1));
        expect(factory.createdDrivers.single.connectCalls, equals(1));
        expect(container.read(connectionProvider).isReady, isTrue);
      },
    );

    test(
      'connectToHost superseded by disconnect closes stale driver without attaching',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 51);
        final hostId = await hostKey.fingerprintHex();
        final connectGate = Completer<void>();

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(
            transport: FakeRpcTransport(),
            connectGate: connectGate,
          ),
        );

        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '测试主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-connect-race',
            );

        final notifier = container.read(connectionProvider.notifier);
        final pendingConnect = notifier.connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 15));
        expect(factory.createdDrivers, hasLength(1));

        // User disconnects before driver.connect completes.
        await notifier.disconnect();
        connectGate.complete();
        expect(await pendingConnect, isFalse);

        expect(factory.createdDrivers.single.closed, isTrue);
        expect(notifier.rpcClient, isNull);
        expect(
          container.read(connectionProvider).linkStatus,
          equals(SecureLinkStatus.disconnected),
        );
      },
    );
  });
}
