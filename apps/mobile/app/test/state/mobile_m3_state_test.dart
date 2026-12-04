import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/core/agent_accent_badge.dart';
import 'package:pigcode_mobile/core/apns_bridge.dart';
import 'package:pigcode_mobile/features/thread/timeline_turns.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  group('Pillar 1: Multi-instance accent colors & passive draftOptions', () {
    test(
      'parseHexAccentColor parses #RRGGBB / #RGB safely and rejects invalid input',
      () {
        expect(parseHexAccentColor('#E11D48'), equals(const Color(0xFFE11D48)));
        expect(parseHexAccentColor('0ea5e9'), equals(const Color(0xFF0EA5E9)));
        expect(parseHexAccentColor('#0f8'), equals(const Color(0xFF00FF88)));
        expect(parseHexAccentColor(null), isNull);
        expect(parseHexAccentColor(''), isNull);
        expect(parseHexAccentColor('#ZZZZZZ'), isNull);
        expect(parseHexAccentColor('red'), isNull);
      },
    );

    test(
      'SidebarNotifier passively hydrates draftOptions on connect exposing accentColor & presetId',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 131);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();

        const multiInstanceOptions = ThreadDraftOptionsResult(
          defaultInstanceId: 'claude-work',
          instances: <AgentInstanceOption>[
            AgentInstanceOption(
              id: 'claude-work',
              agentId: 'claude',
              presetId: 'claude-code',
              displayName: 'Claude · 工作区',
              accentColor: '#E11D48',
              available: true,
              supportedPermissionModes: <PermissionMode>[
                PermissionMode.fullAccess,
              ],
            ),
            AgentInstanceOption(
              id: 'claude-personal',
              agentId: 'claude',
              presetId: 'claude-code',
              displayName: 'Claude · 个人',
              accentColor: '#0EA5E9',
              available: true,
              supportedPermissionModes: <PermissionMode>[
                PermissionMode.fullAccess,
              ],
            ),
          ],
        );

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '测试主机',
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
                    buildTestProject(id: 'proj-1', name: 'Pigcode'),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                const ThreadListResult(threads: <ThreadSummary>[]).toJson(),
              );
            case RpcMethods.threadDraftOptions:
              t.respondSuccess(req.id, multiInstanceOptions.toJson());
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
              hostName: '测试主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-accent',
            );

        container.read(sidebarProvider);
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 25));

        final sidebar = container.read(sidebarProvider);
        expect(sidebar.hasMultipleAgentInstances, isTrue);
        final work = sidebar.findAgentInstance('claude-work');
        final personal = sidebar.findAgentInstance('claude-personal');
        expect(work?.displayName, equals('Claude · 工作区'));
        expect(work?.accentColor, equals('#E11D48'));
        expect(work?.presetId, equals('claude-code'));
        expect(personal?.accentColor, equals('#0EA5E9'));
      },
    );
  });

  group('Pillar 2: Image attachment upload, 5 MiB guard, pure-image & LRU read', () {
    test(
      'rejects > 5 MiB uploads locally, uploads valid image, supports pure-image send & LRU read/retry',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 132);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        AttachmentUploadParams? uploadedParams;
        RunStartParams? startedParams;
        var readCalls = 0;
        var failFirstRead = true;

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '测试主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 0,
                ).toJson(),
              );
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
            case RpcMethods.attachmentUpload:
              uploadedParams = AttachmentUploadParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                const AttachmentUploadResult(
                  attachment: ImageAttachmentRef(
                    id: 'att-uploaded-1',
                    fileName: 'diagram.png',
                    mimeType: 'image/png',
                    sizeBytes: 68,
                    width: 1,
                    height: 1,
                  ),
                ).toJson(),
              );
            case RpcMethods.attachmentRead:
              readCalls += 1;
              final params = AttachmentReadParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              if (failFirstRead) {
                failFirstRead = false;
                t.respondFailure(
                  req.id,
                  code: ErrorCode.internalError,
                  message: '临时读取失败',
                );
                return;
              }
              t.respondSuccess(
                req.id,
                AttachmentReadResult(
                  attachment: ImageAttachmentRef(
                    id: params.attachmentId,
                    fileName: 'remote.png',
                    mimeType: 'image/png',
                    sizeBytes: validTestPngBytes.length,
                    width: 1,
                    height: 1,
                  ),
                  mimeType: 'image/png',
                  dataBase64: base64Encode(validTestPngBytes),
                ).toJson(),
              );
            case RpcMethods.runStart:
              startedParams = RunStartParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                RunStartResult(
                  receipt: CommandReceipt(
                    commandId: startedParams!.commandId,
                    createdAt: fixedTestNow.toIso8601String(),
                    result: const <String, Object?>{'runId': 'run-img-1'},
                  ),
                  runId: 'run-img-1',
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
            uuidGeneratorProvider.overrideWithValue(() => 'uuid-img-run'),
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
              relayToken: 'tok-img',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        final notifier = container.read(threadProvider.notifier);
        await notifier.openThread('th-img');

        // 5 MiB + 1 byte must fail locally BEFORE hitting RPC.
        final oversized = Uint8List(ProtocolConstants.mobileMaxImageBytes + 1);
        await expectLater(
          () => notifier.uploadAttachment(
            bytes: oversized,
            fileName: 'huge.png',
            mimeType: 'image/png',
          ),
          throwsFormatException,
        );
        expect(uploadedParams, isNull);

        // Valid upload succeeds, seeds LRU cache, and supports pure-image send.
        final ref = await notifier.uploadAttachment(
          bytes: validTestPngBytes,
          fileName: 'diagram.png',
          mimeType: 'image/png',
        );
        expect(ref.id, equals('att-uploaded-1'));
        expect(uploadedParams?.threadId, equals('th-img'));
        expect(
          container
              .read(threadProvider)
              .attachmentCache['att-uploaded-1']
              ?.status,
          equals(AttachmentLoadStatus.loaded),
        );

        final runRes = await notifier.sendMessage(
          '',
          attachmentIds: <AttachmentId>[ref.id],
        );
        expect(runRes?.runId, equals('run-img-1'));
        expect(startedParams?.text, equals(''));
        expect(
          startedParams?.attachmentIds,
          equals(<String>['att-uploaded-1']),
        );

        // Lazy attachment.read: error -> forceRetry -> cached hit without extra RPC.
        await notifier.loadAttachment('att-remote-1');
        expect(
          container
              .read(threadProvider)
              .attachmentCache['att-remote-1']
              ?.status,
          equals(AttachmentLoadStatus.error),
        );
        expect(readCalls, equals(1));

        await notifier.loadAttachment('att-remote-1', forceRetry: true);
        expect(
          container
              .read(threadProvider)
              .attachmentCache['att-remote-1']
              ?.status,
          equals(AttachmentLoadStatus.loaded),
        );
        expect(readCalls, equals(2));

        // Second load hits cache without extra RPC.
        await notifier.loadAttachment('att-remote-1');
        expect(readCalls, equals(2));
      },
    );

    test(
      'buildTimelineTurns pairs pure-image MessageUser with following RunStarted into one turn',
      () {
        const attachment = ImageAttachmentRef(
          id: 'att-pure-1',
          fileName: 'screenshot.png',
          mimeType: 'image/png',
          sizeBytes: 1200,
          width: 390,
          height: 844,
        );
        final turns = buildTimelineTurns(const <ThreadEvent>[
          ThreadEvent(
            seq: 1,
            threadId: 'th-pure',
            createdAt: '2026-12-04T10:00:00Z',
            payload: ThreadEventPayloadMessageUser(
              text: '',
              attachments: <ImageAttachmentRef>[attachment],
            ),
          ),
          ThreadEvent(
            seq: 2,
            threadId: 'th-pure',
            runId: 'run-pure',
            createdAt: '2026-12-04T10:00:01Z',
            payload: ThreadEventPayloadRunStarted(),
          ),
          ThreadEvent(
            seq: 3,
            threadId: 'th-pure',
            runId: 'run-pure',
            createdAt: '2026-12-04T10:00:03Z',
            payload: ThreadEventPayloadMessageAssistant(text: '已分析截图内容。'),
          ),
          ThreadEvent(
            seq: 4,
            threadId: 'th-pure',
            runId: 'run-pure',
            createdAt: '2026-12-04T10:00:04Z',
            payload: ThreadEventPayloadRunCompleted(),
          ),
        ]);

        expect(turns, hasLength(1));
        expect(turns.single.runId, equals('run-pure'));
        expect(turns.single.userText, isNull);
        expect(
          turns.single.userAttachments,
          equals(<ImageAttachmentRef>[attachment]),
        );
        expect(turns.single.answer, equals('已分析截图内容。'));
      },
    );
  });

  group('Pillar 3: PushNotifier APNs persistence, RPC sync & deep-link', () {
    test(
      'persists per-host preferences, registers/updates/unregisters over RPC, and queues deep-link tap',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 133);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final fakeBridge = FakeApnsPlatformBridge(
          isSupported: true,
          grantPermission: true,
          environment: RelayApnsEnvironment.sandbox,
          bundleId: 'com.pigcode.mobile',
        );

        final registerCalls = <PushRegisterParams>[];
        var unregisterCalls = 0;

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
                    RelayApnsEnvironment.sandbox,
                    RelayApnsEnvironment.production,
                  ],
                  remoteTerminalEnabled: true,
                ).toJson(),
              );
            case RpcMethods.pushRegister:
              registerCalls.add(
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
                    RelayApnsEnvironment.sandbox,
                  ],
                ).toJson(),
              );
            case RpcMethods.pushUnregister:
              unregisterCalls += 1;
              t.respondSuccess(
                req.id,
                const PushUnregisterResult(unregistered: true).toJson(),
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
              relayToken: 'tok-push',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        final pushNotifier = container.read(pushProvider.notifier);
        await pushNotifier.setHostPushEnabled(hostId, true);
        expect(
          container.read(pushProvider).preferencesFor(hostId).enabled,
          isTrue,
        );
        // Token not emitted yet -> waiting on system token.
        expect(registerCalls, isEmpty);

        // Emit native APNs hex token -> automatically invokes push.register.
        final hexToken = 'a' * 64;
        fakeBridge.emitToken(hexToken);
        await Future<void>.delayed(const Duration(milliseconds: 25));

        expect(registerCalls, hasLength(1));
        expect(registerCalls.single.deviceToken, equals(hexToken));
        expect(
          registerCalls.single.environment,
          equals(RelayApnsEnvironment.sandbox),
        );
        expect(registerCalls.single.notifyApprovals, isTrue);
        expect(registerCalls.single.notifyRunCompleted, isTrue);
        expect(registerCalls.single.notifyRunFailed, isTrue);
        expect(container.read(pushProvider).isRegistered(hostId), isTrue);

        // Update granular filter -> re-registers with updated flag.
        await pushNotifier.updateHostPreferences(
          hostId,
          notifyRunCompleted: false,
        );
        expect(registerCalls, hasLength(2));
        expect(registerCalls.last.notifyRunCompleted, isFalse);

        // Disable APNs -> invokes push.unregister & persists enabled=false.
        await pushNotifier.setHostPushEnabled(hostId, false);
        expect(unregisterCalls, equals(1));
        expect(
          container.read(pushProvider).preferencesFor(hostId).enabled,
          isFalse,
        );

        // Emit notification tap -> queued and consumable once.
        fakeBridge.emitNotificationTap(
          ApnsNotificationTap(
            hostId: hostId,
            threadId: 'th-push-target',
            runId: 'run-7',
            requestId: 'req-9',
          ),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        final tap = pushNotifier.consumePendingDeepLink();
        expect(tap?.hostId, equals(hostId));
        expect(tap?.threadId, equals('th-push-target'));
        expect(pushNotifier.consumePendingDeepLink(), isNull);
      },
    );

    test(
      'cold-restart with persisted APNs enabled refreshes iOS device token without prompting and re-registers',
      () async {
        final hostKey = await testHostKeyPair(seedByte: 135);
        final hostId = await hostKey.fingerprintHex();
        // Pre-populate SecureStore simulating a second app launch with APNs already enabled.
        final store = InMemorySecureStore(<String, String>{
          'pigcode.mobile.push.prefs.v1': jsonEncode(<String, Object?>{
            hostId: <String, Object?>{
              'enabled': true,
              'notifyApprovals': true,
              'notifyRunCompleted': false,
              'notifyRunFailed': true,
            },
          }),
        });
        final transport = FakeRpcTransport();
        final refreshedToken = 'c' * 64;
        final fakeBridge =
            FakeApnsPlatformBridge(
                isSupported: true,
                grantPermission: true,
                environment: RelayApnsEnvironment.production,
                bundleId: 'com.pigcode.mobile',
                cachedToken: null,
              )
              ..onRefreshRegistration = (bridge) {
                // Simulate iOS re-emitting token asynchronously after registerForRemoteNotifications.
                Future<void>.microtask(() => bridge.emitToken(refreshedToken));
              };

        final registerCalls = <PushRegisterParams>[];
        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '重启测试主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 0,
                  apnsEnabled: true,
                  apnsEnvironments: const <RelayApnsEnvironment>[
                    RelayApnsEnvironment.production,
                  ],
                ).toJson(),
              );
            case RpcMethods.pushRegister:
              registerCalls.add(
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
              hostName: '重启测试主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-cold-restart',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        // Instantiate PushNotifier (simulating cold launch) -> must NOT prompt,
        // MUST invoke refreshRegistrationIfAuthorized and register refreshed token.
        container.read(pushProvider);
        await Future<void>.delayed(const Duration(milliseconds: 30));

        expect(fakeBridge.requestPermissionCalls, equals(0));
        expect(fakeBridge.refreshRegistrationCalls, equals(1));
        expect(registerCalls, hasLength(1));
        expect(registerCalls.single.deviceToken, equals(refreshedToken));
        expect(registerCalls.single.notifyApprovals, isTrue);
        expect(registerCalls.single.notifyRunCompleted, isFalse);
        expect(registerCalls.single.notifyRunFailed, isTrue);
        expect(container.read(pushProvider).isRegistered(hostId), isTrue);
      },
    );
  });

  group(
    'Pillar 4: TerminalNotifier open, output, sticky CTRL, resize, exit & close',
    () {
      test(
        'drives terminal.open/write/resize/close, sticky CTRL+C/D/L/Z, output, exit & disconnect',
        () async {
          final store = InMemorySecureStore();
          final hostKey = await testHostKeyPair(seedByte: 134);
          final hostId = await hostKey.fingerprintHex();
          final transport = FakeRpcTransport();
          final driver = FakeHostConnectionDriver(transport: transport);

          TerminalOpenParams? openedParams;
          final writes = <TerminalWriteParams>[];
          final resizes = <TerminalResizeParams>[];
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
              case RpcMethods.terminalOpen:
                openedParams = TerminalOpenParams.fromJson(
                  req.params! as Map<String, Object?>,
                );
                t.respondSuccess(
                  req.id,
                  TerminalOpenResult(
                    sessionId: 'term-sess-1',
                    projectId: openedParams!.projectId,
                    worktreeId: openedParams!.worktreeId,
                    cwdLabel: 'pigcode (main)',
                    cols: openedParams!.cols,
                    rows: openedParams!.rows,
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
                resizes.add(p);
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
            driverBuilder: (_) => driver,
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
                relayToken: 'tok-term',
              );
          await container
              .read(connectionProvider.notifier)
              .connectToHost(hostId);

          final notifier = container.read(terminalProvider.notifier);
          await notifier.openSession(
            projectId: 'proj-1',
            worktreeId: 'wt-main',
            cols: 100,
            rows: 30,
          );

          expect(openedParams?.projectId, equals('proj-1'));
          expect(openedParams?.worktreeId, equals('wt-main'));
          expect(
            container.read(terminalProvider).status,
            equals(RemoteTerminalStatus.running),
          );
          expect(
            container.read(terminalProvider).cwdLabel,
            equals('pigcode (main)'),
          );

          // Receive ANSI output and verify xterm buffer contains text.
          transport.deliverTerminalOutput(
            sessionId: 'term-sess-1',
            seq: 1,
            data: '\x1b[32mhello-pty\x1b[0m\r\n',
          );
          await Future<void>.delayed(const Duration(milliseconds: 15));
          expect(
            notifier.terminal.buffer.lines[0].getText(),
            contains('hello-pty'),
          );

          // Sticky CTRL + c/d/l/z produce \x03/\x04/\x0c/\x1a and auto-disarm.
          for (final pair in const <(String, String)>[
            ('c', '\x03'),
            ('d', '\x04'),
            ('l', '\x0c'),
            ('z', '\x1a'),
          ]) {
            notifier.toggleCtrl();
            expect(container.read(terminalProvider).ctrlArmed, isTrue);
            await notifier.sendInput(pair.$1);
            expect(container.read(terminalProvider).ctrlArmed, isFalse);
            expect(writes.last.data, equals(pair.$2));
          }

          // Resize clamps to Host bounds (20..240 x 5..100).
          await notifier.resize(cols: 999, rows: 2);
          expect(resizes.last.cols, equals(240));
          expect(resizes.last.rows, equals(5));

          // Exit notification updates state cleanly.
          transport.deliverTerminalExit(sessionId: 'term-sess-1', exitCode: 0);
          await Future<void>.delayed(const Duration(milliseconds: 15));
          expect(
            container.read(terminalProvider).status,
            equals(RemoteTerminalStatus.exited),
          );
          expect(container.read(terminalProvider).exitCode, equals(0));

          // Re-open with owner tokens and verify stale owner cannot close newer session.
          final ownerA = Object();
          final ownerB = Object();
          await notifier.openSession(
            projectId: 'proj-1',
            cols: 80,
            rows: 24,
            owner: ownerA,
          );
          await notifier.openSession(
            projectId: 'proj-1',
            cols: 80,
            rows: 24,
            owner: ownerB,
          );
          final closesBeforeStale = closes.length;
          await notifier.closeSessionIfOwner(ownerA);
          expect(closes.length, equals(closesBeforeStale));
          expect(container.read(terminalProvider).isActive, isTrue);

          await notifier.closeSessionIfOwner(ownerB);
          expect(closes.length, equals(closesBeforeStale + 1));
          expect(closes.last.sessionId, equals('term-sess-1'));
          expect(container.read(terminalProvider).isActive, isFalse);
        },
      );
    },
  );
}
