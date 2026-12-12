import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  group('ThreadNotifier', () {
    test(
      'supports pure seq pagination, live thread.delta concatenation, run.start/interrupt, and readSeq sync',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 53);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final updatedReadSeqs = <int>[];
        String? capturedRunCommandId;
        var interruptCalled = false;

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
                  latestSeq: 5,
                  hasMore: true,
                  events: <ThreadEvent>[
                    ThreadEvent(
                      seq: 4,
                      threadId: 'th-1',
                      createdAt: '2026-11-30T11:04:00Z',
                      payload: ThreadEventPayloadMessageUser(text: '最近一条提问'),
                    ),
                    ThreadEvent(
                      seq: 5,
                      threadId: 'th-1',
                      createdAt: '2026-11-30T11:05:00Z',
                      payload: ThreadEventPayloadMessageAssistant(
                        text: '最近一条回复',
                      ),
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadEvents:
              final params = ThreadEventsParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              if (params.beforeSeq == 4) {
                t.respondSuccess(
                  req.id,
                  const ThreadEventsResult(
                    latestSeq: 5,
                    hasMore: false,
                    events: <ThreadEvent>[
                      ThreadEvent(
                        seq: 2,
                        threadId: 'th-1',
                        createdAt: '2026-11-30T11:02:00Z',
                        payload: ThreadEventPayloadMessageUser(text: '更早的历史提问'),
                      ),
                      ThreadEvent(
                        seq: 3,
                        threadId: 'th-1',
                        createdAt: '2026-11-30T11:03:00Z',
                        payload: ThreadEventPayloadMessageAssistant(
                          text: '更早的历史回复',
                        ),
                      ),
                    ],
                  ).toJson(),
                );
              } else {
                t.respondSuccess(
                  req.id,
                  const ThreadEventsResult(
                    latestSeq: 6,
                    hasMore: false,
                    events: <ThreadEvent>[
                      ThreadEvent(
                        seq: 6,
                        threadId: 'th-1',
                        createdAt: '2026-11-30T11:06:00Z',
                        payload: ThreadEventPayloadNotice(
                          level: NoticeLevel.info,
                          message: '前向同步新事件',
                        ),
                      ),
                    ],
                  ).toJson(),
                );
              }
            case RpcMethods.threadUpdate:
              final params = ThreadUpdateParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              if (params.readSeq != null) {
                updatedReadSeqs.add(params.readSeq!);
              }
              t.respondSuccess(
                req.id,
                ThreadUpdateResult(
                  thread: buildTestThread(
                    id: 'th-1',
                    hostId: hostId,
                    projectId: 'proj-a',
                    title: '会话 1',
                    readSeq: params.readSeq ?? 0,
                    latestSeq: 6,
                  ),
                ).toJson(),
              );
            case RpcMethods.runStart:
              final params = RunStartParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              final queued = capturedRunCommandId != null;
              final runId = queued ? 'other-queued' : 'run-99';
              capturedRunCommandId = params.commandId;
              t.respondSuccess(
                req.id,
                RunStartResult(
                  receipt: CommandReceipt(
                    commandId: params.commandId,
                    createdAt: fixedTestNow.toIso8601String(),
                    result: <String, Object?>{'runId': runId},
                  ),
                  runId: runId,
                  status: queued ? RunStatus.queued : RunStatus.running,
                ).toJson(),
              );
            case RpcMethods.runInterrupt:
              expect(
                RunInterruptParams.fromJson(
                  req.params! as Map<String, Object?>,
                ).runId,
                'run-99',
              );
              interruptCalled = true;
              t.respondSuccess(
                req.id,
                const RunInterruptResult(
                  interrupted: true,
                  runId: 'run-99',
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
            uuidGeneratorProvider.overrideWithValue(
              () =>
                  capturedRunCommandId == null ? 'uuid-run-99' : 'uuid-queued',
            ),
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
              relayToken: 'tok-thread',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        final notifier = container.read(threadProvider.notifier);
        await notifier.openThread('th-1');
        await Future<void>.delayed(const Duration(milliseconds: 15));

        expect(container.read(threadProvider).events.map((e) => e.seq), <int>[
          4,
          5,
        ]);
        expect(container.read(threadProvider).hasMoreOlder, isTrue);
        expect(updatedReadSeqs, contains(5));

        // Backward pagination (`beforeSeq = 4`).
        await notifier.loadOlderEvents();
        expect(container.read(threadProvider).events.map((e) => e.seq), <int>[
          2,
          3,
          4,
          5,
        ]);
        expect(container.read(threadProvider).hasMoreOlder, isFalse);

        // Forward catch-up pagination (`afterSeq = 5`).
        await notifier.syncNewerEvents();
        expect(container.read(threadProvider).events.map((e) => e.seq), <int>[
          2,
          3,
          4,
          5,
          6,
        ]);

        // Start a run with idempotent UUID commandId.
        final startResult = await notifier.sendMessage('帮我分析性能瓶颈');
        expect(startResult?.runId, equals('run-99'));
        expect(capturedRunCommandId, equals('uuid-run-99'));
        expect(container.read(threadProvider).isRunActive, isTrue);

        // Deliver incremental streaming deltas (including stale duplicate revision).
        transport.deliverNotification(
          RpcNotifications.threadDelta,
          const ThreadDeltaParams(
            threadId: 'th-1',
            runId: 'run-99',
            revision: 1,
            kind: DeltaKind.reasoning,
            delta: '先检查热点函数…',
          ).toJson(),
        );
        transport.deliverNotification(
          RpcNotifications.threadDelta,
          const ThreadDeltaParams(
            threadId: 'th-1',
            runId: 'run-99',
            revision: 1,
            kind: DeltaKind.text,
            delta: '你好，',
          ).toJson(),
        );
        // Stale duplicate revision=1 for text should be ignored.
        transport.deliverNotification(
          RpcNotifications.threadDelta,
          const ThreadDeltaParams(
            threadId: 'th-1',
            runId: 'run-99',
            revision: 1,
            kind: DeltaKind.text,
            delta: '重复块',
          ).toJson(),
        );
        transport.deliverNotification(
          RpcNotifications.threadDelta,
          const ThreadDeltaParams(
            threadId: 'th-1',
            runId: 'run-99',
            revision: 2,
            kind: DeltaKind.text,
            delta: '这是实时流式输出。',
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 15));

        final streaming = container.read(threadProvider).streaming;
        expect(streaming?.reasoning, equals('先检查热点函数…'));
        expect(streaming?.text, equals('你好，这是实时流式输出。'));

        // Nested subagent events do not commit the parent run's live buffers.
        for (final (seq, payload) in const <(int, ThreadEventPayload)>[
          (
            7,
            ThreadEventPayloadReasoning(parentToolUseId: 'sub', text: '子任务思考'),
          ),
          (
            8,
            ThreadEventPayloadMessageAssistant(
              parentToolUseId: 'sub',
              text: '子任务结果',
            ),
          ),
        ]) {
          transport.deliverNotification(
            RpcNotifications.threadEvent,
            ThreadEventParams(
              event: ThreadEvent(
                seq: seq,
                threadId: 'th-1',
                runId: 'run-99',
                createdAt: '2026-11-30T11:06:30Z',
                payload: payload,
              ),
            ).toJson(),
          );
        }
        await Future<void>.delayed(Duration.zero);
        final nested = container.read(threadProvider);
        expect(nested.events.last.seq, 8);
        expect(nested.streaming?.text, streaming?.text);
        expect(nested.streaming?.reasoning, streaming?.reasoning);

        // Neither the RPC receipt nor the notifications for a queued follow-up
        // can replace the executing turn or discard its partial answer.
        final queued = await notifier.sendMessage('排在当前回复之后');
        expect(queued?.status, RunStatus.queued);
        expect(container.read(threadProvider).activeRun?.id, 'run-99');
        expect(container.read(threadProvider).streaming?.text, streaming?.text);
        for (final (seq, payload) in const <(int, ThreadEventPayload)>[
          (9, ThreadEventPayloadRunQueued()),
          (10, ThreadEventPayloadRunInterrupted(reason: '取消排队')),
        ]) {
          transport.deliverNotification(
            RpcNotifications.threadEvent,
            ThreadEventParams(
              event: ThreadEvent(
                seq: seq,
                threadId: 'th-1',
                runId: 'other-queued',
                createdAt: '2026-11-30T11:06:45Z',
                payload: payload,
              ),
            ).toJson(),
          );
          await Future<void>.delayed(Duration.zero);
          final current = container.read(threadProvider);
          expect(current.events.last.seq, seq);
          expect(current.activeRun?.id, 'run-99');
          expect(current.streaming?.text, streaming?.text);
        }

        // Interrupt active run.
        final interruptRes = await notifier.interruptRun();
        expect(interruptCalled, isTrue);
        expect(interruptRes?.interrupted, isTrue);

        // Final run-interrupted event clears streaming & activeRun cleanly.
        transport.deliverNotification(
          RpcNotifications.threadEvent,
          const ThreadEventParams(
            event: ThreadEvent(
              seq: 11,
              threadId: 'th-1',
              runId: 'run-99',
              createdAt: '2026-11-30T11:07:00Z',
              payload: ThreadEventPayloadRunInterrupted(reason: '用户手动中断'),
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 15));

        final finalState = container.read(threadProvider);
        expect(finalState.isRunActive, isFalse);
        expect(finalState.streaming, isNull);
        expect(finalState.latestSeq, equals(11));
      },
    );

    test(
      'preserves earlier thread.delta, avoids reviving terminal run, and ignores stale thread errors',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 55);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final runStartRequestIds = <String>[];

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
                  events: <ThreadEvent>[],
                  hasMore: false,
                  latestSeq: 0,
                ).toJson(),
              );
            case RpcMethods.threadUpdate:
              final params = ThreadUpdateParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                ThreadUpdateResult(
                  thread: buildTestThread(
                    id: params.threadId,
                    hostId: hostId,
                    projectId: 'proj-1',
                    title: params.threadId,
                    readSeq: params.readSeq ?? 0,
                    latestSeq: params.readSeq ?? 0,
                  ),
                ).toJson(),
              );
            case RpcMethods.threadUnsubscribe:
              t.respondSuccess(
                req.id,
                const ThreadUnsubscribeResult(unsubscribed: true).toJson(),
              );
            case RpcMethods.runStart:
              runStartRequestIds.add(req.id);
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(transport: transport),
        );
        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            uuidGeneratorProvider.overrideWithValue(() => 'uuid-race-cmd'),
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
              relayToken: 'tok-thread-race',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        final notifier = container.read(threadProvider.notifier);
        await notifier.openThread('th-race');

        // Case 1: thread.delta arrives BEFORE run.start RPC response.
        final send1 = notifier.sendMessage('测试先到达流式块');
        await Future<void>.delayed(const Duration(milliseconds: 10));

        transport.deliverNotification(
          RpcNotifications.threadDelta,
          const ThreadDeltaParams(
            threadId: 'th-race',
            runId: 'run-early-1',
            revision: 1,
            kind: DeltaKind.text,
            delta: '先到达的流式内容',
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));

        // Now resolve run.start RPC response -> must NOT wipe earlier streaming buffer!
        transport.respondSuccess(
          runStartRequestIds[0],
          RunStartResult(
            receipt: CommandReceipt(
              commandId: 'uuid-race-cmd',
              createdAt: fixedTestNow.toIso8601String(),
              result: const <String, Object?>{'runId': 'run-early-1'},
            ),
            runId: 'run-early-1',
            status: RunStatus.queued,
          ).toJson(),
        );
        await send1;

        expect(
          container.read(threadProvider).streaming?.text,
          equals('先到达的流式内容'),
        );
        expect(
          container.read(threadProvider).activeRun?.status,
          equals(RunStatus.running),
        );

        // Complete run-early-1 cleanly.
        transport.deliverNotification(
          RpcNotifications.threadEvent,
          const ThreadEventParams(
            event: ThreadEvent(
              seq: 1,
              threadId: 'th-race',
              runId: 'run-early-1',
              createdAt: '2026-11-30T11:10:00Z',
              payload: ThreadEventPayloadRunCompleted(),
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));

        // Case 2: run-completed arrives BEFORE run.start RPC response -> must NOT revive run!
        final send2 = notifier.sendMessage('极速完成的运行');
        await Future<void>.delayed(const Duration(milliseconds: 10));
        transport.deliverNotification(
          RpcNotifications.threadEvent,
          const ThreadEventParams(
            event: ThreadEvent(
              seq: 2,
              threadId: 'th-race',
              runId: 'run-fast-2',
              createdAt: '2026-11-30T11:11:00Z',
              payload: ThreadEventPayloadRunCompleted(),
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));

        transport.respondSuccess(
          runStartRequestIds[1],
          RunStartResult(
            receipt: CommandReceipt(
              commandId: 'uuid-race-cmd',
              createdAt: fixedTestNow.toIso8601String(),
              result: const <String, Object?>{'runId': 'run-fast-2'},
            ),
            runId: 'run-fast-2',
            status: RunStatus.running,
          ).toJson(),
        );
        await send2;

        expect(container.read(threadProvider).isRunActive, isFalse);
        expect(container.read(threadProvider).activeRun, isNull);
        expect(container.read(threadProvider).streaming, isNull);

        // A delayed chunk must not restart the completed run.
        transport.deliverNotification(
          RpcNotifications.threadDelta,
          const ThreadDeltaParams(
            threadId: 'th-race',
            runId: 'run-fast-2',
            revision: 5,
            kind: DeltaKind.text,
            delta: '延迟抵达的消息',
          ).toJson(),
        );
        await Future<void>.delayed(Duration.zero);
        expect(container.read(threadProvider).activeRun, isNull);
        expect(container.read(threadProvider).streaming, isNull);

        // Case 3: switching threads while sendMessage fails must NOT write error to new thread.
        final send3 = notifier.sendMessage('即将失败的旧会话请求');
        await Future<void>.delayed(const Duration(milliseconds: 10));
        await notifier.openThread('th-other');
        transport.respondFailure(
          runStartRequestIds[2],
          code: ErrorCode.threadBusy,
          message: '旧会话忙碌',
        );
        await send3;

        expect(container.read(threadProvider).threadId, equals('th-other'));
        expect(container.read(threadProvider).errorMessage, isNull);
      },
    );

    test(
      'forwards normalized reasoning effort on run.start and omits default/blank values',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 55);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final capturedParams = <RunStartParams>[];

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
            case RpcMethods.runStart:
              final params = RunStartParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              capturedParams.add(params);
              t.respondSuccess(
                req.id,
                RunStartResult(
                  receipt: CommandReceipt(
                    commandId: params.commandId,
                    createdAt: fixedTestNow.toIso8601String(),
                    result: const <String, Object?>{'runId': 'run-effort'},
                  ),
                  runId: 'run-effort-${capturedParams.length}',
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
            uuidGeneratorProvider.overrideWithValue(() => 'uuid-effort-run'),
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
              relayToken: 'tok-effort',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        final notifier = container.read(threadProvider.notifier);
        await notifier.openThread('th-effort');

        await notifier.sendMessage(
          '深度排查竞态问题',
          modelId: 'gemini-4-neon',
          effort: ' xhigh ',
        );
        await notifier.sendMessage('普通追问', effort: 'default');
        await notifier.sendMessage('空白 effort', effort: '   ');

        expect(capturedParams, hasLength(3));
        expect(capturedParams[0].modelId, equals('gemini-4-neon'));
        expect(capturedParams[0].effort, equals('xhigh'));
        expect(capturedParams[1].effort, isNull);
        expect(capturedParams[2].effort, isNull);
      },
    );
  });
}
