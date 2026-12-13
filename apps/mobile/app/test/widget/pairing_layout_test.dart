import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/pairing/host_detail_page.dart';
import 'package:pigcode_mobile/features/pairing/host_list_page.dart';
import 'package:pigcode_mobile/features/pairing/pairing_page.dart';
import 'package:pigcode_mobile/state/providers.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  testWidgets('相机被拒绝后可直接改用粘贴，过时的扫码结果不能发起连接', (tester) async {
    late void Function(String) lateCapture;
    await tester.pumpWidget(
      ProviderScope(
        overrides: [
          secureStoreProvider.overrideWithValue(InMemorySecureStore()),
          qrScannerBuilderProvider.overrideWithValue((context, onDetected) {
            lateCapture = onDetected;
            return const Text('未获得相机权限');
          }),
        ],
        child: MaterialApp(
          theme: PigcodeTheme.light(),
          home: const PairingPage(),
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(
      find.byKey(const ValueKey('pairing-enable-camera-button')),
    );
    await tester.pumpAndSettle();
    expect(find.text('未获得相机权限'), findsOneWidget);
    expect(find.textContaining('对准二维码'), findsNothing);
    final fallback = find.byKey(
      const ValueKey('pairing-switch-to-paste-button'),
    );
    await tester.ensureVisible(fallback);
    await tester.tap(fallback);
    await tester.pumpAndSettle();
    lateCapture('invalid');
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('pairing-json-input')), findsOneWidget);
    expect(find.textContaining('配对信息无效'), findsNothing);
  });

  testWidgets('切换配对方式或修正输入会清除旧错误，保留设备名和原输入', (tester) async {
    await tester.pumpWidget(
      ProviderScope(
        overrides: [
          secureStoreProvider.overrideWithValue(InMemorySecureStore()),
          clockProvider.overrideWithValue(() => fixedTestNow),
        ],
        child: MaterialApp(
          theme: PigcodeTheme.light(),
          home: const PairingPage(initialPasteMode: true),
        ),
      ),
    );
    await tester.pumpAndSettle();
    final name = find.byKey(const ValueKey('pairing-device-name-field'));
    final field = find.byKey(const ValueKey('pairing-json-input'));
    final submit = find.byKey(const ValueKey('pairing-submit-json-button'));
    final error = find.textContaining('配对信息无效');
    await tester.enterText(name, 'QA 手机');
    await tester.enterText(field, 'bad');
    await tester.pump();
    await tester.tap(submit);
    await tester.pumpAndSettle();
    expect(error, findsOneWidget);
    await tester.tap(find.text('扫码配对'));
    await tester.pumpAndSettle();
    expect(error, findsNothing);
    expect(find.text('QA 手机'), findsOneWidget);
    await tester.tap(find.text('粘贴配对 JSON'));
    await tester.pumpAndSettle();
    expect(find.text('bad'), findsOneWidget);
    await tester.tap(submit);
    await tester.pumpAndSettle();
    expect(error, findsOneWidget);
    await tester.enterText(field, 'new');
    await tester.pumpAndSettle();
    expect(error, findsNothing);
  });

  testWidgets('小屏大字能读到完整主机名、指纹、地址和复制操作', (tester) async {
    tester.view.physicalSize = const Size(320, 568);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    final container = ProviderContainer(
      overrides: [
        secureStoreProvider.overrideWithValue(InMemorySecureStore()),
        connectionDriverFactoryProvider.overrideWithValue(
          FakeHostConnectionDriverFactory(
            driverBuilder: (_) =>
                FakeHostConnectionDriver(transport: FakeRpcTransport()),
          ),
        ),
        clockProvider.overrideWithValue(() => fixedTestNow),
      ],
    );
    addTearDown(container.dispose);
    final host = await testHostKeyPair(seedByte: 78);
    final hostId = await host.fingerprintHex();
    const address = 'wss://relay.example.com/ws/v1/connect';
    const name = 'Pigcode 测试主机';
    await container
        .read(hostProfilesProvider.notifier)
        .savePairedHost(
          hostId: hostId,
          hostName: name,
          hostPublicKey: host.publicKeyBase64Url,
          relayUrl: address,
          relayToken: 'test-only',
        );
    await tester.pumpWidget(
      UncontrolledProviderScope(
        container: container,
        child: MaterialApp(
          theme: PigcodeTheme.dark(),
          builder: (context, child) => MediaQuery(
            data: MediaQuery.of(
              context,
            ).copyWith(textScaler: const TextScaler.linear(2.1)),
            child: child!,
          ),
          home: const HostListPage(),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
    expect(tester.widget<Text>(find.text(name)).maxLines, isNot(1));
    await tester.tap(find.byTooltip('主机详情'));
    await tester.pumpAndSettle();
    expect(find.byType(HostDetailPage), findsOneWidget);
    expect(tester.takeException(), isNull);
    expect(find.byTooltip('复制主机指纹').hitTestable(), findsOneWidget);
    final label = tester.getRect(find.text('中继地址'));
    final value = tester.getRect(find.text(address));
    expect(value.top, greaterThanOrEqualTo(label.bottom));
    expect(value.left, closeTo(label.left, 1));
    expect(value.width, greaterThan(260));
  });

  for (final size in [
    const Size(320, 568),
    const Size(375, 667),
    const Size(667, 375),
  ]) {
    testWidgets('大字号下扫码、粘贴与核对码均可见 $size', (tester) async {
      tester.view.physicalSize = size;
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      final hostKey = await testHostKeyPair(seedByte: 75);
      final gate = Completer<void>();
      var cameraStarts = 0;
      final driver = FakeHostConnectionDriverFactory(
        driverBuilder: (_) => FakeHostConnectionDriver(
          transport: FakeRpcTransport(),
          verificationCode: '903142',
          pairingGate: gate,
        ),
      );
      await tester.pumpWidget(
        ProviderScope(
          overrides: [
            secureStoreProvider.overrideWithValue(InMemorySecureStore()),
            connectionDriverFactoryProvider.overrideWithValue(driver),
            clockProvider.overrideWithValue(() => fixedTestNow),
            qrScannerBuilderProvider.overrideWithValue((context, onDetected) {
              cameraStarts++;
              return const SizedBox.shrink();
            }),
          ],
          child: MaterialApp(
            theme: PigcodeTheme.dark(),
            builder: (context, child) => MediaQuery(
              data: MediaQuery.of(
                context,
              ).copyWith(textScaler: const TextScaler.linear(2.1)),
              child: child!,
            ),
            home: const PairingPage(),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      final useJson = find.byKey(
        const ValueKey<String>('pairing-switch-to-paste-button'),
      );
      await tester.scrollUntilVisible(
        useJson,
        160,
        scrollable: find.byType(Scrollable).first,
      );
      await tester.pumpAndSettle();
      expect(useJson.hitTestable(), findsOneWidget);
      await tester.tap(useJson);
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(cameraStarts, 0);
      final submit = find.byKey(
        const ValueKey<String>('pairing-submit-json-button'),
      );
      await tester.scrollUntilVisible(
        submit,
        160,
        scrollable: find.byType(Scrollable).first,
      );
      await tester.pumpAndSettle();
      expect(tester.widget<FilledButton>(submit).onPressed, isNull);
      final field = find.byKey(const ValueKey<String>('pairing-json-input'));
      await tester.enterText(
        field,
        buildTestMobilePairJson(hostKeyPair: hostKey, hostName: '小屏手机配对主机'),
      );
      await tester.pumpAndSettle();
      await tester.scrollUntilVisible(
        submit,
        160,
        scrollable: find.byType(Scrollable).first,
      );
      await tester.pumpAndSettle();
      await tester.tap(submit);
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));
      expect(tester.takeException(), isNull);
      final code = find.byKey(
        const ValueKey<String>('pairing-verification-code'),
      );
      expect(code, findsOneWidget);
      expect(find.text('903 142'), findsOneWidget);
      final cancel = find.byKey(
        const ValueKey<String>('pairing-cancel-button'),
      );
      await tester.ensureVisible(cancel);
      await tester.pumpAndSettle();
      expect(cancel.hitTestable(), findsOneWidget);
      await tester.tap(cancel);
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(cameraStarts, 0);
      gate.complete();
      await tester.pumpWidget(const SizedBox.shrink());
    });
  }
}
