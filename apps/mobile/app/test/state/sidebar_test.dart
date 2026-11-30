import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  group('SidebarNotifier', () {
    test(
      'loads projects & threads, toggles pin/archive, creates thread with UUID commandId, and handles live updates',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 41);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();

        final projectA = buildTestProject(id: 'proj-a', name: 'Pigcode 内核');
        final thread1 = buildTestThread(
          id: 'th-1',
          hostId: hostId,
          projectId: 'proj-a',
          title: '实现手机端 UI',
          status: ThreadStatus.running,
          unread: true,
          readSeq: 10,
          latestSeq: 15,
          updatedAt: '2026-11-30T11:00:00Z',
        );
        final thread2 = buildTestThread(
          id: 'th-2',
          hostId: hostId,
          projectId: 'proj-a',
          title: '已归档调研',
          archived: true,
          updatedAt: '2026-11-30T09:00:00Z',
        );

        String? capturedCommandId;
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
                  activeRuns: 1,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.projectList:
              t.respondSuccess(
                req.id,
                ProjectListResult(
                  projects: <ProjectSummary>[projectA],
                ).toJson(),
              );
            case RpcMethods.threadList:
              final params = ThreadListParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              final list = params.includeArchived == true
                  ? <ThreadSummary>[thread1, thread2]
                  : <ThreadSummary>[thread1];
              t.respondSuccess(
                req.id,
                ThreadListResult(threads: list).toJson(),
              );
            case RpcMethods.threadUpdate:
              final params = ThreadUpdateParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              final updated = buildTestThread(
                id: params.threadId,
                hostId: hostId,
                projectId: 'proj-a',
                title: thread1.title,
                pinned: params.pinned ?? thread1.pinned,
                archived: params.archived ?? thread1.archived,
                unread: thread1.unread,
                readSeq: params.readSeq ?? thread1.readSeq,
                latestSeq: thread1.latestSeq,
              );
              t.respondSuccess(
                req.id,
                ThreadUpdateResult(thread: updated).toJson(),
              );
            case RpcMethods.threadDraftOptions:
              t.respondSuccess(req.id, buildTestDraftOptions().toJson());
            case RpcMethods.threadCreate:
              final params = ThreadCreateParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              capturedCommandId = params.commandId;
              final created = buildTestThread(
                id: 'th-created',
                hostId: hostId,
                projectId: params.projectId,
                title: params.text,
                status: ThreadStatus.running,
                updatedAt: '2026-11-30T12:00:00Z',
              );
              t.respondSuccess(
                req.id,
                ThreadCreateResult(
                  receipt: CommandReceipt(
                    commandId: params.commandId,
                    createdAt: fixedTestNow.toIso8601String(),
                    result: const <String, Object?>{'ok': true},
                  ),
                  runId: 'run-new-1',
                  thread: created,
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
            uuidGeneratorProvider.overrideWithValue(() => 'uuid-create-1234'),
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
              relayToken: 'tok-sidebar',
            );

        // Instantiate sidebar provider before connecting so it auto-refreshes.
        container.read(sidebarProvider);
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 20));

        var state = container.read(sidebarProvider);
        expect(state.projects, hasLength(1));
        expect(state.visibleThreads, hasLength(1));
        expect(threadUnreadCount(state.visibleThreads.first), equals(5));

        // Toggle pin via thread.update.
        final pinned = await container
            .read(sidebarProvider.notifier)
            .togglePin(state.visibleThreads.first);
        expect(pinned?.pinned, isTrue);
        expect(
          container.read(sidebarProvider).visibleThreads.first.pinned,
          isTrue,
        );

        // Enable showArchived -> queries includeArchived: true.
        await container.read(sidebarProvider.notifier).setShowArchived(true);
        expect(container.read(sidebarProvider).visibleThreads, hasLength(2));

        // Load draft options & create new thread.
        final draftOptions = await container
            .read(sidebarProvider.notifier)
            .loadDraftOptions();
        expect(draftOptions?.instances, hasLength(2));

        final created = await container
            .read(sidebarProvider.notifier)
            .createThread(
              projectId: 'proj-a',
              instanceId: 'claude-default',
              modelId: 'claude-sonnet-4-5',
              permissionMode: PermissionMode.approvalRequired,
              planMode: true,
              text: '检查单元测试覆盖率',
            );
        expect(created?.thread.id, equals('th-created'));
        expect(capturedCommandId, equals('uuid-create-1234'));

        // Live project.changed notification adds a new project.
        transport.deliverNotification(
          RpcNotifications.projectChanged,
          ProjectChangedParams(
            project: buildTestProject(id: 'proj-b', name: '中继服务'),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        state = container.read(sidebarProvider);
        expect(state.projects.map((p) => p.id), contains('proj-b'));
      },
    );

    test(
      'ignores stale in-flight RPC responses after switching active hosts',
      () async {
        final store = InMemorySecureStore();
        final hostKeyA = await testHostKeyPair(seedByte: 43);
        final hostKeyB = await testHostKeyPair(seedByte: 45);
        final hostIdA = await hostKeyA.fingerprintHex();
        final hostIdB = await hostKeyB.fingerprintHex();

        final transportA = FakeRpcTransport(syncDelivery: true);
        final transportB = FakeRpcTransport();
        String? pendingPinReqId;
        String? pendingDraftReqId;
        String? pendingArchiveReqId;

        final threadA = buildTestThread(
          id: 'th-host-a',
          hostId: hostIdA,
          projectId: 'proj-a',
          title: '主机 A 会话',
        );
        final threadB = buildTestThread(
          id: 'th-host-b',
          hostId: hostIdB,
          projectId: 'proj-b',
          title: '主机 B 会话',
        );

        transportA.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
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
            case RpcMethods.projectList:
              t.respondSuccess(
                req.id,
                ProjectListResult(
                  projects: <ProjectSummary>[
                    buildTestProject(id: 'proj-a', name: 'A 项目'),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                ThreadListResult(threads: <ThreadSummary>[threadA]).toJson(),
              );
            case RpcMethods.threadUpdate:
              final params = ThreadUpdateParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              if (params.archived != null) {
                pendingArchiveReqId = req.id;
              } else {
                pendingPinReqId = req.id;
              }
            case RpcMethods.threadDraftOptions:
              pendingDraftReqId = req.id;
          }
        };

        transportB.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostIdB,
                  hostName: '主机 B',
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
                    buildTestProject(id: 'proj-b', name: 'B 项目'),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                ThreadListResult(threads: <ThreadSummary>[threadB]).toJson(),
              );
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (index) => FakeHostConnectionDriver(
            transport: index == 0 ? transportA : transportB,
          ),
        );

        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
          ],
        );
        addTearDown(container.dispose);

        final profiles = container.read(hostProfilesProvider.notifier);
        await profiles.savePairedHost(
          hostId: hostIdA,
          hostName: '主机 A',
          hostPublicKey: hostKeyA.publicKeyBase64Url,
          relayUrl: 'wss://relay.example.com/ws/v1/connect',
          relayToken: 'tok-a',
        );
        await profiles.savePairedHost(
          hostId: hostIdB,
          hostName: '主机 B',
          hostPublicKey: hostKeyB.publicKeyBase64Url,
          relayUrl: 'wss://relay.example.com/ws/v1/connect',
          relayToken: 'tok-b',
        );

        container.read(sidebarProvider);
        await container
            .read(connectionProvider.notifier)
            .connectToHost(hostIdA);
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(container.read(sidebarProvider).threads.single.id, 'th-host-a');

        // Start in-flight RPCs on Host A, then switch to Host B before Host A responds.
        final pinFuture = container
            .read(sidebarProvider.notifier)
            .togglePin(threadA);
        final draftFuture = container
            .read(sidebarProvider.notifier)
            .loadDraftOptions();
        final archiveFuture = container
            .read(sidebarProvider.notifier)
            .toggleArchive(threadA);
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(pendingPinReqId, isNotNull);
        expect(pendingDraftReqId, isNotNull);
        expect(pendingArchiveReqId, isNotNull);

        // Deliver real RpcSuccess + RpcFailure responses from Host A right as
        // activeHostId switches to Host B to verify both try & catch hostId guards.
        var injectedLateResponses = false;
        final sub = container.listen<HostConnectionState>(connectionProvider, (
          previous,
          next,
        ) {
          if (!injectedLateResponses && next.activeHostId == hostIdB) {
            injectedLateResponses = true;
            transportA.respondSuccess(
              pendingPinReqId!,
              ThreadUpdateResult(
                thread: buildTestThread(
                  id: 'th-host-a',
                  hostId: hostIdA,
                  projectId: 'proj-a',
                  title: '主机 A 会话',
                  pinned: true,
                ),
              ).toJson(),
            );
            transportA.respondSuccess(
              pendingDraftReqId!,
              buildTestDraftOptions().toJson(),
            );
            transportA.respondFailure(
              pendingArchiveReqId!,
              code: ErrorCode.internalError,
              message: 'Host A stale failure',
            );
          }
        });
        addTearDown(sub.close);

        await container
            .read(connectionProvider.notifier)
            .connectToHost(hostIdB);
        await Future<void>.delayed(const Duration(milliseconds: 20));

        expect(injectedLateResponses, isTrue);
        final stalePin = await pinFuture;
        final staleDraft = await draftFuture;
        final staleArchive = await archiveFuture;
        expect(stalePin?.id, equals('th-host-a'));
        expect(staleDraft?.defaultInstanceId, equals('claude-default'));
        expect(staleArchive, isNull);

        final stateB = container.read(sidebarProvider);
        expect(stateB.hostId, equals(hostIdB));
        expect(stateB.threads.map((t) => t.id), equals(<String>['th-host-b']));
        expect(stateB.draftOptions, isNull);
        expect(stateB.isLoadingDraftOptions, isFalse);
        expect(stateB.errorMessage, isNull);
      },
    );
  });
}
