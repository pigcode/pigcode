import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/features/thread/thread_page.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  group('Inline Approval & Question widget flows', () {
    testWidgets(
      'submits all 3 inline approval decisions (allow-once, allow-for-session, deny)',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 97);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final recordedDecisions = <RunRespondApprovalParams>[];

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
                  pendingRequests: 3,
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
                ThreadSubscribeResult(
                  events: const <ThreadEvent>[],
                  hasMore: false,
                  latestSeq: 0,
                  thread: buildTestThread(
                    id:
                        (req.params! as Map<String, Object?>)['threadId']!
                            as String,
                    hostId: hostId,
                    projectId: 'project-approval',
                    title: '审批测试',
                  ),
                ).toJson(),
              );
            case RpcMethods.runRespondApproval:
              final params = RunRespondApprovalParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              recordedDecisions.add(params);
              t.respondSuccess(
                req.id,
                const RunRespondApprovalResult(
                  state: RequestActionState.applied,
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
              hostName: '测试主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-approval-ui',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: const MaterialApp(home: ThreadPage(threadId: 'th-appr')),
          ),
        );
        await tester.pumpAndSettle();

        // 1) allow-once
        transport.deliverNotification(
          RpcNotifications.requestPending,
          const RequestPendingParams(
            request: PendingRequestView(
              id: 'req-1',
              threadId: 'th-appr',
              runId: 'run-1',
              kind: PendingRequestKind.approval,
              createdAt: '2026-11-30T11:00:00Z',
              approval: ApprovalPayload(
                toolName: 'Bash',
                command: 'git status',
                summary: '检查工作区变更状态',
                riskLevel: 'low',
                allowsSessionGrant: true,
              ),
            ),
          ).toJson(),
        );
        await tester.pumpAndSettle();

        expect(find.text('Bash'), findsOneWidget);
        expect(find.text('git status'), findsOneWidget);
        await tester.tap(
          find.byKey(const ValueKey<String>('approval-allow-once-req-1')),
        );
        await tester.pumpAndSettle();

        // 2) allow-for-session
        transport.deliverNotification(
          RpcNotifications.requestPending,
          const RequestPendingParams(
            request: PendingRequestView(
              id: 'req-2',
              threadId: 'th-appr',
              runId: 'run-1',
              kind: PendingRequestKind.approval,
              createdAt: '2026-11-30T11:01:00Z',
              approval: ApprovalPayload(
                toolName: 'Edit',
                summary: '编辑配置文件',
                allowsSessionGrant: true,
              ),
            ),
          ).toJson(),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('approval-allow-session-req-2')),
        );
        await tester.pumpAndSettle();

        // 3) deny
        transport.deliverNotification(
          RpcNotifications.requestPending,
          const RequestPendingParams(
            request: PendingRequestView(
              id: 'req-3',
              threadId: 'th-appr',
              runId: 'run-1',
              kind: PendingRequestKind.approval,
              createdAt: '2026-11-30T11:02:00Z',
              approval: ApprovalPayload(
                toolName: 'Bash',
                command: 'rm -rf build',
                riskLevel: 'high',
              ),
            ),
          ).toJson(),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('approval-deny-req-3')),
        );
        await tester.pumpAndSettle();

        expect(recordedDecisions, hasLength(3));
        expect(recordedDecisions[0].decision, ApprovalDecision.allowOnce);
        expect(recordedDecisions[1].decision, ApprovalDecision.allowForSession);
        expect(recordedDecisions[2].decision, ApprovalDecision.deny);
        expect(find.text('工具审批请求'), findsNothing);
      },
    );

    testWidgets(
      'renders inline question card (single-select, multi-select, custom text) and submits run.answerQuestion',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 101);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        RunAnswerQuestionParams? submittedAnswer;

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
                  pendingRequests: 1,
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
                ThreadSubscribeResult(
                  events: const <ThreadEvent>[],
                  hasMore: false,
                  latestSeq: 0,
                  thread: buildTestThread(
                    id:
                        (req.params! as Map<String, Object?>)['threadId']!
                            as String,
                    hostId: hostId,
                    projectId: 'project-question',
                    title: '提问测试',
                  ),
                ).toJson(),
              );
            case RpcMethods.runAnswerQuestion:
              submittedAnswer = RunAnswerQuestionParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                const RunAnswerQuestionResult(
                  state: RequestActionState.applied,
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
              hostName: '测试主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-question-ui',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: const MaterialApp(home: ThreadPage(threadId: 'th-q')),
          ),
        );
        await tester.pumpAndSettle();

        transport.deliverNotification(
          RpcNotifications.requestPending,
          const RequestPendingParams(
            request: PendingRequestView(
              id: 'req-q-ui',
              threadId: 'th-q',
              runId: 'run-q',
              kind: PendingRequestKind.question,
              createdAt: '2026-11-30T11:05:00Z',
              questions: <QuestionItem>[
                QuestionItem(
                  id: 'q-single',
                  header: '部署策略',
                  question: '选择首选通道',
                  multiSelect: false,
                  options: <QuestionOption>[
                    QuestionOption(label: 'LAN 优先', description: '同局域网低延迟直连'),
                    QuestionOption(label: '仅中继'),
                  ],
                ),
                QuestionItem(
                  id: 'q-multi',
                  header: '验证项',
                  question: '需要覆盖哪些检查？',
                  multiSelect: true,
                  options: <QuestionOption>[
                    QuestionOption(label: '单元测试'),
                    QuestionOption(label: 'Widget 测试'),
                  ],
                ),
              ],
            ),
          ).toJson(),
        );
        await tester.pumpAndSettle();

        // Pending question card is anchored in the pending dock above the composer.
        expect(
          find.byKey(const ValueKey<String>('thread-pending-dock')),
          findsOneWidget,
        );

        // Simulate a small portrait phone with the software keyboard open.
        tester.view.devicePixelRatio = 1;
        tester.view.physicalSize = const Size(375, 667);
        tester.view.viewInsets = const FakeViewPadding(bottom: 301);
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        addTearDown(tester.view.resetViewInsets);
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        final dock = find.byKey(const ValueKey<String>('thread-pending-dock'));
        final composer = find.byKey(
          const ValueKey<String>('thread-composer-input'),
        );
        expect(
          tester.getBottomLeft(dock).dy,
          lessThanOrEqualTo(tester.getTopLeft(composer).dy),
        );
        expect(tester.getBottomLeft(composer).dy, lessThanOrEqualTo(366));
        final notes = find.byKey(
          const ValueKey<String>('question-input-q-single'),
        );
        await tester.enterText(notes, '保留选项说明');
        // Rotate with the keyboard open. A five-line draft must scroll inside
        // the field without pushing the send control underneath the keyboard.
        const draft = '一\n二\n三\n四\n五';
        await tester.enterText(composer, draft);
        tester.view.physicalSize = const Size(667, 375);
        tester.view.viewInsets = const FakeViewPadding(bottom: 200);
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        final send = find.byKey(const ValueKey<String>('thread-send-button'));
        expect(tester.getBottomLeft(send).dy, lessThanOrEqualTo(175));
        expect(tester.getTopLeft(send).dy, greaterThanOrEqualTo(56));
        final reveal = find.byKey(
          const ValueKey<String>('thread-show-pending'),
        );
        expect(reveal, findsOneWidget);
        expect(
          tester.getBottomLeft(reveal).dy,
          lessThanOrEqualTo(tester.getTopLeft(composer).dy),
        );
        expect(tester.widget<TextField>(composer).controller?.text, draft);
        await tester.tap(reveal);
        tester.view.resetViewInsets();
        await tester.pumpAndSettle();
        expect(reveal, findsNothing);
        expect(tester.getSize(dock).height, greaterThan(0));
        expect(tester.widget<TextField>(notes).controller?.text, '保留选项说明');
        tester.view.resetPhysicalSize();
        tester.view.resetDevicePixelRatio();
        await tester.pumpAndSettle();
        expect(tester.widget<TextField>(composer).controller?.text, draft);
        await tester.enterText(composer, '');
        await tester.enterText(notes, '');
        await tester.pumpAndSettle();

        // Select single-choice option.
        await tester.tap(find.text('LAN 优先'));
        await tester.pumpAndSettle();

        // Scroll inside the anchored pending dock so the second question & submit button are visible.
        await tester.drag(
          find.byKey(const ValueKey<String>('thread-pending-dock')),
          const Offset(0, -260),
        );
        await tester.pumpAndSettle();

        // Select multiple options and fill custom text.
        await tester.tap(find.text('单元测试'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Widget 测试'));
        await tester.pumpAndSettle();
        await tester.enterText(
          find.byKey(const ValueKey<String>('question-input-q-multi')),
          '补齐边界用例',
        );
        await tester.pumpAndSettle();

        // Another device syncs an older pending request ahead of the
        // in-progress form, then resolves it. The draft must follow its id.
        transport.deliverNotification(
          RpcNotifications.requestPending,
          const RequestPendingParams(
            request: PendingRequestView(
              id: 'other-question',
              threadId: 'th-q',
              runId: 'run-q',
              kind: PendingRequestKind.question,
              createdAt: '2026-11-30T11:04:00Z',
              questions: [QuestionItem(id: 'other', question: '另一个问题')],
            ),
          ).toJson(),
        );
        await tester.pumpAndSettle();
        expect(find.text('另一个问题'), findsOneWidget);
        transport.deliverNotification(
          RpcNotifications.requestResolved,
          const RequestResolvedParams(
            requestId: 'other-question',
            threadId: 'th-q',
            runId: 'run-q',
            state: RequestActionState.applied,
          ).toJson(),
        );
        await tester.pumpAndSettle();
        expect(find.text('另一个问题'), findsNothing);
        expect(find.text('补齐边界用例'), findsOneWidget);

        await tester.drag(
          find.byKey(const ValueKey<String>('thread-pending-dock')),
          const Offset(0, -250),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('question-submit-req-q-ui')),
        );
        await tester.pumpAndSettle();

        expect(submittedAnswer, isNotNull);
        expect(submittedAnswer!.requestId, equals('req-q-ui'));
        expect(submittedAnswer!.answers, hasLength(2));
        expect(submittedAnswer!.answers[0].questionId, equals('q-single'));
        expect(
          submittedAnswer!.answers[0].selected,
          equals(<String>['LAN 优先']),
        );
        expect(submittedAnswer!.answers[1].questionId, equals('q-multi'));
        expect(
          submittedAnswer!.answers[1].selected,
          containsAll(<String>['单元测试', 'Widget 测试']),
        );
        expect(submittedAnswer!.answers[1].customText, equals('补齐边界用例'));
        expect(find.text('Agent 提问'), findsNothing);
      },
    );
  });
}
