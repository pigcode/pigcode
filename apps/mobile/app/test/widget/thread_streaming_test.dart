import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:gpt_markdown/gpt_markdown.dart';
import 'package:pigcode_mobile/features/thread/thread_page.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  group('Thread timeline, streaming & interrupt widget flows', () {
    testWidgets(
      'paginates history via seq, streams thread.delta via GptMarkdown, and triggers run.interrupt',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 89);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        var interruptRequested = false;
        var subscriptions = 0;
        RunStartParams? startedRun;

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
              if (++subscriptions == 1) {
                t.respondFailure(
                  req.id,
                  code: ErrorCode.threadBusy,
                  message: '请重新同步',
                );
                return;
              }
              t.respondSuccess(
                req.id,
                const ThreadSubscribeResult(
                  latestSeq: 4,
                  hasMore: true,
                  events: <ThreadEvent>[
                    ThreadEvent(
                      seq: 3,
                      threadId: 'th-stream',
                      createdAt: '2026-11-30T11:10:00Z',
                      payload: ThreadEventPayloadMessageUser(text: '请总结模块职责'),
                    ),
                    ThreadEvent(
                      seq: 4,
                      threadId: 'th-stream',
                      createdAt: '2026-11-30T11:11:00Z',
                      payload: ThreadEventPayloadMessageAssistant(
                        text: '历史消息已加载完成。',
                      ),
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadEvents:
              t.respondSuccess(
                req.id,
                const ThreadEventsResult(
                  latestSeq: 4,
                  hasMore: false,
                  events: <ThreadEvent>[
                    ThreadEvent(
                      seq: 1,
                      threadId: 'th-stream',
                      createdAt: '2026-11-30T11:01:00Z',
                      payload: ThreadEventPayloadMessageUser(text: '最早的一条历史消息'),
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadUpdate:
              t.respondSuccess(
                req.id,
                ThreadUpdateResult(
                  thread: buildTestThread(
                    id: 'th-stream',
                    hostId: hostId,
                    projectId: 'proj-1',
                    title: '实时流式验证会话',
                    readSeq: 4,
                    latestSeq: 4,
                  ),
                ).toJson(),
              );
            case RpcMethods.runStart:
              startedRun = RunStartParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                RunStartResult(
                  receipt: CommandReceipt(
                    commandId: startedRun!.commandId,
                    createdAt: fixedTestNow.toIso8601String(),
                    result: const <String, Object?>{'runId': 'run-live-1'},
                  ),
                  runId: 'run-live-1',
                  status: RunStatus.running,
                ).toJson(),
              );
            case RpcMethods.runInterrupt:
              interruptRequested = true;
              t.respondSuccess(
                req.id,
                const RunInterruptResult(
                  interrupted: true,
                  runId: 'run-live-1',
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
            uuidGeneratorProvider.overrideWithValue(() => 'uuid-stream-run-1'),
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
              relayToken: 'tok-stream',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        final summary = buildTestThread(
          id: 'th-stream',
          hostId: hostId,
          projectId: 'proj-1',
          title: '实时流式验证会话',
        );

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              home: ThreadPage(threadId: 'th-stream', initialSummary: summary),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // A failed first load is not an empty conversation with a composer.
        expect(find.text('会话尚未同步'), findsOneWidget);
        expect(find.text('主机正忙，请稍后重试。'), findsOneWidget);
        expect(find.textContaining('暂无会话记录'), findsNothing);
        // Subscription errors are recoverable without leaving the thread.
        expect(
          find.byKey(const ValueKey<String>('thread-composer-input')),
          findsNothing,
        );
        await tester.tap(find.text('重新同步'));
        await tester.pumpAndSettle();
        expect(subscriptions, 2);
        expect(find.text('重新同步'), findsNothing);

        // Backward seq pagination via "加载更早记录" button.
        expect(find.text('加载更早记录'), findsOneWidget);
        await tester.tap(
          find.byKey(const ValueKey<String>('thread-load-older-button')),
        );
        await tester.pumpAndSettle();
        expect(find.text('最早的一条历史消息'), findsOneWidget);
        expect(find.text('加载更早记录'), findsNothing);

        // Send a new prompt via composer -> triggers run.start with UUID commandId.
        await tester.enterText(
          find.byKey(const ValueKey<String>('thread-composer-input')),
          '请输出核心步骤',
        );
        await tester.pump();
        await tester.tap(
          find.byKey(const ValueKey<String>('thread-send-button')),
        );
        await tester.pumpAndSettle();

        expect(startedRun?.commandId, equals('uuid-stream-run-1'));
        expect(
          find.byKey(const ValueKey<String>('thread-interrupt-button')),
          findsOneWidget,
        );

        // Push incremental thread.delta chunks -> rendered via GptMarkdown.
        transport.deliverNotification(
          RpcNotifications.threadDelta,
          const ThreadDeltaParams(
            threadId: 'th-stream',
            runId: 'run-live-1',
            revision: 1,
            kind: DeltaKind.text,
            delta: '第一步：连接中继；',
          ).toJson(),
        );
        transport.deliverNotification(
          RpcNotifications.threadDelta,
          const ThreadDeltaParams(
            threadId: 'th-stream',
            runId: 'run-live-1',
            revision: 2,
            kind: DeltaKind.text,
            delta: '第二步：完成验证。',
          ).toJson(),
        );
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 50));

        expect(
          find.byKey(const ValueKey<String>('streaming-assistant-bubble')),
          findsOneWidget,
        );
        final streamingMarkdown = tester.widget<GptMarkdown>(
          find.descendant(
            of: find.byKey(
              const ValueKey<String>('streaming-assistant-bubble'),
            ),
            matching: find.byType(GptMarkdown),
          ),
        );
        expect(streamingMarkdown.data, equals('第一步：连接中继；第二步：完成验证。'));

        // Tap one-tap interrupt button while run is active.
        await tester.tap(
          find.byKey(const ValueKey<String>('thread-interrupt-button')),
        );
        await tester.pumpAndSettle();
        expect(interruptRequested, isTrue);

        // Final run-interrupted event hides interrupt button & clears streaming bubble.
        transport.deliverNotification(
          RpcNotifications.threadEvent,
          const ThreadEventParams(
            event: ThreadEvent(
              seq: 5,
              threadId: 'th-stream',
              runId: 'run-live-1',
              createdAt: '2026-11-30T11:12:00Z',
              payload: ThreadEventPayloadRunInterrupted(reason: '已由手机端中断'),
            ),
          ).toJson(),
        );
        await tester.pumpAndSettle();

        expect(
          find.byKey(const ValueKey<String>('streaming-assistant-bubble')),
          findsNothing,
        );
        expect(
          find.byKey(const ValueKey<String>('thread-interrupt-button')),
          findsNothing,
        );
        expect(find.textContaining('已由手机端中断'), findsOneWidget);
      },
    );
  });
}
