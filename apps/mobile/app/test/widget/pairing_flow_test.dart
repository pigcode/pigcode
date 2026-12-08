import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/app_shell.dart';
import 'package:pigcode_mobile/core/apns_bridge.dart';
import 'package:pigcode_mobile/core/secure_store.dart';
import 'package:pigcode_mobile/features/pairing/host_detail_page.dart';
import 'package:pigcode_mobile/features/pairing/host_list_page.dart';
import 'package:pigcode_mobile/main.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

final class _TemporarilyLockedStore implements KeyValueSecureStore {
  final store = InMemorySecureStore();
  bool locked = true;
  Completer<void>? writeGate;
  final writeStarted = Completer<void>();

  @override
  Future<String?> read(String key) async {
    if (locked) throw StateError('native storage details');
    return store.read(key);
  }

  @override
  Future<void> write(String key, String value) async {
    if (writeGate != null) {
      if (!writeStarted.isCompleted) writeStarted.complete();
      await writeGate!.future;
    }
    await store.write(key, value);
  }

  @override
  Future<void> delete(String key) => store.delete(key);
}

void main() {
  group('Pairing & Host List widget flows', () {
    test('等待主机选择写入时断开，迟到的请求不会再连接', () async {
      final store = _TemporarilyLockedStore()..locked = false;
      final driver = FakeHostConnectionDriver(transport: FakeRpcTransport());
      final container = ProviderContainer(
        overrides: [
          secureStoreProvider.overrideWithValue(store),
          connectionDriverFactoryProvider.overrideWithValue(
            FakeHostConnectionDriverFactory(driverBuilder: (_) => driver),
          ),
        ],
      );
      addTearDown(container.dispose);
      final key = await testHostKeyPair(seedByte: 89);
      final id = await key.fingerprintHex();
      await container
          .read(hostProfilesProvider.notifier)
          .savePairedHost(
            hostId: id,
            hostName: '测试主机',
            hostPublicKey: key.publicKeyBase64Url,
            relayUrl: 'wss://relay.example.com/ws/v1/connect',
            relayToken: 'fixture',
          );
      store.writeGate = Completer<void>();
      final notifier = container.read(connectionProvider.notifier);
      final pending = notifier.connectToHost(id);
      await store.writeStarted.future.timeout(const Duration(seconds: 2));
      await notifier.disconnect();
      store.writeGate!.complete();
      expect(await pending, isFalse);
      expect(driver.connectCalls, 0);
      expect(notifier.rpcClient, isNull);
      expect(
        container.read(connectionProvider).linkStatus,
        SecureLinkStatus.disconnected,
      );
    });

    test('设备密钥暂时不可读时，配对退出忙碌状态且不显示底层错误', () async {
      final store = _TemporarilyLockedStore();
      final container = ProviderContainer(
        overrides: [
          secureStoreProvider.overrideWithValue(store),
          clockProvider.overrideWithValue(() => fixedTestNow),
          connectionDriverFactoryProvider.overrideWithValue(
            FakeHostConnectionDriverFactory(
              driverBuilder: (_) => throw StateError('Unexpected connection'),
            ),
          ),
        ],
      );
      addTearDown(container.dispose);
      final key = await testHostKeyPair(seedByte: 86);
      final result = await container
          .read(connectionProvider.notifier)
          .pairWithRawJson(buildTestMobilePairJson(hostKeyPair: key));
      expect(result, isNull);
      final pairing = container.read(connectionProvider).pairing;
      expect(pairing.stage, PairingStageStatus.failed);
      expect(pairing.isBusy, isFalse);
      expect(pairing.errorMessage, contains('重试'));
      expect(pairing.errorMessage, isNot(contains('native storage details')));
      store.locked = false;
      await container.read(hostProfilesProvider.notifier).initialize();
      expect(container.read(hostProfilesProvider).initialized, isTrue);
    });

    testWidgets('启动时安全存储不可用，可以原地重试且不会误报为尚未配对', (tester) async {
      final store = _TemporarilyLockedStore();
      await tester.pumpWidget(
        ProviderScope(
          overrides: [
            secureStoreProvider.overrideWithValue(store),
            apnsBridgeProvider.overrideWithValue(
              FakeApnsPlatformBridge(
                initialTap: const ApnsNotificationTap(
                  hostId: 'offline',
                  threadId: 'queued-tap',
                ),
              ),
            ),
          ],
          child: const PigcodeMobileApp(),
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.text('无法读取主机配置'), findsOneWidget);
      expect(find.textContaining('native storage details'), findsNothing);
      expect(find.text('尚未配对任何主机'), findsNothing);
      final container = ProviderScope.containerOf(
        tester.element(find.byType(AppShell)),
        listen: false,
      );
      expect(
        container.read(pushProvider).pendingDeepLink?.threadId,
        'queued-tap',
      );
      expect(store.store.data, isEmpty);
      store.locked = false;
      await tester.tap(find.text('重新读取'));
      await tester.pumpAndSettle();
      expect(find.text('无法读取主机配置'), findsNothing);
      expect(find.text('尚未配对任何主机'), findsOneWidget);
      expect(container.read(pushProvider).pendingDeepLink, isNull);
      expect(find.textContaining('目标主机未配对'), findsOneWidget);
      expect(tester.takeException(), isNull);
    });

    testWidgets(
      'paste pairing JSON -> shows 6-digit verification code -> enters paired host list',
      (tester) async {
        final store = _TemporarilyLockedStore()..locked = false;
        final hostKey = await testHostKeyPair(seedByte: 71);
        final hostId = await hostKey.fingerprintHex();
        final pairingGate = Completer<void>();
        final transport = FakeRpcTransport();
        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.relayAcknowledge:
              t.respondSuccess(
                req.id,
                const RelayAcknowledgeResult(
                  acknowledged: true,
                  relayRevision: 'rev-ui-1',
                ).toJson(),
              );
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '工作室 Mac',
                  protocolVersion: 1,
                  runtime: 'pigcode-host 0.1.0',
                  activeRuns: 0,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.projectList:
              t.respondSuccess(
                req.id,
                const ProjectListResult(projects: <ProjectSummary>[]).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                const ThreadListResult(threads: <ThreadSummary>[]).toJson(),
              );
            case RpcMethods.threadDraftOptions:
              t.respondSuccess(req.id, buildTestDraftOptions().toJson());
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(
            transport: transport,
            verificationCode: '042719',
            relayRevision: 'rev-ui-1',
            pairingGate: pairingGate,
          ),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              secureStoreProvider.overrideWithValue(store),
              connectionDriverFactoryProvider.overrideWithValue(factory),
              clockProvider.overrideWithValue(() => fixedTestNow),
              qrScannerBuilderProvider.overrideWithValue(
                (context, onDetected) => const Center(child: Text('模拟扫码取景框')),
              ),
            ],
            child: const MaterialApp(home: HostListPage()),
          ),
        );
        await tester.pumpAndSettle();

        // Starts in empty hosts view; surfaces both QR and JSON paths upfront before tapping CTA.
        expect(find.text('尚未配对任何主机'), findsOneWidget);
        expect(find.textContaining('扫描二维码或粘贴配对 JSON'), findsOneWidget);
        expect(find.text('开始配对'), findsOneWidget);
        expect(
          find.byKey(const ValueKey('host-list-pair-button')),
          findsNothing,
        );
        await tester.tap(
          find.byKey(const ValueKey<String>('empty-hosts-pair-button')),
        );
        await tester.pumpAndSettle();

        // Switch to paste JSON tab.
        await tester.tap(find.text('粘贴配对 JSON'));
        await tester.pumpAndSettle();

        final payloadJson = buildTestMobilePairJson(
          hostKeyPair: hostKey,
          hostName: '工作室 Mac',
        );
        await tester.enterText(
          find.byKey(const ValueKey<String>('pairing-json-input')),
          payloadJson,
        );
        await tester.pump(); // Enable the submit button after the edit.
        await tester.tap(
          find.byKey(const ValueKey<String>('pairing-submit-json-button')),
        );
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 50));

        // Prominent 6-digit verification code is displayed while waiting on host.
        expect(find.text('请在主机确认 6 位核对码'), findsOneWidget);
        expect(find.text('042 719'), findsOneWidget);

        // After host approval, a slow keychain write must not offer a
        // cancellation that can no longer prevent the profile from being saved.
        final writeGate = Completer<void>();
        store.writeGate = writeGate;
        pairingGate.complete();
        await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 20)),
        );
        await tester.pump(const Duration(milliseconds: 50));
        expect(find.text('正在保存配对信息…'), findsOneWidget);
        expect(find.text('042 719'), findsNothing);
        expect(find.text('取消配对'), findsNothing);
        final container = ProviderScope.containerOf(
          tester.element(find.byType(HostListPage, skipOffstage: false)),
          listen: false,
        );
        final notifier = container.read(connectionProvider.notifier);
        await notifier.cancelPairing();
        expect(await notifier.pairWithRawJson(payloadJson), isNull);
        await tester.binding.handlePopRoute();
        await tester.pump();
        expect(find.text('正在保存配对信息…'), findsOneWidget);
        expect(container.read(hostProfilesProvider).hosts, isEmpty);
        writeGate.complete();
        await tester.pumpAndSettle();

        // Returned to paired hosts list with the newly paired host visible.
        expect(find.text('工作室 Mac'), findsOneWidget);
        expect(find.text('已配对主机（1）'), findsOneWidget);
        expect(
          find.byKey(const ValueKey('host-list-pair-button')),
          findsOneWidget,
        );
        expect(
          container.read(connectionProvider).pairing.stage,
          PairingStageStatus.succeeded,
        );
      },
    );

    testWidgets(
      'QR scanner callback triggers 6-digit verification code flow directly',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 73);
        final hostId = await hostKey.fingerprintHex();
        final pairingGate = Completer<void>();
        void Function(String)? capturedOnDetected;
        final transport = FakeRpcTransport();
        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.relayAcknowledge:
              t.respondSuccess(
                req.id,
                const RelayAcknowledgeResult(
                  acknowledged: true,
                  relayRevision: 'rev-001',
                ).toJson(),
              );
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '扫码主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host 0.1.0',
                  activeRuns: 0,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.projectList:
              t.respondSuccess(
                req.id,
                const ProjectListResult(projects: <ProjectSummary>[]).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                const ThreadListResult(threads: <ThreadSummary>[]).toJson(),
              );
            case RpcMethods.threadDraftOptions:
              t.respondSuccess(req.id, buildTestDraftOptions().toJson());
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(
            transport: transport,
            verificationCode: '885201',
            pairingGate: pairingGate,
          ),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              secureStoreProvider.overrideWithValue(store),
              connectionDriverFactoryProvider.overrideWithValue(factory),
              clockProvider.overrideWithValue(() => fixedTestNow),
              qrScannerBuilderProvider.overrideWithValue((context, onDetected) {
                capturedOnDetected = onDetected;
                return const Center(child: Text('模拟相机扫码预览'));
              }),
            ],
            child: const MaterialApp(home: HostListPage()),
          ),
        );
        await tester.pumpAndSettle();

        await tester.tap(
          find.byKey(const ValueKey<String>('empty-hosts-pair-button')),
        );
        await tester.pumpAndSettle();
        // BOT-09: Camera scanner must NOT auto-mount before explicit user opt-in.
        expect(find.text('模拟相机扫码预览'), findsNothing);
        expect(
          find.byKey(const ValueKey<String>('pairing-enable-camera-button')),
          findsOneWidget,
        );
        await tester.tap(
          find.byKey(const ValueKey<String>('pairing-enable-camera-button')),
        );
        await tester.pumpAndSettle();
        expect(find.text('模拟相机扫码预览'), findsOneWidget);

        // A single-shot scanner must be rearmed after an unrelated QR code.
        capturedOnDetected!('not-a-pairing-code');
        await tester.pumpAndSettle();
        expect(find.text('模拟相机扫码预览'), findsNothing);
        final retry = find.byKey(
          const ValueKey<String>('pairing-enable-camera-button'),
        );
        await tester.ensureVisible(retry);
        await tester.tap(retry);
        await tester.pumpAndSettle();
        expect(find.text('模拟相机扫码预览'), findsOneWidget);

        capturedOnDetected!(
          buildTestMobilePairJson(hostKeyPair: hostKey, hostName: '扫码主机'),
        );
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 50));

        expect(find.text('885 201'), findsOneWidget);

        pairingGate.complete();
        await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 20)),
        );
        await tester.pumpAndSettle();
        expect(find.text('扫码主机'), findsOneWidget);
      },
    );

    testWidgets(
      'displays revoked host alert banner, cleans up revoked host, and shows D4 reserved slots in detail',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 79);
        final hostId = await hostKey.fingerprintHex();

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(
            transport: FakeRpcTransport(),
            connectError: const SecureLinkException(
              SecureLinkErrorCode.revoked,
              'Device revoked by host.',
            ),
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
              hostName: '已撤销测试主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'revoked-token',
            );

        // Verify live Remote Terminal & APNs Offline Push sections on HostDetailPage.
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(home: HostDetailPage(hostId: hostId)),
          ),
        );
        await tester.pumpAndSettle();
        expect(find.text('远程终端'), findsOneWidget);
        expect(
          find.byKey(const ValueKey<String>('host-detail-terminal-row')),
          findsOneWidget,
        );
        expect(find.text('离线推送提醒（APNs）'), findsOneWidget);
        expect(
          find.byKey(const ValueKey<String>('host-detail-apns-enable-switch')),
          findsOneWidget,
        );

        // Now trigger connect -> receives device.revoked -> renders alert banner on AppShell.
        // Default 3-tab AppShell layout: 0=会话, 1=知识库, 2=主机.
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: const PigcodeMobileApp(
              autoBootstrap: false,
              initialTab: AppShell.hostsTab,
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(
          find.byKey(const ValueKey<String>('revoked-host-alert')),
          findsOneWidget,
        );
        expect(find.text('设备权限已被撤销'), findsOneWidget);

        await tester.tap(
          find.byKey(const ValueKey<String>('revoked-cleanup-button')),
        );
        await tester.pumpAndSettle();

        expect(
          find.byKey(const ValueKey<String>('revoked-host-alert')),
          findsNothing,
        );
        expect(find.text('尚未配对任何主机'), findsOneWidget);
      },
    );
  });
}
