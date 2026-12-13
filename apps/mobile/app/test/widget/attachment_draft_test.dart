import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/core/image_attachment_picker.dart';
import 'package:pigcode_mobile/features/sidebar/new_thread_sheet.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  late ProviderContainer container;
  late String host, other;
  late bool fail;
  late List<int> uploads;
  late List<ThreadCreateParams> creates;
  Completer<void>? uploadGate;
  Finder keyed(String key) => find.byKey(ValueKey<String>(key));

  Future<void> start(WidgetTester tester) async {
    final keys = [
      await testHostKeyPair(seedByte: 21),
      await testHostKeyPair(seedByte: 22),
    ];
    host = await keys.first.fingerprintHex();
    other = await keys.last.fingerprintHex();
    uploads = [];
    creates = [];
    fail = false;
    uploadGate = null;
    final drivers = FakeHostConnectionDriverFactory(
      driverBuilder: (index) {
        final transport = FakeRpcTransport();
        transport.onRequest = (req, t) async {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: container.read(hostProfilesProvider).selectedHostId!,
                  hostName: '测试',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.projectList:
              t.respondSuccess(
                req.id,
                ProjectListResult(
                  projects: [buildTestProject(id: 'p', name: '项目')],
                ).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                const ThreadListResult(threads: []).toJson(),
              );
            case RpcMethods.threadDraftOptions:
              t.respondSuccess(req.id, buildTestDraftOptions().toJson());
            case RpcMethods.attachmentUpload:
              uploads.add(index);
              final gate = uploadGate;
              uploadGate = null;
              if (gate != null) await gate.future;
              if (fail) {
                t.respondFailure(
                  req.id,
                  code: ErrorCode.internalError,
                  message: '图片上传失败',
                );
              } else {
                t.respondSuccess(
                  req.id,
                  AttachmentUploadResult(
                    attachment: ImageAttachmentRef(
                      id: 'a$index',
                      fileName: 'pic.png',
                      mimeType: 'image/png',
                      sizeBytes: 68,
                    ),
                  ).toJson(),
                );
              }
            case RpcMethods.threadCreate:
              creates.add(
                ThreadCreateParams.fromJson(
                  req.params! as Map<String, Object?>,
                ),
              );
              t.respondFailure(
                req.id,
                code: ErrorCode.agentUnavailable,
                message: 'test',
              );
          }
        };
        return FakeHostConnectionDriver(transport: transport);
      },
    );
    final picker = FakeImageAttachmentPicker(
      scriptedBatches: [
        [
          PickedImageAttachment(
            bytes: validTestPngBytes,
            fileName: 'pic.png',
            mimeType: 'image/png',
          ),
        ],
      ],
    );
    container = ProviderContainer(
      overrides: [
        secureStoreProvider.overrideWithValue(InMemorySecureStore()),
        connectionDriverFactoryProvider.overrideWithValue(drivers),
        imageAttachmentPickerProvider.overrideWithValue(picker),
      ],
    );
    addTearDown(container.dispose);
    for (final key in keys.reversed) {
      await container
          .read(hostProfilesProvider.notifier)
          .savePairedHost(
            hostId: await key.fingerprintHex(),
            hostName: '测试',
            hostPublicKey: key.publicKeyBase64Url,
            relayUrl: 'wss://relay.example.com/ws/v1/connect',
            relayToken: 'test',
          );
    }
    container.read(sidebarProvider);
    await container.read(connectionProvider.notifier).connectToHost(host);
    await tester.pumpWidget(
      UncontrolledProviderScope(
        container: container,
        child: const MaterialApp(
          home: Scaffold(body: NewThreadSheet(initialProjectId: 'p')),
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.enterText(keyed('new-thread-prompt-input'), '文字草稿');
    await tester.pump();
  }

  Future<void> pick(WidgetTester tester, {bool settle = true}) async {
    await tester.ensureVisible(keyed('new-thread-attach-image-button'));
    await tester.tap(keyed('new-thread-attach-image-button'));
    await tester.pumpAndSettle();
    await tester.tap(keyed('image-source-gallery'));
    if (settle) {
      await tester.pumpAndSettle();
    } else {
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 450));
    }
  }

  Future<void> changeConnection(WidgetTester tester, String hostId) async {
    final previous = container.read(connectionProvider).rpcSessionId;
    unawaited(
      container
          .read(connectionProvider.notifier)
          .connectToHost(hostId, restart: true),
    );
    for (var i = 0; i < 15; i++) {
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 5)),
      );
      await tester.pump(const Duration(milliseconds: 50));
      final connection = container.read(connectionProvider);
      if (connection.isReady && connection.rpcSessionId != previous) break;
    }
    expect(container.read(connectionProvider).activeHostId, hostId);
    expect(
      container.read(connectionProvider).rpcSessionId,
      isNot(previous),
      reason: container.read(connectionProvider).linkStatus.name,
    );
    await tester.pumpAndSettle();
  }

  bool enabled(WidgetTester tester, String key) =>
      tester.widget<ButtonStyleButton>(keyed(key)).onPressed != null;

  testWidgets('a failed image blocks text-only submission and can be retried', (
    tester,
  ) async {
    await start(tester);
    fail = true;
    await pick(tester);
    expect(uploads, [0]);
    expect(enabled(tester, 'new-thread-submit-button'), isFalse);
    fail = false;
    await tester.ensureVisible(keyed('staged-attachment-retry-new-att-1'));
    await tester.tap(keyed('staged-attachment-retry-new-att-1'));
    await tester.pumpAndSettle();
    expect(uploads, [0, 0]);
    expect(enabled(tester, 'new-thread-submit-button'), isTrue);
    expect(find.text('文字草稿'), findsOneWidget);
  });

  testWidgets(
    'reconnecting to the same host refreshes staging IDs and preserves text',
    (tester) async {
      await start(tester);
      await pick(tester);
      await changeConnection(tester, host);
      expect(uploads, [0, 1]);
      await tester.ensureVisible(keyed('new-thread-submit-button'));
      await tester.tap(keyed('new-thread-submit-button'));
      await tester.pumpAndSettle();
      expect(creates.single.attachmentIds, ['a1']);
      expect(creates.single.text, '文字草稿');
    },
  );

  testWidgets(
    'a host switch never uploads or submits the draft to another host',
    (tester) async {
      await start(tester);
      await pick(tester);
      await changeConnection(tester, other);
      expect(uploads, [0]);
      expect(enabled(tester, 'new-thread-submit-button'), isFalse);
      expect(enabled(tester, 'new-thread-attach-image-button'), isFalse);
      expect(find.text('文字草稿'), findsOneWidget);
    },
  );

  testWidgets(
    'an upload completing after removal cannot restore the image or its error',
    (tester) async {
      await start(tester);
      final gate = uploadGate = Completer<void>();
      fail = true;
      await pick(tester, settle: false);
      final remove = keyed('staged-attachment-remove-new-att-1');
      await tester.ensureVisible(remove);
      await tester.tap(remove);
      gate.complete();
      await tester.pumpAndSettle();
      expect(keyed('staged-attachment-strip'), findsNothing);
      expect(keyed('new-thread-attachment-error'), findsNothing);
      expect(enabled(tester, 'new-thread-submit-button'), isTrue);
    },
  );
}
