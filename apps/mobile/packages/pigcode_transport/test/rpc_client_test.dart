import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:pigcode_transport/pigcode_transport.dart';
import 'package:test/test.dart';

/// In-memory [RpcTransport] test double mirroring Wave 4a `FakeRpcTransport`.
final class FakeRpcTransport implements RpcTransport {
  final StreamController<Uint8List> _incoming =
      StreamController<Uint8List>.broadcast();
  final List<RpcRequest> sentRequests = <RpcRequest>[];
  Future<void> Function(RpcRequest request)? onRequest;
  bool _closed = false;

  @override
  Stream<Uint8List> get incomingMessages => _incoming.stream;

  @override
  bool get isClosed => _closed;

  @override
  Future<void> sendMessage(Uint8List payload) async {
    if (_closed) {
      throw StateError('FakeRpcTransport is closed.');
    }
    final map = jsonDecode(utf8.decode(payload)) as Map<String, Object?>;
    final req = RpcRequest.fromJson(map);
    sentRequests.add(req);
    final handler = onRequest;
    if (handler != null) {
      await handler(req);
    }
  }

  void deliverMessage(RpcMessage message) {
    if (_closed || _incoming.isClosed) {
      return;
    }
    _incoming.add(
      Uint8List.fromList(utf8.encode(jsonEncode(message.toJson()))),
    );
  }

  void deliverRawBytes(List<int> bytes) {
    if (_closed || _incoming.isClosed) {
      return;
    }
    _incoming.add(Uint8List.fromList(bytes));
  }

  void simulateDisconnect() {
    if (_closed) {
      return;
    }
    _closed = true;
    if (!_incoming.isClosed) {
      unawaited(_incoming.close());
    }
  }

  @override
  Future<void> close() async {
    simulateDisconnect();
  }
}

