import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/features/sidebar/sidebar_page.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  group('Sidebar & New Thread widget flows', () {
    testWidgets(
      'groups threads by project without leaking rootPath, toggles pin/archive, and creates a new thread',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 83);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();

        var threads = <ThreadSummary>[
          buildTestThread(
            id: 'th-1',
            hostId: hostId,
            projectId: 'proj-1',
            title: '修复连接重连逻辑',
            status: ThreadStatus.running,
            unread: true,
            readSeq: 3,
            latestSeq: 7,
            updatedAt: '2026-11-30T11:30:00Z',
          ),
          buildTestThread(
            id: 'th-2',
            hostId: hostId,
            projectId: 'proj-1',
            title: '旧版本迁移记录',
            archived: true,
            updatedAt: '2026-11-29T08:00:00Z',
          ),
        ];
        ThreadCreateParams? createdParams;

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '开发主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 1,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.projectList:
              t.respondSuccess(
                req.id,
                ProjectListResult(
                  projects: <ProjectSummary>[
                    // Even if rootPath were ever present in a fixture, mobile UI MUST NOT render it.
                    buildTestProject(
                      id: 'proj-1',
                      name: 'Pigcode 主仓',
                      rootPath: '/Users/secret/private-host-path',
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadList:
              final params = ThreadListParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              final list = params.includeArchived == true
                  ? threads
                  : threads.where((th) => !th.archived).toList();
              t.respondSuccess(
                req.id,
                ThreadListResult(threads: list).toJson(),
              );
            case RpcMethods.threadUpdate:
              final params = ThreadUpdateParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              threads = threads.map((th) {
                if (th.id != params.threadId) {
                  return th;
                }
                return buildTestThread(
                  id: th.id,
                  hostId: th.hostId,
                  projectId: th.projectId,
                  title: th.title,
                  status: th.status,
                  pinned: params.pinned ?? th.pinned,
                  archived: params.archived ?? th.archived,
                  unread: th.unread,
                  readSeq: params.readSeq ?? th.readSeq,
                  latestSeq: th.latestSeq,
                );
              }).toList();
              final updated = threads.firstWhere(
                (th) => th.id == params.threadId,
              );
              t.respondSuccess(
                req.id,
                ThreadUpdateResult(thread: updated).toJson(),
              );
            case RpcMethods.threadDraftOptions:
              t.respondSuccess(req.id, buildTestDraftOptions().toJson());
            case RpcMethods.threadCreate:
              createdParams = ThreadCreateParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              final created = buildTestThread(
                id: 'th-new',
                hostId: hostId,
                projectId: createdParams!.projectId,
                title: createdParams!.text,
                status: ThreadStatus.running,
                updatedAt: '2026-11-30T12:00:00Z',
              );
              threads = <ThreadSummary>[created, ...threads];
              t.respondSuccess(
                req.id,
                ThreadCreateResult(
                  receipt: CommandReceipt(
                    commandId: createdParams!.commandId,
                    createdAt: fixedTestNow.toIso8601String(),
                    result: const <String, Object?>{'ok': true},
                  ),
                  runId: 'run-new',
                  thread: created,
                ).toJson(),
              );
            case RpcMethods.threadSubscribe:
              t.respondSuccess(
                req.id,
                const ThreadSubscribeResult(
                  events: <ThreadEvent>[],
                  hasMore: false,
                  latestSeq: 0,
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
          driverBuilder: (_) => FakeHostConnectionDriver(
            transport: transport,
            connectChannel: TransportChannel.lan,
          ),
        );

        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            uuidGeneratorProvider.overrideWithValue(() => 'uuid-ui-create-1'),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '开发主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-ui-sidebar',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: const MaterialApp(home: SidebarPage()),
          ),
        );
        await tester.pumpAndSettle();

        // Project name is shown, rootPath is strictly hidden, unread badge shows 4.
        expect(find.text('Pigcode 主仓'), findsOneWidget);
        expect(find.textContaining('/Users/secret'), findsNothing);
        expect(find.text('修复连接重连逻辑'), findsOneWidget);
        expect(find.text('4'), findsOneWidget);
        expect(find.text('直连 LAN'), findsOneWidget);
        expect(find.text('旧版本迁移记录'), findsNothing);

        // Pin thread via popup menu.
        await tester.tap(
          find.byKey(const ValueKey<String>('thread-menu-th-1')),
        );
        await tester.pumpAndSettle();
        await tester.tap(find.text('置顶会话'));
        await tester.pumpAndSettle();
        expect(find.byIcon(Icons.push_pin), findsOneWidget);

        // Toggle show archived filter chip -> archived thread becomes visible.
        await tester.tap(
          find.byKey(const ValueKey<String>('sidebar-filter-archived')),
        );
        await tester.pumpAndSettle();
        expect(find.text('旧版本迁移记录'), findsOneWidget);

        // Open New Thread bottom sheet and create a thread with plan mode enabled.
        await tester.tap(
          find.byKey(const ValueKey<String>('sidebar-new-thread-fab')),
        );
        await tester.pumpAndSettle();

        await tester.tap(
          find.byKey(const ValueKey<String>('new-thread-plan-mode-switch')),
        );
        await tester.pumpAndSettle();

        await tester.enterText(
          find.byKey(const ValueKey<String>('new-thread-prompt-input')),
          '编写端到端回归测试',
        );
        await tester.pumpAndSettle();

        await tester.tap(
          find.byKey(const ValueKey<String>('new-thread-submit-button')),
        );
        await tester.pumpAndSettle();

        expect(createdParams, isNotNull);
        expect(createdParams!.commandId, equals('uuid-ui-create-1'));
        expect(createdParams!.projectId, equals('proj-1'));
        expect(createdParams!.instanceId, equals('claude-default'));
        expect(createdParams!.planMode, isTrue);
        expect(createdParams!.text, equals('编写端到端回归测试'));
        // Automatically navigated into ThreadPage for the created thread.
        expect(find.text('编写端到端回归测试'), findsOneWidget);
      },
    );
  });
}
