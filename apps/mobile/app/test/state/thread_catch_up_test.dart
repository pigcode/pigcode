import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

ThreadEvent _event(int seq) => ThreadEvent(
  seq: seq,
  threadId: 'thread',
  createdAt: fixedTestNow.toIso8601String(),
  payload: ThreadEventPayloadMessageUser(text: '消息 $seq'),
);

Future<ProviderContainer> _connect(
  NoiseStaticKeyPair key,
  FakeHostConnectionDriverFactory factory,
) async {
  final host = await key.fingerprintHex();
  final container = ProviderContainer(
    overrides: [
      secureStoreProvider.overrideWithValue(InMemorySecureStore()),
      connectionDriverFactoryProvider.overrideWithValue(factory),
      reconnectBaseDelayProvider.overrideWithValue(
        const Duration(milliseconds: 5),
      ),
    ],
  );
  addTearDown(container.dispose);
  await container
      .read(hostProfilesProvider.notifier)
      .savePairedHost(
        hostId: host,
        hostName: '测试主机',
        hostPublicKey: key.publicKeyBase64Url,
        relayUrl: 'wss://relay.example.com/ws/v1/connect',
        relayToken: 'test',
      );
  await container.read(connectionProvider.notifier).connectToHost(host);
  return container;
}

void main() {
  for (final (action, expectedId, expectedStatus) in const [
    ('排队', 'active', RunStatus.running),
    ('取消排队', 'active', RunStatus.running),
    ('等待输入', 'active', RunStatus.waitingInput),
    ('下一轮已开始', 'next', RunStatus.running),
    ('当前轮已结束', null, null),
    ('停止回执迟到', 'next', RunStatus.running),
  ]) {
    test('订阅和实时事件交错时保留正确的当前任务（$action）', () async {
      final key = await testHostKeyPair();
      final host = await key.fingerprintHex();
      final wire = FakeRpcTransport();
      final now = fixedTestNow.toIso8601String();
      void send(int seq, String id, ThreadEventPayload payload) {
        wire.deliverNotification(
          RpcNotifications.threadEvent,
          ThreadEventParams(
            event: ThreadEvent(
              seq: seq,
              threadId: 'thread',
              runId: id,
              createdAt: now,
              payload: payload,
            ),
          ).toJson(),
        );
      }

      wire.onRequest = (request, t) {
        switch (request.method) {
          case RpcMethods.hostStatus:
            t.respondSuccess(
              request.id,
              HostStatusResult(
                hostId: host,
                hostName: '测试主机',
                protocolVersion: 1,
                runtime: 'pigcode-host',
                activeRuns: 1,
                pendingRequests: 0,
              ).toJson(),
            );
          case RpcMethods.threadSubscribe:
            if (action != '当前轮已结束' && action != '停止回执迟到') {
              send(43, 'next', const ThreadEventPayloadRunQueued());
            }
            switch (action) {
              case '取消排队':
                send(47, 'next', const ThreadEventPayloadRunInterrupted());
              case '等待输入':
                send(
                  50,
                  'active',
                  const ThreadEventPayloadQuestionRequested(
                    questions: [],
                    requestId: 'q',
                  ),
                );
              case '下一轮已开始':
                send(51, 'active', const ThreadEventPayloadRunCompleted());
                send(52, 'next', const ThreadEventPayloadRunStarted());
              case '当前轮已结束':
                send(51, 'active', const ThreadEventPayloadRunCompleted());
            }
            t.respondSuccess(
              request.id,
              ThreadSubscribeResult(
                latestSeq: 40,
                hasMore: false,
                events: [_event(40)],
                activeRun: RunSummary(
                  id: 'active',
                  threadId: 'thread',
                  status: RunStatus.running,
                  startedAt: now,
                ),
              ).toJson(),
            );
          case RpcMethods.runInterrupt:
            expect(
              RunInterruptParams.fromJson(
                request.params! as Map<String, Object?>,
              ).runId,
              'active',
            );
            send(51, 'active', const ThreadEventPayloadRunCompleted());
            send(52, 'next', const ThreadEventPayloadRunStarted());
            t.deliverNotification(
              RpcNotifications.threadDelta,
              const ThreadDeltaParams(
                threadId: 'thread',
                runId: 'next',
                revision: 1,
                kind: DeltaKind.text,
                delta: '下一轮回复',
              ).toJson(),
            );
            t.respondSuccess(
              request.id,
              const RunInterruptResult(interrupted: false).toJson(),
            );
          case RpcMethods.threadUpdate:
            t.respondSuccess(
              request.id,
              ThreadUpdateResult(
                thread: buildTestThread(
                  id: 'thread',
                  hostId: host,
                  projectId: 'p',
                  title: '订阅',
                ),
              ).toJson(),
            );
        }
      };
      final container = await _connect(
        key,
        FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(transport: wire),
        ),
      );
      final notifier = container.read(threadProvider.notifier);
      await notifier.openThread('thread');
      if (action == '停止回执迟到') {
        final result = await notifier.interruptRun();
        expect(result?.interrupted, isFalse);
        expect(container.read(threadProvider).streaming?.text, '下一轮回复');
      }
      final view = container.read(threadProvider);
      expect(view.errorMessage, isNull);
      expect(view.events.first.seq, 40);
      expect(view.events.last.seq, greaterThan(40));
      expect(view.activeRun?.id, expectedId);
      expect(view.activeRun?.status, expectedStatus);
      if (action == '等待输入') {
        await Future<void>.delayed(Duration.zero);
        expect(
          container.read(approvalProvider).pendingById['q']?.runId,
          'active',
        );
      }
    });
  }
  for (final mode in ['手动同步', '断线重连', '失败后重试', '已读回执失败']) {
    test('$mode时补齐非连续的多页事件，再同步已读进度', () async {
      final reconnect = mode == '断线重连';
      final retry = mode == '失败后重试';
      final failRead = mode == '已读回执失败';
      final key = await testHostKeyPair(seedByte: 51);
      final host = await key.fingerprintHex();
      final drivers = <FakeHostConnectionDriver>[];
      final cursors = <int>[];
      final reads = <int>[];
      final synced = Completer<void>();
      final factory = FakeHostConnectionDriverFactory(
        driverBuilder: (_) {
          final wire = FakeRpcTransport();
          final driver = FakeHostConnectionDriver(transport: wire);
          drivers.add(driver);
          wire.onRequest = (request, t) {
            final params = request.params as Map<String, Object?>?;
            switch (request.method) {
              case RpcMethods.hostStatus:
                t.respondSuccess(
                  request.id,
                  HostStatusResult(
                    hostId: host,
                    hostName: '测试主机',
                    protocolVersion: 1,
                    runtime: 'pigcode-host',
                    activeRuns: 0,
                    pendingRequests: 0,
                  ).toJson(),
                );
              case RpcMethods.threadSubscribe:
                final after = ThreadSubscribeParams.fromJson(params!).afterSeq;
                if (after != null) cursors.add(after);
                t.respondSuccess(
                  request.id,
                  ThreadSubscribeResult(
                    latestSeq: after == null ? 10 : 50,
                    hasMore: true,
                    activeRun: reconnect
                        ? RunSummary(
                            id: 'live',
                            threadId: 'thread',
                            status: RunStatus.running,
                            startedAt: fixedTestNow.toIso8601String(),
                          )
                        : null,
                    events: [
                      if (after == null)
                        _event(10)
                      else
                        ThreadEvent(
                          seq: 17,
                          threadId: 'thread',
                          runId: 'live',
                          createdAt: fixedTestNow.toIso8601String(),
                          payload: const ThreadEventPayloadMessageAssistant(
                            text: '已完成的回复',
                          ),
                        ),
                    ],
                  ).toJson(),
                );
              case RpcMethods.threadEvents:
                final page = ThreadEventsParams.fromJson(params!);
                if (page.afterSeq == null) {
                  // An older page reports the host's tip, not what this client loaded.
                  t.respondSuccess(
                    request.id,
                    ThreadEventsResult(
                      latestSeq: 50,
                      hasMore: false,
                      events: [_event(3)],
                    ).toJson(),
                  );
                  return;
                }
                final cursor = page.afterSeq!;
                cursors.add(cursor);
                final next = {10: 17, 17: 39, 39: 50}[cursor];
                if (cursor == 17) {
                  expect(page.beforeSeq, 51);
                  if (reconnect) {
                    t.deliverNotification(
                      RpcNotifications.threadDelta,
                      const ThreadDeltaParams(
                        threadId: 'thread',
                        runId: 'live',
                        revision: 2,
                        kind: DeltaKind.text,
                        delta: '新消息',
                      ).toJson(),
                    );
                  }
                  // The live subscription gets ahead of the outstanding history page.
                  t.deliverNotification(
                    RpcNotifications.threadEvent,
                    ThreadEventParams(event: _event(70)).toJson(),
                  );
                  if (retry && cursors.length == 2) {
                    // A broken continuation must not spin or advance the read cursor.
                    t.respondSuccess(
                      request.id,
                      const ThreadEventsResult(
                        latestSeq: 70,
                        hasMore: true,
                        events: [],
                      ).toJson(),
                    );
                    return;
                  }
                }
                t.respondSuccess(
                  request.id,
                  ThreadEventsResult(
                    latestSeq: cursor >= 17 ? 70 : 50,
                    hasMore: next != null && next < 50,
                    events: [if (next != null) _event(next)],
                  ).toJson(),
                );
              case RpcMethods.threadUpdate:
                final seq = ThreadUpdateParams.fromJson(params!).readSeq;
                if (seq != null) reads.add(seq);
                if (failRead && seq == 70 && reads.length == 2) {
                  t.respondFailure(
                    request.id,
                    code: ErrorCode.threadBusy,
                    message: '稍后重试',
                  );
                  return;
                }
                t.respondSuccess(
                  request.id,
                  ThreadUpdateResult(
                    thread: buildTestThread(
                      id: 'thread',
                      hostId: host,
                      projectId: 'p',
                      title: '分页',
                      readSeq: seq ?? 0,
                      latestSeq: seq ?? 0,
                    ),
                  ).toJson(),
                );
                if ((seq ?? 0) >= 50 && !synced.isCompleted) synced.complete();
              case RpcMethods.threadUnsubscribe:
                t.respondSuccess(
                  request.id,
                  const ThreadUnsubscribeResult(unsubscribed: true).toJson(),
                );
            }
          };
          return driver;
        },
      );
      final container = await _connect(key, factory);
      final notifier = container.read(threadProvider.notifier);
      await notifier.openThread('thread');
      if (reconnect) {
        drivers.first.transport.deliverNotification(
          RpcNotifications.threadDelta,
          const ThreadDeltaParams(
            threadId: 'thread',
            runId: 'live',
            revision: 1,
            kind: DeltaKind.text,
            delta: '旧片段',
          ).toJson(),
        );
        await Future<void>.delayed(Duration.zero);
        expect(container.read(threadProvider).streaming?.text, '旧片段');
        drivers.first.simulateDisconnect();
      } else {
        await notifier.loadOlderEvents();
        await notifier.syncNewerEvents(limit: 1);
        if (retry) {
          expect(container.read(threadProvider).errorMessage, isNotNull);
          expect(reads, [10]);
          await notifier.syncNewerEvents(limit: 1);
        }
        if (failRead) {
          await Future<void>.delayed(Duration.zero);
          await notifier.syncNewerEvents(limit: 1);
          await Future<void>.delayed(Duration.zero);
          expect(reads, [10, 70, 70]);
        }
      }
      await synced.future.timeout(const Duration(seconds: 4));
      await Future<void>.delayed(Duration.zero);
      expect(cursors, [
        if (retry) ...[10, 17],
        10,
        17,
        39,
        if (failRead) 70,
      ]);
      expect(reads, [10, 70, if (failRead) 70]);
      final current = container.read(threadProvider);
      expect(current.events.map((e) => e.seq), [
        if (!reconnect) 3,
        10,
        17,
        39,
        50,
        70,
      ]);
      if (reconnect) expect(current.streaming?.text, '新消息');
      expect(current.latestSeq, 70);
      expect(current.hasMoreOlder, reconnect);
    });
  }
}