void main() {
  test(
    'an older host never receives a turn with an unverified reference',
    () async {
      final transport = FakeRpcTransport();
      final client = PigcodeRpcClient(transport: transport);
      addTearDown(client.close);
      var supported = false;
      const refs = <KbTurnRef>[
        KbTurnRef(
          hostId: 'host',
          kbId: 'A',
          kind: KbReferenceKind.note,
          value: '手册/部署 说明.md',
          noteKey: 'nt_a',
        ),
        KbTurnRef(
          hostId: 'host',
          kbId: 'B',
          kind: KbReferenceKind.note,
          value: '手册/部署 说明.md',
          noteKey: 'path:手册/部署 说明.md',
          contentSha256: 'digest',
        ),
      ];
      transport.onRequest = (req) async {
        if (req.method == RpcMethods.kbList) {
          transport.deliverMessage(
            RpcSuccess(
              id: req.id,
              result: <String, Object?>{
                'kbs': <Object?>[],
                if (supported) 'supportsTurnRefs': true,
              },
            ),
          );
          return;
        }
        transport.deliverMessage(
          RpcSuccess(
            id: req.id,
            result: const RunStartResult(
              runId: 'test',
              status: RunStatus.queued,
              receipt: CommandReceipt(
                commandId: 'cmd',
                createdAt: '2026-12-16',
                result: {},
              ),
            ).toJson(),
          ),
        );
      };
      const start = RunStartParams(
        threadId: 'thread',
        commandId: 'cmd',
        text: '比较',
        kbRefs: refs,
      );
      const create = ThreadCreateParams(
        projectId: 'project',
        instanceId: 'local',
        commandId: 'cmd',
        text: '比较',
        permissionMode: PermissionMode.approvalRequired,
        kbRefs: refs,
      );
      for (final op in <Future<Object?> Function()>[
        () => client.runStart(start),
        () => client.threadCreate(create),
        for (final text in ['检查 @note:部署', '请看@note:部署，帮我核对', '请看@note:'])
          () => client.runStart(
            RunStartParams(threadId: 'thread', commandId: 'cmd', text: text),
          ),
      ]) {
        await expectLater(
          op(),
          throwsA(
            isA<RpcClientException>().having(
              (e) => e.message,
              'message',
              contains('升级主机'),
            ),
          ),
        );
      }
      expect(
        transport.sentRequests.map((r) => r.method),
        everyElement(RpcMethods.kbList),
      );
      await client.runStart(
        const RunStartParams(
          threadId: 'thread',
          commandId: 'cmd',
          text: '普通消息',
        ),
      );
      expect(transport.sentRequests, hasLength(6));
      supported = true;
      await client.runStart(start);
      final sent = transport.sentRequests.last;
      expect(sent.method, RpcMethods.runStart);
      expect(
        RunStartParams.fromJson(sent.params! as Map<String, Object?>).kbRefs,
        refs,
      );
      expect(ThreadCreateParams.fromJson(create.toJson()).kbRefs, refs);
    },
  );

  group('PigcodeRpcClient full-duplex JSON-RPC 2.0', () {
    test('handles concurrent out-of-order responses cleanly', () async {
      final transport = FakeRpcTransport();
      final client = PigcodeRpcClient(transport: transport);
      addTearDown(client.close);

      final received = <RpcRequest>[];
      transport.onRequest = (req) async {
        received.add(req);
      };

      const count = 30;
      final futures = <Future<Object?>>[];
      for (var i = 0; i < count; i++) {
        futures.add(
          client.call('test.echo', params: <String, Object?>{'index': i}),
        );
      }

      // Give microtasks a tick so all requests are sent.
      await Future<void>.delayed(const Duration(milliseconds: 5));
      expect(received, hasLength(count));
      expect(client.pendingCount, equals(count));

      // Respond in reverse order!
      for (final req in received.reversed) {
        final idx = (req.params! as Map<String, Object?>)['index']! as int;
        transport.deliverMessage(
          RpcSuccess(id: req.id, result: <String, Object?>{'echo': idx}),
        );
      }

      final results = await Future.wait(futures);
      for (var i = 0; i < count; i++) {
        expect(results[i], equals(<String, Object?>{'echo': i}));
      }
      expect(client.pendingCount, equals(0));
    });

    test(
      'sustains > 20 consecutive frames & streaming notifications without disconnect limit',
      () async {
        final transport = FakeRpcTransport();
        final client = PigcodeRpcClient(transport: transport);
        addTearDown(client.close);

        final deltas = <ThreadDeltaParams>[];
        final sub = client.events.listen((event) {
          if (event is ThreadDeltaNotification) {
            deltas.add(event.params);
          }
        });
        addTearDown(sub.cancel);

        transport.onRequest = (req) async {
          // Interleave a streaming notification before replying to every request.
          final n = (req.params! as Map<String, Object?>)['n']! as int;
          transport.deliverMessage(
            RpcNotification(
              method: RpcNotifications.threadDelta,
              params: ThreadDeltaParams(
                threadId: 'thr-1',
                runId: 'run-1',
                revision: n,
                kind: DeltaKind.text,
                delta: 'chunk-$n ',
              ).toJson(),
            ),
          );
          transport.deliverMessage(
            RpcSuccess(id: req.id, result: <String, Object?>{'ok': n}),
          );
        };

        // Send 60 sequential requests + 60 interleaved notifications = 120 frames (far above legacy 16-frame cap).
        for (var i = 1; i <= 60; i++) {
          final res = await client.call(
            'test.step',
            params: <String, Object?>{'n': i},
          );
          expect(res, equals(<String, Object?>{'ok': i}));
        }

        // Also push 30 burst notifications directly with no request pending.
        for (var i = 61; i <= 90; i++) {
          transport.deliverMessage(
            RpcNotification(
              method: RpcNotifications.threadDelta,
              params: ThreadDeltaParams(
                threadId: 'thr-1',
                runId: 'run-1',
                revision: i,
                kind: DeltaKind.text,
                delta: 'burst-$i ',
              ).toJson(),
            ),
          );
        }
        await Future<void>.delayed(const Duration(milliseconds: 10));

        expect(deltas, hasLength(90));
        expect(deltas.first.revision, equals(1));
        expect(deltas.last.revision, equals(90));
        expect(client.isClosed, isFalse);
      },
    );

    test(
      'enforces independent per-request timeout while sibling requests succeed',
      () async {
        final transport = FakeRpcTransport();
        final client = PigcodeRpcClient(
          transport: transport,
          defaultTimeout: const Duration(seconds: 5),
        );
        addTearDown(client.close);

        String? slowId;
        transport.onRequest = (req) async {
          if (req.method == 'slow.op') {
            slowId = req.id;
            // Intentionally never respond before timeout.
            return;
          }
          transport.deliverMessage(
            RpcSuccess(id: req.id, result: <String, Object?>{'fast': true}),
          );
        };

        final slowFuture = client.call(
          'slow.op',
          timeout: const Duration(milliseconds: 60),
        );
        final fastResult = await client.call('fast.op');
        expect(fastResult, equals(<String, Object?>{'fast': true}));

        await expectLater(
          slowFuture,
          throwsA(
            isA<RpcClientException>()
                .having((e) => e.code, 'code', RpcClientErrorCode.timeout)
                .having((e) => e.method, 'method', 'slow.op'),
          ),
        );
        expect(client.pendingCount, equals(0));

        // Late response for timed-out ID must be ignored gracefully.
        transport.deliverMessage(
          RpcSuccess(id: slowId!, result: <String, Object?>{'late': true}),
        );
        await Future<void>.delayed(const Duration(milliseconds: 5));
        expect(client.isClosed, isFalse);
      },
    );

    test(
      'supports cooperative RpcCancelToken both in-flight and pre-cancelled',
      () async {
        final transport = FakeRpcTransport();
        final client = PigcodeRpcClient(transport: transport);
        addTearDown(client.close);

        final preCancelled = RpcCancelToken()..cancel('already cancelled');
        await expectLater(
          client.call('test.neverSent', cancelToken: preCancelled),
          throwsA(
            isA<RpcClientException>().having(
              (e) => e.code,
              'code',
              RpcClientErrorCode.cancelled,
            ),
          ),
        );
        expect(transport.sentRequests, isEmpty);

        final token = RpcCancelToken();
        final pending = client.call('test.cancellable', cancelToken: token);
        await Future<void>.delayed(const Duration(milliseconds: 5));
        expect(client.pendingCount, equals(1));

        token.cancel('user navigated away');
        await expectLater(
          pending,
          throwsA(
            isA<RpcClientException>()
                .having((e) => e.code, 'code', RpcClientErrorCode.cancelled)
                .having(
                  (e) => e.message,
                  'message',
                  contains('user navigated away'),
                ),
          ),
        );
        expect(client.pendingCount, equals(0));
      },
    );

    test(
      'wakes and fails all pending requests immediately upon transport disconnect',
      () async {
        final transport = FakeRpcTransport();
        final client = PigcodeRpcClient(transport: transport);
        addTearDown(client.close);

        final f1 = client.call('op.1');
        final f2 = client.call('op.2');
        final f3 = client.call('op.3');
        await Future<void>.delayed(const Duration(milliseconds: 5));
        expect(client.pendingCount, equals(3));

        transport.simulateDisconnect();

        for (final f in <Future<Object?>>[f1, f2, f3]) {
          await expectLater(
            f,
            throwsA(
              isA<RpcClientException>().having(
                (e) => e.code,
                'code',
                RpcClientErrorCode.disconnected,
              ),
            ),
          );
        }
        expect(client.pendingCount, equals(0));
        expect(client.isClosed, isTrue);

        // Subsequent calls fail immediately.
        await expectLater(
          client.call('op.afterDisconnect'),
          throwsA(
            isA<RpcClientException>().having(
              (e) => e.code,
              'code',
              RpcClientErrorCode.closed,
            ),
          ),
        );
      },
    );

    test(
      'maps structured RpcFailure to RpcRemoteException with ErrorCode metadata',
      () async {
        final transport = FakeRpcTransport();
        final client = PigcodeRpcClient(transport: transport);
        addTearDown(client.close);

        transport.onRequest = (req) async {
          transport.deliverMessage(
            RpcFailure(
              id: req.id,
              error: const RpcError(
                code: ErrorCode.forbidden,
                message: 'Desktop-only method rejected for mobile role',
                retryable: false,
                details: <String, Object?>{'method': 'project.add'},
              ),
            ),
          );
        };

        await expectLater(
          client.call(DesktopOnlyRpcMethods.projectAdd),
          throwsA(
            isA<RpcRemoteException>()
                .having((e) => e.code, 'code', ErrorCode.forbidden)
                .having((e) => e.retryable, 'retryable', isFalse)
                .having(
                  (e) => e.method,
                  'method',
                  DesktopOnlyRpcMethods.projectAdd,
                ),
          ),
        );
      },
    );

    test(
      'typed Mobile API methods and all 8 HostNotification types roundtrip cleanly',
      () async {
        final transport = FakeRpcTransport();
        final client = PigcodeRpcClient(transport: transport);
        addTearDown(client.close);

        final hostId = 'a' * 64;
        final deviceId = 'b' * 64;
        const project = ProjectSummary(
          id: 'proj-1',
          name: 'pigcode',
          createdAt: '2026-11-30T00:00:00Z',
        );
        final thread = ThreadSummary(
          id: 'thr-1',
          hostId: hostId,
          projectId: 'proj-1',
          title: 'Build transport',
          status: ThreadStatus.running,
          pinned: true,
          archived: false,
          unread: false,
          readSeq: 1,
          latestSeq: 2,
          defaultAgentId: 'claude',
          permissionMode: PermissionMode.fullAccess,
          planMode: false,
          updatedAt: '2026-11-30T00:00:01Z',
        );
        const receipt = CommandReceipt(
          commandId: 'cmd-1',
          createdAt: '2026-11-30T00:00:01Z',
          result: <String, Object?>{'runId': 'run-1'},
        );
        const threadEvent = ThreadEvent(
          seq: 1,
          threadId: 'thr-1',
          runId: 'run-1',
          createdAt: '2026-11-30T00:00:01Z',
          payload: ThreadEventPayloadMessageUser(text: 'Hello'),
        );
        const pendingReq = PendingRequestView(
          id: 'req-1',
          threadId: 'thr-1',
          runId: 'run-1',
          kind: PendingRequestKind.approval,
          createdAt: '2026-11-30T00:00:02Z',
          approval: ApprovalPayload(toolName: 'Bash', summary: 'Run dart test'),
        );

        transport.onRequest = (req) async {
          final Map<String, Object?> result = switch (req.method) {
            RpcMethods.hostStatus => HostStatusResult(
              hostId: hostId,
              hostName: 'MacBook Pro',
              deviceId: deviceId,
              runtime: 'headless',
              protocolVersion: 1,
              activeRuns: 1,
              pendingRequests: 1,
            ).toJson(),
            RpcMethods.relayAcknowledge => const RelayAcknowledgeResult(
              acknowledged: true,
              relayRevision: 'rev-1',
            ).toJson(),
            RpcMethods.projectList => const ProjectListResult(
              projects: <ProjectSummary>[project],
            ).toJson(),
            RpcMethods.threadList => ThreadListResult(
              threads: <ThreadSummary>[thread],
            ).toJson(),
            RpcMethods.threadDraftOptions => const ThreadDraftOptionsResult(
              defaultInstanceId: 'inst-1',
              instances: <AgentInstanceOption>[],
            ).toJson(),
            RpcMethods.threadCreate => ThreadCreateResult(
              receipt: receipt,
              runId: 'run-1',
              thread: thread,
            ).toJson(),
            RpcMethods.threadUpdate => ThreadUpdateResult(
              thread: thread,
            ).toJson(),
            RpcMethods.threadSubscribe => const ThreadSubscribeResult(
              events: <ThreadEvent>[threadEvent],
              hasMore: false,
              latestSeq: 1,
            ).toJson(),
            RpcMethods.threadUnsubscribe => const ThreadUnsubscribeResult(
              unsubscribed: true,
            ).toJson(),
            RpcMethods.threadEvents => const ThreadEventsResult(
              events: <ThreadEvent>[threadEvent],
              hasMore: false,
              latestSeq: 1,
            ).toJson(),
            RpcMethods.runStart => const RunStartResult(
              receipt: receipt,
              runId: 'run-1',
              status: RunStatus.running,
            ).toJson(),
            RpcMethods.runInterrupt => const RunInterruptResult(
              interrupted: true,
              runId: 'run-1',
            ).toJson(),
            RpcMethods.commandReceipt => const CommandReceiptResult(
              receipt: receipt,
            ).toJson(),
            RpcMethods.requestDetails => const RequestDetailsResult(
              request: pendingReq,
            ).toJson(),
            RpcMethods.runRespondApproval => const RunRespondApprovalResult(
              state: RequestActionState.applied,
            ).toJson(),
            RpcMethods.runAnswerQuestion => const RunAnswerQuestionResult(
              state: RequestActionState.applied,
            ).toJson(),
            RpcMethods.attachmentUpload => const AttachmentUploadResult(
              attachment: ImageAttachmentRef(
                fileName: 'shot.png',
                id: 'att-1',
                mimeType: 'image/png',
                sizeBytes: 68,
                width: 1,
                height: 1,
              ),
            ).toJson(),
            RpcMethods.attachmentRead => const AttachmentReadResult(
              attachment: ImageAttachmentRef(
                fileName: 'shot.png',
                id: 'att-1',
                mimeType: 'image/png',
                sizeBytes: 68,
                width: 1,
                height: 1,
              ),
              dataBase64: 'iVBORw0KGgo=',
              mimeType: 'image/png',
            ).toJson(),
            RpcMethods.pushRegister => const PushRegisterResult(
              apnsEnabled: true,
              environments: <RelayApnsEnvironment>[
                RelayApnsEnvironment.production,
              ],
              registered: true,
            ).toJson(),
            RpcMethods.pushUnregister => const PushUnregisterResult(
              unregistered: true,
            ).toJson(),
            RpcMethods.terminalOpen => const TerminalOpenResult(
              cols: 80,
              cwdLabel: 'pigcode',
              projectId: 'proj-1',
              rows: 24,
              sessionId: 'term-1',
            ).toJson(),
            RpcMethods.terminalWrite => const TerminalWriteResult(
              accepted: true,
            ).toJson(),
            RpcMethods.terminalResize => const TerminalResizeResult(
              cols: 120,
              rows: 40,
            ).toJson(),
            RpcMethods.terminalClose => const TerminalCloseResult(
              closed: true,
            ).toJson(),
            _ => throw StateError('Unexpected method ${req.method}'),
          };
          transport.deliverMessage(RpcSuccess(id: req.id, result: result));
        };

        expect((await client.hostStatus()).hostName, equals('MacBook Pro'));
        expect(
          (await client.relayAcknowledge(
            const RelayAcknowledgeParams(relayRevision: 'rev-1'),
          )).acknowledged,
          isTrue,
        );
        expect(
          (await client.projectList()).projects,
          equals(<ProjectSummary>[project]),
        );
        expect(
          (await client.threadList()).threads,
          equals(<ThreadSummary>[thread]),
        );
        expect(
          (await client.threadDraftOptions()).defaultInstanceId,
          equals('inst-1'),
        );
        expect(
          (await client.threadCreate(
            const ThreadCreateParams(
              commandId: 'cmd-1',
              instanceId: 'inst-1',
              permissionMode: PermissionMode.fullAccess,
              projectId: 'proj-1',
              text: 'Hi',
            ),
          )).runId,
          equals('run-1'),
        );
        expect(
          (await client.threadUpdate(
            const ThreadUpdateParams(threadId: 'thr-1', pinned: true),
          )).thread.pinned,
          isTrue,
        );
        expect(
          (await client.threadSubscribe(
            const ThreadSubscribeParams(threadId: 'thr-1'),
          )).events,
          hasLength(1),
        );
        expect(
          (await client.threadUnsubscribe(
            const ThreadUnsubscribeParams(threadId: 'thr-1'),
          )).unsubscribed,
          isTrue,
        );
        expect(
          (await client.threadEvents(
            const ThreadEventsParams(threadId: 'thr-1'),
          )).latestSeq,
          equals(1),
        );
        expect(
          (await client.runStart(
            const RunStartParams(
              commandId: 'cmd-1',
              text: 'Continue',
              threadId: 'thr-1',
            ),
          )).status,
          equals(RunStatus.running),
        );
        expect(
          (await client.runInterrupt(
            const RunInterruptParams(threadId: 'thr-1'),
          )).interrupted,
          isTrue,
        );
        expect(
          (await client.commandReceipt(
            const CommandReceiptParams(commandId: 'cmd-1'),
          )).receipt?.commandId,
          equals('cmd-1'),
        );
        expect(
          (await client.requestDetails(
            const RequestDetailsParams(requestId: 'req-1'),
          )).request?.id,
          equals('req-1'),
        );
        expect(
          (await client.runRespondApproval(
            const RunRespondApprovalParams(
              decision: ApprovalDecision.allowOnce,
              requestId: 'req-1',
            ),
          )).state,
          equals(RequestActionState.applied),
        );
        expect(
          (await client.runAnswerQuestion(
            const RunAnswerQuestionParams(
              answers: <QuestionAnswer>[
                QuestionAnswer(questionId: 'q1', selected: <String>['yes']),
              ],
              requestId: 'req-1',
            ),
          )).state,
          equals(RequestActionState.applied),
        );
        expect(
          (await client.attachmentUpload(
            const AttachmentUploadParams(
              dataBase64: 'iVBORw0KGgo=',
              fileName: 'shot.png',
              mimeType: 'image/png',
            ),
          )).attachment.id,
          equals('att-1'),
        );
        expect(
          (await client.attachmentRead(
            const AttachmentReadParams(
              attachmentId: 'att-1',
              threadId: 'thr-1',
            ),
          )).dataBase64,
          equals('iVBORw0KGgo='),
        );
        expect(
          (await client.pushRegister(
            PushRegisterParams(
              deviceToken: 'a' * 64,
              environment: RelayApnsEnvironment.production,
            ),
          )).apnsEnabled,
          isTrue,
        );
        expect((await client.pushUnregister()).unregistered, isTrue);
        expect(
          (await client.terminalOpen(
            const TerminalOpenParams(projectId: 'proj-1', cols: 80, rows: 24),
          )).sessionId,
          equals('term-1'),
        );
        expect(
          (await client.terminalWrite(
            const TerminalWriteParams(sessionId: 'term-1', data: 'ls\n'),
          )).accepted,
          isTrue,
        );
        expect(
          (await client.terminalResize(
            const TerminalResizeParams(
              sessionId: 'term-1',
              cols: 120,
              rows: 40,
            ),
          )).cols,
          equals(120),
        );
        expect(
          (await client.terminalClose(
            const TerminalCloseParams(sessionId: 'term-1'),
          )).closed,
          isTrue,
        );

        // Verify all 9 typed HostNotifications + unknown future notification + malformed frame tolerance.
        final receivedEvents = <HostNotification>[];
        final protocolErrors = <Object>[];
        final eventSub = client.events.listen(receivedEvents.add);
        final errSub = client.protocolErrors.listen(protocolErrors.add);
        addTearDown(eventSub.cancel);
        addTearDown(errSub.cancel);

        transport
          ..deliverMessage(
            RpcNotification(
              method: RpcNotifications.projectChanged,
              params: const ProjectChangedParams(project: project).toJson(),
            ),
          )
          ..deliverMessage(
            RpcNotification(
              method: RpcNotifications.threadChanged,
              params: ThreadChangedParams(thread: thread).toJson(),
            ),
          )
          ..deliverMessage(
            RpcNotification(
              method: RpcNotifications.threadEvent,
              params: const ThreadEventParams(event: threadEvent).toJson(),
            ),
          )
          ..deliverMessage(
            RpcNotification(
              method: RpcNotifications.threadDelta,
              params: const ThreadDeltaParams(
                delta: 'abc',
                kind: DeltaKind.reasoning,
                revision: 2,
                runId: 'run-1',
                threadId: 'thr-1',
              ).toJson(),
            ),
          )
          ..deliverMessage(
            RpcNotification(
              method: RpcNotifications.requestPending,
              params: const RequestPendingParams(request: pendingReq).toJson(),
            ),
          )
          ..deliverMessage(
            RpcNotification(
              method: RpcNotifications.requestResolved,
              params: const RequestResolvedParams(
                requestId: 'req-1',
                runId: 'run-1',
                state: RequestActionState.applied,
                threadId: 'thr-1',
              ).toJson(),
            ),
          )
          ..deliverMessage(
            RpcNotification(
              method: RpcNotifications.terminalOutput,
              params: const TerminalOutputNotification(
                data: 'hello 你好\r\n',
                seq: 1,
                sessionId: 'term-1',
              ).toJson(),
            ),
          )
          ..deliverMessage(
            RpcNotification(
              method: RpcNotifications.terminalExit,
              params: const TerminalExitNotification(
                exitCode: 0,
                sessionId: 'term-1',
              ).toJson(),
            ),
          )
          ..deliverMessage(
            RpcNotification(
              method: RpcNotifications.capabilitiesChanged,
              params: const CapabilitiesChangedParams(
                kind: CapabilityChangeKind.agents,
                projectId: 'scope',
              ).toJson(),
            ),
          )
          ..deliverMessage(
            const RpcNotification(
              method: 'future.telemetry',
              params: <String, Object?>{'cpu': 42},
            ),
          )
          ..deliverRawBytes(utf8.encode('not-valid-json'));

        await Future<void>.delayed(const Duration(milliseconds: 10));

        expect(receivedEvents, hasLength(10));
        expect(receivedEvents[0], isA<ProjectChangedNotification>());
        expect(receivedEvents[1], isA<ThreadChangedNotification>());
        expect(receivedEvents[2], isA<ThreadEventNotification>());
        expect(receivedEvents[3], isA<ThreadDeltaNotification>());
        expect(receivedEvents[4], isA<RequestPendingNotification>());
        expect(receivedEvents[5], isA<RequestResolvedNotification>());
        expect(receivedEvents[6], isA<TerminalOutputHostNotification>());
        expect(receivedEvents[7], isA<TerminalExitHostNotification>());
        expect(receivedEvents[8], isA<CapabilitiesChangedNotification>());
        expect(
          (receivedEvents[8] as CapabilitiesChangedNotification)
              .params
              .projectId,
          'scope',
        );
        expect(receivedEvents[9], isA<UnknownHostNotification>());
        expect(protocolErrors, hasLength(1));
      },
    );

    test(
      'cancel, timeout, or disconnect during suspended sendMessage triggers zero unhandled zone errors',
      () async {
        final unhandledErrors = <Object>[];

        await runZonedGuarded(
          () async {
            // Subcase A: cancelToken cancels while sendMessage is still suspended.
            final cancelSendGate = Completer<void>();
            final cancelTransport = FakeRpcTransport()
              ..onRequest = (_) => cancelSendGate.future;
            final cancelClient = PigcodeRpcClient(transport: cancelTransport);
            addTearDown(cancelClient.close);

            final token = RpcCancelToken();
            final cancelFuture = cancelClient.call(
              'op.suspendedCancel',
              cancelToken: token,
            );
            token.cancel('cancelled mid-send');

            await expectLater(
              cancelFuture,
              throwsA(
                isA<RpcClientException>().having(
                  (e) => e.code,
                  'code',
                  RpcClientErrorCode.cancelled,
                ),
              ),
            );
            // Even if the in-flight send later fails, no unhandled error escapes.
            cancelSendGate.completeError(StateError('late send failure'));
            await Future<void>.delayed(const Duration(milliseconds: 10));

            // Subcase B: transport disconnects while sendMessage is still suspended.
            final dropSendGate = Completer<void>();
            final dropTransport = FakeRpcTransport()
              ..onRequest = (_) => dropSendGate.future;
            final dropClient = PigcodeRpcClient(transport: dropTransport);
            addTearDown(dropClient.close);

            final dropFuture = dropClient.call('op.suspendedDrop');
            dropTransport.simulateDisconnect();

            await expectLater(
              dropFuture,
              throwsA(
                isA<RpcClientException>().having(
                  (e) => e.code,
                  'code',
                  RpcClientErrorCode.disconnected,
                ),
              ),
            );
            dropSendGate.complete();
            await Future<void>.delayed(const Duration(milliseconds: 10));

            // Subcase C: timeout expires while sendMessage is still suspended.
            final timeoutSendGate = Completer<void>();
            final timeoutTransport = FakeRpcTransport()
              ..onRequest = (_) => timeoutSendGate.future;
            final timeoutClient = PigcodeRpcClient(transport: timeoutTransport);
            addTearDown(timeoutClient.close);

            final timeoutFuture = timeoutClient.call(
              'op.suspendedTimeout',
              timeout: const Duration(milliseconds: 30),
            );
            await expectLater(
              timeoutFuture,
              throwsA(
                isA<RpcClientException>().having(
                  (e) => e.code,
                  'code',
                  RpcClientErrorCode.timeout,
                ),
              ),
            );
            timeoutSendGate.completeError(StateError('post-timeout send fail'));
            await Future<void>.delayed(const Duration(milliseconds: 10));
          },
          (Object error, StackTrace stackTrace) {
            unhandledErrors.add(error);
          },
        );

        expect(
          unhandledErrors,
          isEmpty,
          reason: 'Unexpected unhandled async errors: $unhandledErrors',
        );
      },
    );
  });
}
