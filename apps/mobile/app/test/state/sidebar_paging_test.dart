import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  late FakeRpcTransport transport;
  late ProviderContainer container;
  late String hostId;
  late int pageCount;
  late bool cycle;
  late Completer<void>? pendingLast;
  late Completer<void> reachedLast;
  late int threadCalls;

  SidebarState current() => container.read(sidebarProvider);
  ThreadSummary thread(int index, {String? title}) => buildTestThread(
    id: 't$index',
    hostId: hostId,
    projectId: 'p$index',
    title: title ?? 'thread $index',
  );
  ProjectSummary project(int index) =>
      buildTestProject(id: 'p$index', name: 'project $index');

  setUp(() async {
    final key = await testHostKeyPair();
    hostId = await key.fingerprintHex();
    pageCount = 1;
    cycle = false;
    pendingLast = null;
    reachedLast = Completer<void>();
    threadCalls = 0;
    transport = FakeRpcTransport();
    transport.onRequest = (req, t) async {
      switch (req.method) {
        case RpcMethods.hostStatus:
          t.respondSuccess(
            req.id,
            HostStatusResult(
              hostId: hostId,
              hostName: '测试',
              protocolVersion: 1,
              runtime: 'pigcode-host',
              activeRuns: 0,
              pendingRequests: 0,
            ).toJson(),
          );
        case RpcMethods.threadDraftOptions:
          t.respondSuccess(req.id, buildTestDraftOptions().toJson());
        case RpcMethods.projectList:
          final p = ProjectListParams.fromJson(
            req.params! as Map<String, Object?>,
          );
          final page = int.parse(p.cursor ?? '0');
          t.respondSuccess(
            req.id,
            ProjectListResult(
              projects: [if (page > 0) project(page - 1), project(page)],
              nextCursor: page + 1 < pageCount ? '${page + 1}' : null,
            ).toJson(),
          );
        case RpcMethods.threadList:
          threadCalls++;
          final p = ThreadListParams.fromJson(
            req.params! as Map<String, Object?>,
          );
          final page = int.parse(p.cursor ?? '0');
          if (pendingLast != null && page == pageCount - 1) {
            final gate = pendingLast!;
            pendingLast = null;
            reachedLast.complete();
            await gate.future;
          }
          t.respondSuccess(
            req.id,
            ThreadListResult(
              threads: [if (page > 0) thread(page - 1), thread(page)],
              nextCursor: cycle
                  ? '1'
                  : (page + 1 < pageCount ? '${page + 1}' : null),
            ).toJson(),
          );
      }
    };
    container = ProviderContainer(
      overrides: [
        secureStoreProvider.overrideWithValue(InMemorySecureStore()),
        connectionDriverFactoryProvider.overrideWithValue(
          FakeHostConnectionDriverFactory(
            driverBuilder: (_) =>
                FakeHostConnectionDriver(transport: transport),
          ),
        ),
      ],
    );
    addTearDown(container.dispose);
    await container
        .read(hostProfilesProvider.notifier)
        .savePairedHost(
          hostId: hostId,
          hostName: '测试',
          hostPublicKey: key.publicKeyBase64Url,
          relayUrl: 'wss://relay.example.com/ws/v1/connect',
          relayToken: 'test',
        );
    container.read(sidebarProvider);
    await container.read(connectionProvider.notifier).connectToHost(hostId);
    await Future<void>.delayed(Duration.zero);
    expect(current().threads.single.id, 't0');
    threadCalls = 0;
  });

  test(
    'loads more than ten overlapping pages without duplicate rows',
    () async {
      pageCount = 13;
      await container.read(sidebarProvider.notifier).refresh();
      expect(current().projects.length, 13);
      expect(current().projects.last.id, 'p12');
      expect(current().threads.length, 13);
      expect(threadCalls, 13);
      expect(current().threads.any((t) => t.id == 't12'), isTrue);
    },
  );

  test('repeated cursors fail without publishing partial results', () async {
    pageCount = 2;
    cycle = true;
    await container.read(sidebarProvider.notifier).refresh();
    expect(current().errorMessage, isNotNull);
    expect(current().isLoading, isFalse);
    expect(current().projects.single.id, 'p0');
    expect(current().threads.single.id, 't0');
    expect(threadCalls, 2);
  });

  test('live updates and removals survive delayed snapshot pages', () async {
    pageCount = 2;
    final gate = pendingLast = Completer<void>();
    final refresh = container.read(sidebarProvider.notifier).refresh();
    await reachedLast.future;
    transport.deliverNotification(
      RpcNotifications.threadChanged,
      ThreadChangedParams(thread: thread(0, title: 'new title')).toJson(),
    );
    transport.deliverNotification(
      RpcNotifications.projectChanged,
      ProjectChangedParams(project: project(1), removed: true).toJson(),
    );
    await Future<void>.delayed(Duration.zero);
    gate.complete();
    await refresh;
    expect(current().projects.single.id, 'p0');
    expect(
      current().threads.firstWhere((t) => t.id == 't0').title,
      'new title',
    );
  });

  test('a later refresh retires still pending pages', () async {
    pageCount = 2;
    final gate = pendingLast = Completer<void>();
    final notifier = container.read(sidebarProvider.notifier);
    final old = notifier.refresh();
    await reachedLast.future;
    pageCount = 1;
    await notifier.refresh();
    try {
      await old.timeout(const Duration(seconds: 1));
    } finally {
      gate.complete();
    }
    expect(current().isLoading, isFalse);
    expect(current().threads.single.id, 't0');
    expect(current().errorMessage, isNull);
  });
}
