import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/app_shell.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/core/apns_bridge.dart';
import 'package:pigcode_mobile/core/image_attachment_picker.dart';
import 'package:pigcode_mobile/features/pairing/host_detail_page.dart';
import 'package:pigcode_mobile/features/sidebar/sidebar_page.dart';
import 'package:pigcode_mobile/features/terminal/terminal_page.dart';
import 'package:pigcode_mobile/features/thread/thread_page.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  group('Mobile M3 Widget Flows (All 4 Pillars)', () {
    testWidgets(
      'Pillar 1: SidebarPage, NewThreadSheet, and ThreadPage display multi-instance displayName & accentColor badges',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 141);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();

        const multiDraftOptions = ThreadDraftOptionsResult(
          defaultInstanceId: 'claude-work',
          instances: <AgentInstanceOption>[
            AgentInstanceOption(
              id: 'claude-work',
              agentId: 'claude',
              presetId: 'claude-code',
              displayName: 'Claude · 工作',
              accentColor: '#E11D48',
              available: true,
              models: <AgentModelOption>[
                AgentModelOption(
                  id: 'claude-sonnet-4-5',
                  displayName: 'Sonnet',
                ),
              ],
              supportedPermissionModes: <PermissionMode>[
                PermissionMode.fullAccess,
              ],
            ),
            AgentInstanceOption(
              id: 'codex-lab',
              agentId: 'codex',
              presetId: 'codex',
              displayName: 'Codex · 实验',
              accentColor: '#0EA5E9',
              available: true,
              supportedPermissionModes: <PermissionMode>[
                PermissionMode.fullAccess,
              ],
            ),
          ],
        );

        final workThread = ThreadSummary(
          id: 'th-work-1',
          hostId: hostId,
          projectId: 'proj-1',
          title: '多实例标识色展示',
          status: ThreadStatus.idle,
          pinned: false,
          archived: false,
          unread: false,
          readSeq: 1,
          latestSeq: 1,
          defaultAgentId: 'claude',
          defaultInstanceId: 'claude-work',
          permissionMode: PermissionMode.fullAccess,
          planMode: false,
          updatedAt: fixedTestNow.toIso8601String(),
        );

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '多实例主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 0,
                  remoteTerminalEnabled: true,
                ).toJson(),
              );
            case RpcMethods.projectList:
              t.respondSuccess(
                req.id,
                ProjectListResult(
                  projects: <ProjectSummary>[
                    buildTestProject(id: 'proj-1', name: 'Pigcode'),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                ThreadListResult(threads: <ThreadSummary>[workThread]).toJson(),
              );
            case RpcMethods.threadDraftOptions:
              t.respondSuccess(req.id, multiDraftOptions.toJson());
            case RpcMethods.threadSubscribe:
              t.respondSuccess(
                req.id,
                const ThreadSubscribeResult(
                  latestSeq: 0,
                  hasMore: false,
                  events: <ThreadEvent>[],
                ).toJson(),
              );
            case RpcMethods.threadUnsubscribe:
              t.respondSuccess(
                req.id,
                const ThreadUnsubscribeResult(unsubscribed: true).toJson(),
              );
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(transport: transport),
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
              hostName: '多实例主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-ui-accent',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const SidebarPage(),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // SidebarPage shows instance badge + accent color dot + custom displayName.
        expect(
          find.byKey(const ValueKey<String>('thread-instance-badge-th-work-1')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('agent-accent-dot-#e11d48')),
          findsOneWidget,
        );
        expect(find.textContaining('Claude · 工作'), findsOneWidget);

        // Open NewThreadSheet -> instance dropdown renders accent badge too.
        await tester.tap(
          find.byKey(const ValueKey<String>('sidebar-new-thread-fab')),
        );
        await tester.pumpAndSettle();
        expect(find.text('Claude · 工作'), findsWidgets);
        await tester.tap(find.byTooltip('关闭'));
        await tester.pumpAndSettle();

        // Open ThreadPage -> AppBar subtitle displays instance label + accent dot.
        await tester.tap(
          find.byKey(const ValueKey<String>('thread-item-th-work-1')),
        );
        await tester.pumpAndSettle();

        expect(
          find.byKey(const ValueKey<String>('thread-appbar-accent-#e11d48')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('thread-appbar-instance-label')),
          findsOneWidget,
        );
        expect(find.text('Claude · 工作'), findsOneWidget);
      },
    );

    testWidgets(
      'Pillar 2: ThreadPage uploads image, enforces 5 MiB guard, sends pure-image turn, lazy-loads thumbnail & opens lightbox',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 142);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final picker = FakeImageAttachmentPicker(
          scriptedBatches: <List<PickedImageAttachment>>[
            // First pick: oversized > 5 MiB -> rejected cleanly in UI.
            <PickedImageAttachment>[
              PickedImageAttachment(
                bytes: Uint8List(ProtocolConstants.mobileMaxImageBytes + 1),
                fileName: 'too-big.png',
                mimeType: 'image/png',
              ),
            ],
            // Second pick: valid 1x1 PNG -> uploaded and sent as pure-image message.
            <PickedImageAttachment>[
              PickedImageAttachment(
                bytes: validTestPngBytes,
                fileName: 'ui-bug.png',
                mimeType: 'image/png',
              ),
            ],
          ],
        );

        RunStartParams? sentRunParams;

        const existingAttachment = ImageAttachmentRef(
          id: 'att-history-1',
          fileName: 'history-shot.png',
          mimeType: 'image/png',
          sizeBytes: 68,
          width: 1280,
          height: 720,
        );

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '图片测试主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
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
            case RpcMethods.threadSubscribe:
              t.respondSuccess(
                req.id,
                const ThreadSubscribeResult(
                  latestSeq: 2,
                  hasMore: false,
                  events: <ThreadEvent>[
                    ThreadEvent(
                      seq: 1,
                      threadId: 'th-img-ui',
                      createdAt: '2026-12-04T09:00:00Z',
                      payload: ThreadEventPayloadMessageUser(
                        text: '请看这张历史截图',
                        attachments: <ImageAttachmentRef>[existingAttachment],
                      ),
                    ),
                    ThreadEvent(
                      seq: 2,
                      threadId: 'th-img-ui',
                      createdAt: '2026-12-04T09:00:02Z',
                      payload: ThreadEventPayloadMessageAssistant(
                        text: '已收到截图。',
                      ),
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadUpdate:
              t.respondSuccess(
                req.id,
                ThreadUpdateResult(
                  thread: buildTestThread(
                    id: 'th-img-ui',
                    hostId: hostId,
                    projectId: 'proj-1',
                    title: '图片会话',
                    readSeq: 2,
                    latestSeq: 2,
                  ),
                ).toJson(),
              );
            case RpcMethods.threadUnsubscribe:
              t.respondSuccess(
                req.id,
                const ThreadUnsubscribeResult(unsubscribed: true).toJson(),
              );
            case RpcMethods.attachmentRead:
              t.respondSuccess(
                req.id,
                AttachmentReadResult(
                  attachment: existingAttachment,
                  mimeType: 'image/png',
                  dataBase64: base64Encode(validTestPngBytes),
                ).toJson(),
              );
            case RpcMethods.attachmentUpload:
              t.respondSuccess(
                req.id,
                const AttachmentUploadResult(
                  attachment: ImageAttachmentRef(
                    id: 'att-new-99',
                    fileName: 'ui-bug.png',
                    mimeType: 'image/png',
                    sizeBytes: 68,
                    width: 1,
                    height: 1,
                  ),
                ).toJson(),
              );
            case RpcMethods.runStart:
              sentRunParams = RunStartParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                RunStartResult(
                  receipt: CommandReceipt(
                    commandId: sentRunParams!.commandId,
                    createdAt: fixedTestNow.toIso8601String(),
                    result: const <String, Object?>{'runId': 'run-img-ui'},
                  ),
                  runId: 'run-img-ui',
                  status: RunStatus.running,
                ).toJson(),
              );
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(transport: transport),
        );
        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            imageAttachmentPickerProvider.overrideWithValue(picker),
            uuidGeneratorProvider.overrideWithValue(() => 'uuid-ui-img'),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '图片测试主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-ui-img',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const ThreadPage(threadId: 'th-img-ui'),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // History user bubble lazy-loaded thumbnail via attachment.read; tapping opens lightbox.
        final thumb = find.byKey(
          const ValueKey<String>('user-attachment-thumb-att-history-1'),
        );
        expect(thumb, findsOneWidget);
        await tester.tap(thumb);
        await tester.pumpAndSettle();

        expect(
          find.byKey(const ValueKey<String>('image-attachment-lightbox')),
          findsOneWidget,
        );
        expect(find.text('history-shot.png'), findsOneWidget);
        expect(find.textContaining('1280 × 720'), findsOneWidget);

        await tester.tap(
          find.byKey(const ValueKey<String>('image-lightbox-close')),
        );
        await tester.pumpAndSettle();

        // Attempt oversized image (> 5 MiB) -> shows Chinese error feedback.
        await tester.tap(
          find.byKey(const ValueKey<String>('thread-attach-image-button')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('image-source-gallery')),
        );
        await tester.pumpAndSettle();
        expect(find.textContaining('5 MB'), findsOneWidget);

        // Attach valid image -> staged thumbnail appears -> pure-image send works!
        await tester.tap(
          find.byKey(const ValueKey<String>('thread-attach-image-button')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('image-source-gallery')),
        );
        await tester.pumpAndSettle();

        expect(
          find.byKey(const ValueKey<String>('staged-attachment-strip')),
          findsOneWidget,
        );

        await tester.tap(
          find.byKey(const ValueKey<String>('thread-send-button')),
        );
        await tester.pumpAndSettle();

        expect(sentRunParams, isNotNull);
        expect(sentRunParams!.text, equals(''));
        expect(sentRunParams!.attachmentIds, equals(<String>['att-new-99']));
        expect(
          find.byKey(const ValueKey<String>('staged-attachment-strip')),
          findsNothing,
        );

        // Cleanly unmount so active turn 1s timer cancels before teardown.
        await tester.pumpWidget(const SizedBox.shrink());
        await tester.pump();
      },
    );

    testWidgets(
      'Pillar 3: HostDetailPage toggles APNs push registration and AppShell routes notification taps to ThreadPage',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 143);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final hexToken = 'b' * 64;
        final fakeBridge = FakeApnsPlatformBridge(
          isSupported: true,
          grantPermission: true,
          environment: RelayApnsEnvironment.production,
          bundleId: 'com.pigcode.mobile',
          cachedToken: hexToken,
        );

        final registered = <PushRegisterParams>[];
        var unregistered = 0;

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '推送主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 0,
                  apnsEnabled: true,
                  apnsEnvironments: const <RelayApnsEnvironment>[
                    RelayApnsEnvironment.production,
                  ],
                  remoteTerminalEnabled: true,
                ).toJson(),
              );
            case RpcMethods.projectList:
              t.respondSuccess(
                req.id,
                ProjectListResult(
                  projects: <ProjectSummary>[
                    buildTestProject(id: 'proj-1', name: 'Pigcode'),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                ThreadListResult(
                  threads: <ThreadSummary>[
                    buildTestThread(
                      id: 'th-deeplink-1',
                      hostId: hostId,
                      projectId: 'proj-1',
                      title: '离线审批会话',
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadDraftOptions:
              t.respondSuccess(req.id, buildTestDraftOptions().toJson());
            case RpcMethods.threadSubscribe:
              t.respondSuccess(
                req.id,
                const ThreadSubscribeResult(
                  latestSeq: 0,
                  hasMore: false,
                  events: <ThreadEvent>[],
                ).toJson(),
              );
            case RpcMethods.threadUnsubscribe:
              t.respondSuccess(
                req.id,
                const ThreadUnsubscribeResult(unsubscribed: true).toJson(),
              );
            case RpcMethods.pushRegister:
              registered.add(
                PushRegisterParams.fromJson(
                  req.params! as Map<String, Object?>,
                ),
              );
              t.respondSuccess(
                req.id,
                const PushRegisterResult(
                  registered: true,
                  apnsEnabled: true,
                  environments: <RelayApnsEnvironment>[
                    RelayApnsEnvironment.production,
                  ],
                ).toJson(),
              );
            case RpcMethods.pushUnregister:
              unregistered += 1;
              t.respondSuccess(
                req.id,
                const PushUnregisterResult(unregistered: true).toJson(),
              );
            case RpcMethods.kbList:
              t.respondSuccess(
                req.id,
                const KbListResult(kbs: <KbSummary>[]).toJson(),
              );
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                const BotListResult(
                  bots: <BotSummary>[],
                  estop: BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'Unused test RPC',
              );
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(transport: transport),
        );
        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            apnsBridgeProvider.overrideWithValue(fakeBridge),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '推送主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-apns-ui',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        // 1. HostDetailPage APNs controls.
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: HostDetailPage(hostId: hostId),
            ),
          ),
        );
        await tester.pumpAndSettle();

        final enableSwitch = find.byKey(
          const ValueKey<String>('host-detail-apns-enable-switch'),
        );
        await tester.scrollUntilVisible(
          enableSwitch,
          180,
          scrollable: find.byType(Scrollable).first,
        );
        await tester.pumpAndSettle();
        expect(find.text('中继可用').hitTestable(), findsOneWidget);
        expect(enableSwitch.hitTestable(), findsOneWidget);
        await tester.tap(enableSwitch);
        await tester.pumpAndSettle();

        expect(registered, hasLength(1));
        expect(registered.single.deviceToken, equals(hexToken));
        expect(
          find.byKey(
            const ValueKey<String>('host-detail-apns-approvals-switch'),
          ),
          findsOneWidget,
        );
        expect(
          find.byKey(
            const ValueKey<String>('host-detail-apns-completed-switch'),
          ),
          findsOneWidget,
        );

        await tester.tap(enableSwitch);
        await tester.pumpAndSettle();
        expect(unregistered, equals(1));

        // 2. AppShell notification tap routes straight to target ThreadPage.
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const AppShell(
                autoBootstrap: false,
                initialTab: AppShell.hostsTab,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        fakeBridge.emitNotificationTap(
          ApnsNotificationTap(
            hostId: hostId,
            threadId: 'th-deeplink-1',
            requestId: 'req-42',
          ),
        );
        await tester.pumpAndSettle();

        expect(find.byType(ThreadPage), findsOneWidget);
        expect(find.text('离线审批会话'), findsWidgets);
      },
    );

    testWidgets(
      'Pillar 4: TerminalPage displays cwdLabel, renders output, sends CTRL+C via accessory bar, handles exit & closes on pop',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 144);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();

        final writes = <TerminalWriteParams>[];
        final closes = <TerminalCloseParams>[];

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '终端主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 0,
                  remoteTerminalEnabled: true,
                ).toJson(),
              );
            case RpcMethods.projectList:
              t.respondSuccess(
                req.id,
                ProjectListResult(
                  projects: <ProjectSummary>[
                    buildTestProject(
                      id: 'proj-term',
                      name: 'Pigcode 主仓',
                      rootPath: '/Users/secret/private-host-path',
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                const ThreadListResult(threads: <ThreadSummary>[]).toJson(),
              );
            case RpcMethods.threadDraftOptions:
              t.respondSuccess(req.id, buildTestDraftOptions().toJson());
            case RpcMethods.terminalOpen:
              final p = TerminalOpenParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                TerminalOpenResult(
                  sessionId: 'term-ui-1',
                  projectId: p.projectId,
                  worktreeId: p.worktreeId,
                  cwdLabel: 'Pigcode 主仓 · main',
                  cols: p.cols,
                  rows: p.rows,
                ).toJson(),
              );
            case RpcMethods.terminalWrite:
              writes.add(
                TerminalWriteParams.fromJson(
                  req.params! as Map<String, Object?>,
                ),
              );
              t.respondSuccess(
                req.id,
                const TerminalWriteResult(accepted: true).toJson(),
              );
            case RpcMethods.terminalResize:
              final p = TerminalResizeParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                TerminalResizeResult(cols: p.cols, rows: p.rows).toJson(),
              );
            case RpcMethods.terminalClose:
              closes.add(
                TerminalCloseParams.fromJson(
                  req.params! as Map<String, Object?>,
                ),
              );
              t.respondSuccess(
                req.id,
                const TerminalCloseResult(closed: true).toJson(),
              );
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(transport: transport),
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
              hostName: '终端主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-term-ui',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        // Launch TerminalPage from SidebarPage AppBar terminal button.
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.dark(),
              home: const SidebarPage(),
            ),
          ),
        );
        await tester.pumpAndSettle();

        await tester.tap(
          find.byKey(const ValueKey<String>('sidebar-terminal-button')),
        );
        await tester.pumpAndSettle();

        expect(find.byType(TerminalPage), findsOneWidget);
        expect(find.text('Pigcode 主仓 · main'), findsOneWidget);
        expect(find.textContaining('/Users/secret'), findsNothing);

        // Deliver terminal output into xterm emulator.
        transport.deliverTerminalOutput(
          sessionId: 'term-ui-1',
          seq: 1,
          data: 'pigcode\$ ls\r\nCargo.toml\r\n',
        );
        await tester.pumpAndSettle();
        expect(
          container
              .read(terminalProvider.notifier)
              .terminal
              .buffer
              .lines[0]
              .getText(),
          contains('pigcode\$ ls'),
        );

        // Tap sticky CTRL -> tap ^C -> sends \x03.
        await tester.tap(
          find.byKey(const ValueKey<String>('terminal-key-ctrl')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('terminal-key-ctrl-c')),
        );
        await tester.pumpAndSettle();
        expect(writes.any((w) => w.data == '\x03'), isTrue);

        // Tap ESC -> sends \x1b.
        await tester.tap(
          find.byKey(const ValueKey<String>('terminal-key-esc')),
        );
        await tester.pumpAndSettle();
        expect(writes.any((w) => w.data == '\x1b'), isTrue);

        // Deliver terminal.exit -> displays exited banner, then restart re-opens cleanly.
        transport.deliverTerminalExit(sessionId: 'term-ui-1', exitCode: 0);
        await tester.pumpAndSettle();
        expect(find.text('终端进程已退出'), findsOneWidget);

        await tester.tap(
          find.byKey(const ValueKey<String>('terminal-restart-button')),
        );
        await tester.pumpAndSettle();
        expect(container.read(terminalProvider).isActive, isTrue);

        // Pop back -> closes remote terminal session via terminal.close.
        Navigator.of(tester.element(find.byType(TerminalPage))).pop();
        await tester.pumpAndSettle();
        expect(closes.any((c) => c.sessionId == 'term-ui-1'), isTrue);
      },
    );

    testWidgets(
      'Pillar 3 cold-start: an initial APNs tap opens the archived thread on its paired host',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKeyA = await testHostKeyPair(seedByte: 145);
        final hostIdA = await hostKeyA.fingerprintHex();
        final hostKeyB = await testHostKeyPair(seedByte: 146);
        final hostIdB = await hostKeyB.fingerprintHex();

        // Seed two persisted hosts in SecureStore with hostA selected, while
        // the cold-start APNs tap targets hostB + th-cold-b.
        final seedContainer = ProviderContainer(
          overrides: <Override>[secureStoreProvider.overrideWithValue(store)],
        );
        await seedContainer
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostIdA,
              hostName: '主机 A',
              hostPublicKey: hostKeyA.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-cold-a',
            );
        await seedContainer
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostIdB,
              hostName: '主机 B',
              hostPublicKey: hostKeyB.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-cold-b',
            );
        await seedContainer
            .read(hostProfilesProvider.notifier)
            .selectHost(hostIdA);
        seedContainer.dispose();

        FakeHostConnectionDriver buildHostDriver() {
          final transport = FakeRpcTransport();
          final driver = FakeHostConnectionDriver(transport: transport);
          transport.onRequest = (req, t) {
            final hostId = driver.state.welcome!.hostId;
            final hostName = hostId == hostIdB ? '主机 B' : '主机 A';
            switch (req.method) {
              case RpcMethods.hostStatus:
                t.respondSuccess(
                  req.id,
                  HostStatusResult(
                    hostId: hostId,
                    hostName: hostName,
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
                    projects: <ProjectSummary>[
                      buildTestProject(id: 'proj-b', name: '项目 B'),
                    ],
                  ).toJson(),
                );
              case RpcMethods.threadList:
                t.respondSuccess(
                  req.id,
                  const ThreadListResult(threads: <ThreadSummary>[]).toJson(),
                );
              case RpcMethods.threadDraftOptions:
                t.respondSuccess(req.id, buildTestDraftOptions().toJson());
              case RpcMethods.threadSubscribe:
                t.respondSuccess(
                  req.id,
                  ThreadSubscribeResult(
                    latestSeq: 0,
                    hasMore: false,
                    events: const <ThreadEvent>[],
                    thread: buildTestThread(
                      id: 'th-cold-b',
                      hostId: hostId,
                      projectId: 'proj-b',
                      title: '冷启动直达归档 B',
                      archived: true,
                    ),
                  ).toJson(),
                );
              case RpcMethods.threadUnsubscribe:
                t.respondSuccess(
                  req.id,
                  const ThreadUnsubscribeResult(unsubscribed: true).toJson(),
                );
              case RpcMethods.kbList:
                t.respondSuccess(
                  req.id,
                  const KbListResult(kbs: <KbSummary>[]).toJson(),
                );
              case RpcMethods.botList:
                t.respondSuccess(
                  req.id,
                  const BotListResult(
                    bots: <BotSummary>[],
                    estop: BotEstopStatus(engaged: false),
                  ).toJson(),
                );
              case RpcMethods.botItemList:
                t.respondSuccess(
                  req.id,
                  const BotItemListResult(items: <BotItemSummary>[]).toJson(),
                );
              default:
                t.respondFailure(
                  req.id,
                  code: ErrorCode.methodNotFound,
                  message: 'Unused test RPC',
                );
            }
          };
          return driver;
        }

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => buildHostDriver(),
        );
        final coldBridge = FakeApnsPlatformBridge(
          initialTap: ApnsNotificationTap(
            hostId: hostIdB,
            threadId: 'th-cold-b',
          ),
        );

        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            apnsBridgeProvider.overrideWithValue(coldBridge),
          ],
        );
        addTearDown(container.dispose);

        // Mount cold-start AppShell with autoBootstrap: true (uninitialized hostProfiles).
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const AppShell(autoBootstrap: true, initialTab: 0),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(
          container.read(connectionProvider).activeHostId,
          equals(hostIdB),
        );
        expect(find.byType(ThreadPage), findsOneWidget);
        expect(container.read(threadProvider).threadId, equals('th-cold-b'));
        expect(find.text('冷启动直达归档 B'), findsOneWidget);
        expect(
          find.byKey(const ValueKey<String>('thread-archived-readonly-banner')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('thread-composer-input')),
          findsNothing,
        );
      },
    );
  });
}
