import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  group('ApprovalNotifier', () {
    test('补页只有终止事件时撤销对应的旧请求，保留其他任务并阻止迟到的旧页恢复请求', () {
      final container = ProviderContainer();
      addTearDown(container.dispose);
      final notifier = container.read(approvalProvider.notifier);
      ThreadEvent event(int seq, String run, ThreadEventPayload payload) =>
          ThreadEvent(
            seq: seq,
            threadId: 'thread',
            runId: run,
            createdAt: fixedTestNow.toIso8601String(),
            payload: payload,
          );
      final ask = event(
        1,
        'active',
        const ThreadEventPayloadQuestionRequested(
          requestId: 'question',
          questions: [],
        ),
      );
      notifier.hydrateFromThreadEvents('thread', [ask]);
      notifier.hydrateFromThreadEvents('thread', [
        event(3, 'other', const ThreadEventPayloadRunInterrupted()),
      ]);
      expect(container.read(approvalProvider).pendingCount, 1);
      notifier.hydrateFromThreadEvents('thread', [
        event(5, 'active', const ThreadEventPayloadRunInterrupted()),
      ]);
      expect(container.read(approvalProvider).pendingCount, 0);
      notifier.hydrateFromThreadEvents('thread', [
        ask,
        event(
          2,
          'other',
          const ThreadEventPayloadQuestionRequested(
            requestId: 'late-question',
            questions: [],
          ),
        ),
      ]);
      expect(container.read(approvalProvider).pendingCount, 0);
    });

    test(
      'tracks request.pending, hydrates request.details, submits approval decisions & question answers',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 61);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final approvalCalls = <RunRespondApprovalParams>[];
        final questionCalls = <RunAnswerQuestionParams>[];

        const detailRequest = PendingRequestView(
          id: 'req-detail',
          threadId: 'th-2',
          runId: 'run-2',
          kind: PendingRequestKind.approval,
          createdAt: '2026-11-30T11:00:00Z',
          approval: ApprovalPayload(
            toolName: 'Bash',
            command: 'cargo test',
            allowsSessionGrant: true,
          ),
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
                  activeRuns: 1,
                  pendingRequests: 2,
                ).toJson(),
              );
            case RpcMethods.requestDetails:
              t.respondSuccess(
                req.id,
                const RequestDetailsResult(request: detailRequest).toJson(),
              );
            case RpcMethods.runRespondApproval:
              final params = RunRespondApprovalParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              approvalCalls.add(params);
              final actionState = params.requestId == 'req-already'
                  ? RequestActionState.alreadyHandled
                  : RequestActionState.applied;
              t.respondSuccess(
                req.id,
                RunRespondApprovalResult(state: actionState).toJson(),
              );
            case RpcMethods.runAnswerQuestion:
              final params = RunAnswerQuestionParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              questionCalls.add(params);
              t.respondSuccess(
                req.id,
                const RunAnswerQuestionResult(
                  state: RequestActionState.applied,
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
              relayToken: 'tok-approval',
            );

        container.read(approvalProvider);
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 15));

        // Incoming pending approval and question notifications.
        transport.deliverNotification(
          RpcNotifications.requestPending,
          const RequestPendingParams(
            request: PendingRequestView(
              id: 'req-app-1',
              threadId: 'th-1',
              runId: 'run-1',
              kind: PendingRequestKind.approval,
              createdAt: '2026-11-30T11:01:00Z',
              approval: ApprovalPayload(
                toolName: 'Write',
                summary: '修改 lib/main.dart',
                allowsSessionGrant: true,
              ),
            ),
          ).toJson(),
        );
        transport.deliverNotification(
          RpcNotifications.requestPending,
          const RequestPendingParams(
            request: PendingRequestView(
              id: 'req-q-1',
              threadId: 'th-1',
              runId: 'run-1',
              kind: PendingRequestKind.question,
              createdAt: '2026-11-30T11:02:00Z',
              questions: <QuestionItem>[
                QuestionItem(
                  id: 'q1',
                  question: '选择目标平台',
                  multiSelect: true,
                  options: <QuestionOption>[
                    QuestionOption(label: 'iOS'),
                    QuestionOption(label: 'Android'),
                  ],
                ),
              ],
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 15));

        expect(container.read(approvalProvider).pendingCount, equals(2));
        expect(
          container.read(approvalProvider).pendingForThread('th-1'),
          hasLength(2),
        );

        // Fetch details for another request.
        final fetched = await container
            .read(approvalProvider.notifier)
            .fetchRequestDetails('req-detail');
        expect(fetched?.approval?.toolName, equals('Bash'));
        expect(container.read(approvalProvider).pendingCount, equals(3));

        // Respond to approval (`allowForSession`).
        final approvalState = await container
            .read(approvalProvider.notifier)
            .respondApproval(
              requestId: 'req-app-1',
              decision: ApprovalDecision.allowForSession,
            );
        expect(approvalState, equals(RequestActionState.applied));
        expect(approvalCalls.single.decision, ApprovalDecision.allowForSession);
        expect(
          container.read(approvalProvider).pendingById.containsKey('req-app-1'),
          isFalse,
        );

        // Answer question.
        final answerState = await container
            .read(approvalProvider.notifier)
            .answerQuestion(
              requestId: 'req-q-1',
              answers: const <QuestionAnswer>[
                QuestionAnswer(
                  questionId: 'q1',
                  selected: <String>['iOS', 'Android'],
                  customText: '均需真机验证',
                ),
              ],
            );
        expect(answerState, equals(RequestActionState.applied));
        expect(questionCalls.single.answers.single.selected, <String>[
          'iOS',
          'Android',
        ]);
        expect(
          questionCalls.single.answers.single.customText,
          equals('均需真机验证'),
        );

        // Handle already-handled feedback cleanly.
        final alreadyRes = await container
            .read(approvalProvider.notifier)
            .respondApproval(
              requestId: 'req-already',
              decision: ApprovalDecision.deny,
            );
        expect(alreadyRes, equals(RequestActionState.alreadyHandled));
        expect(container.read(approvalProvider).lastFeedback, contains('其他设备'));
      },
    );

    test(
      'ignores stale request.details and approval responses after switching active hosts',
      () async {
        final store = InMemorySecureStore();
        final hostKeyA = await testHostKeyPair(seedByte: 63);
        final hostKeyB = await testHostKeyPair(seedByte: 65);
        final hostIdA = await hostKeyA.fingerprintHex();
        final hostIdB = await hostKeyB.fingerprintHex();

        final transportA = FakeRpcTransport(syncDelivery: true);
        final transportB = FakeRpcTransport();
        String? pendingDetailsReqId;
        String? pendingRespondReqId;
        String? pendingAnswerReqId;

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
                  activeRuns: 1,
                  pendingRequests: 1,
                ).toJson(),
              );
            case RpcMethods.requestDetails:
              pendingDetailsReqId = req.id;
            case RpcMethods.runRespondApproval:
              pendingRespondReqId = req.id;
            case RpcMethods.runAnswerQuestion:
              pendingAnswerReqId = req.id;
          }
        };
        transportB.onRequest = (req, t) {
          if (req.method == RpcMethods.hostStatus) {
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

        container.read(approvalProvider);
        await container
            .read(connectionProvider.notifier)
            .connectToHost(hostIdA);
        await Future<void>.delayed(const Duration(milliseconds: 15));

        final detailsFuture = container
            .read(approvalProvider.notifier)
            .fetchRequestDetails('req-from-a');
        final respondFuture = container
            .read(approvalProvider.notifier)
            .respondApproval(
              requestId: 'req-from-a',
              decision: ApprovalDecision.allowOnce,
            );
        final answerFuture = container
            .read(approvalProvider.notifier)
            .answerQuestion(
              requestId: 'req-q-from-a',
              answers: const <QuestionAnswer>[
                QuestionAnswer(questionId: 'q1', selected: <String>['A']),
              ],
            );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(pendingDetailsReqId, isNotNull);
        expect(pendingRespondReqId, isNotNull);
        expect(pendingAnswerReqId, isNotNull);

        // Deliver real RpcSuccess + RpcFailure responses from Host A right as
        // activeHostId switches to Host B to verify both try & catch hostId
        // guards block cross-host pending request / feedback / error pollution.
        var injectedLateResponses = false;
        final sub = container.listen<HostConnectionState>(connectionProvider, (
          previous,
          next,
        ) {
          if (!injectedLateResponses && next.activeHostId == hostIdB) {
            injectedLateResponses = true;
            transportA.respondSuccess(
              pendingDetailsReqId!,
              const RequestDetailsResult(
                request: PendingRequestView(
                  id: 'req-from-a',
                  threadId: 'th-a',
                  runId: 'run-a',
                  kind: PendingRequestKind.approval,
                  createdAt: '2026-11-30T11:00:00Z',
                  approval: ApprovalPayload(
                    toolName: 'Bash',
                    summary: 'Host A stale request',
                    allowsSessionGrant: true,
                  ),
                ),
              ).toJson(),
            );
            transportA.respondSuccess(
              pendingRespondReqId!,
              const RunRespondApprovalResult(
                state: RequestActionState.applied,
              ).toJson(),
            );
            transportA.respondFailure(
              pendingAnswerReqId!,
              code: ErrorCode.internalError,
              message: 'Host A stale answer failure',
            );
          }
        });
        addTearDown(sub.close);

        // Switch to Host B while Host A's RPCs are still in flight.
        await container
            .read(connectionProvider.notifier)
            .connectToHost(hostIdB);
        await Future<void>.delayed(const Duration(milliseconds: 15));

        expect(injectedLateResponses, isTrue);
        final staleDetails = await detailsFuture;
        final staleAction = await respondFuture;
        final staleAnswer = await answerFuture;
        expect(staleDetails?.id, equals('req-from-a'));
        expect(staleAction, equals(RequestActionState.applied));
        expect(staleAnswer, isNull);

        final stateB = container.read(approvalProvider);
        expect(stateB.hostId, equals(hostIdB));
        expect(stateB.pendingById, isEmpty);
        expect(stateB.submittingIds, isEmpty);
        expect(stateB.lastFeedback, isNull);
        expect(stateB.errorMessage, isNull);
      },
    );
  });
}
