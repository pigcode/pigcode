import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/app_shell.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/core/apns_bridge.dart';
import 'package:pigcode_mobile/core/formatters.dart';
import 'package:pigcode_mobile/features/approval/approval_card.dart';
import 'package:pigcode_mobile/features/bots/bot_channel_page.dart';
import 'package:pigcode_mobile/features/bots/bots_page.dart';
import 'package:pigcode_mobile/features/thread/thread_page.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  group('Bots mobile audit regression coverage', () {
    test(
      'describeError preserves Host forbidden guidance and detects mobile redaction',
      () {
        const guidance = RpcRemoteException(
          method: RpcMethods.runRespondApproval,
          error: RpcError(
            code: ErrorCode.forbidden,
            message: '该审批请求包含已被手机端脱敏的本机路径，请在桌面端核对并批准完整操作',
            retryable: false,
          ),
        );
        expect(
          describeError(guidance),
          equals('该审批请求包含已被手机端脱敏的本机路径，请在桌面端核对并批准完整操作'),
        );

        const blankForbidden = RpcRemoteException(
          method: RpcMethods.runRespondApproval,
          error: RpcError(
            code: ErrorCode.forbidden,
            message: '   ',
            retryable: false,
          ),
        );
        expect(describeError(blankForbidden), equals('手机端无权执行此操作。'));

        expect(containsMobileRedactedContent('cat [host path]'), isTrue);
        expect(containsMobileRedactedContent('token=[REDACTED]'), isTrue);
        expect(containsMobileRedactedContent('echo hello'), isFalse);
      },
    );

    test(
      'BotsState filters expired DM pairings by clock and maps learning threads',
      () {
        final now = DateTime.utc(2026, 12, 7, 10, 0, 0);
        const bot = BotSummary(
          id: 'bot_1',
          hostId: 'host_1',
          slug: 'watch',
          name: '值班助手',
          title: 'CI',
          description: '',
          avatar: BotAvatarConfig(),
          defaultAgentId: 'claude',
          homeThreadId: 'th_home',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 0,
          activeTaskCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: '2026-12-07T09:00:00.000Z',
        );
        final expiredPairing = BotConnectorPairingSummary(
          code: 'EXPI1234',
          botId: bot.id,
          hostId: bot.hostId,
          connectorId: 'conn_1',
          connectorName: '飞书',
          kind: BotConnectorKind.feishu,
          senderId: 'ou_old',
          senderLabel: '旧用户',
          status: BotConnectorPairingStatus.pending,
          createdAt: '2026-12-07T08:00:00.000Z',
          expiresAt: '2026-12-07T09:30:00.000Z',
        );
        final activePairing = BotConnectorPairingSummary(
          code: 'ACTV5678',
          botId: bot.id,
          hostId: bot.hostId,
          connectorId: 'conn_1',
          connectorName: '飞书',
          kind: BotConnectorKind.feishu,
          senderId: 'ou_new',
          senderLabel: '新用户',
          status: BotConnectorPairingStatus.pending,
          createdAt: '2026-12-07T09:50:00.000Z',
          expiresAt: '2026-12-07T10:50:00.000Z',
        );
        final learning = BotLearningProposal(
          id: 'lrn_1',
          botId: bot.id,
          hostId: bot.hostId,
          kind: BotLearningKind.memoryRemove,
          status: BotLearningStatus.pending,
          title: '移除过时规则',
          targetDoc: 'MEMORY.md',
          summary: '清理旧约定',
          proposedText: '',
          oldText: '旧规则',
          factHash: 'hash_1',
          sourceThreadId: 'th_learning_src',
          createdAt: '2026-12-07T09:55:00.000Z',
          updatedAt: '2026-12-07T09:55:00.000Z',
        );

        final state = BotsState(
          hostId: bot.hostId,
          bots: <BotSummary>[bot],
          pairings: <BotConnectorPairingSummary>[expiredPairing, activePairing],
          learningsByBot: <BotId, List<BotLearningProposal>>{
            bot.id: <BotLearningProposal>[learning],
          },
        );

        expect(state.activePendingPairingCount(now), equals(1));
        expect(
          state.activePendingPairings(now).single.code,
          equals('ACTV5678'),
        );
        expect(state.isBotThread('th_learning_src'), isTrue);
        expect(state.findBotByThreadId('th_learning_src')?.id, equals(bot.id));
      },
    );

    testWidgets(
      'InlineApprovalCard hides session grant when disallowed and warns on mobile redaction',
      (tester) async {
        const req = PendingRequestView(
          id: 'req_redact_1',
          threadId: 'th_1',
          runId: 'run_1',
          kind: PendingRequestKind.approval,
          createdAt: '2026-12-07T10:00:00.000Z',
          approval: ApprovalPayload(
            toolName: 'Bash',
            command: 'rm -rf [host path]',
            summary: '清理本机路径 [host path]',
            allowsSessionGrant: false,
          ),
        );

        await tester.pumpWidget(
          MaterialApp(
            theme: PigcodeTheme.light(),
            home: Scaffold(
              body: InlineApprovalCard(
                request: req,
                isSubmitting: false,
                onDecision: (_) {},
              ),
            ),
          ),
        );

        expect(
          find.byKey(
            const ValueKey<String>('approval-allow-session-req_redact_1'),
          ),
          findsNothing,
        );
        expect(
          find.byKey(
            const ValueKey<String>('approval-redacted-notice-req_redact_1'),
          ),
          findsOneWidget,
        );
        expect(
          find.byKey(
            const ValueKey<String>('approval-allow-once-req_redact_1'),
          ),
          findsOneWidget,
        );
      },
    );

    testWidgets(
      'BotChannelPage renders ESTOP banner and surfaces skippedReasons SnackBar on send',
      (tester) async {
        final hostKey = await testHostKeyPair(seedByte: 77);
        final hostId = await hostKey.fingerprintHex();
        final store = InMemorySecureStore();

        final bot = BotSummary(
          id: 'bot_ch_1',
          hostId: hostId,
          slug: 'ops',
          name: '运维助手',
          title: 'Ops',
          description: '',
          avatar: const BotAvatarConfig(),
          defaultAgentId: 'claude',
          homeThreadId: 'th_ops',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 0,
          activeTaskCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: '2026-12-07T09:00:00.000Z',
        );
        final channel = BotChannelSummary(
          id: 'ch_ops',
          hostId: hostId,
          name: '值班群',
          topic: '联调讨论',
          memberBotIds: <BotId>[bot.id],
          createdAt: '2026-12-07T09:00:00.000Z',
          updatedAt: '2026-12-07T09:00:00.000Z',
        );

        final transport = FakeRpcTransport();
        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                BotListResult(
                  bots: <BotSummary>[bot],
                  estop: const BotEstopStatus(engaged: true, reason: '夜间维护'),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            case RpcMethods.botChannelList:
              t.respondSuccess(
                req.id,
                BotChannelListResult(
                  channels: <BotChannelSummary>[channel],
                ).toJson(),
              );
            case RpcMethods.botChannelMessages:
              t.respondSuccess(
                req.id,
                const BotChannelMessagesResult(
                  messages: <BotChannelMessage>[],
                ).toJson(),
              );
            case RpcMethods.botChannelSend:
              t.respondSuccess(
                req.id,
                BotChannelSendResult(
                  message: BotChannelMessage(
                    id: 'msg_1',
                    channelId: channel.id,
                    hostId: hostId,
                    authorKind: BotChannelAuthorKind.user,
                    authorName: '你',
                    text: '@ops 检查一下',
                    handoffDepth: 0,
                    createdAt: '2026-12-07T10:01:00.000Z',
                  ),
                  dispatchedBotIds: const <BotId>[],
                  skippedReasons: const <String>['运维助手: 全局急停已开启'],
                ).toJson(),
              );
            case RpcMethods.botConnectorPairingList:
              t.respondSuccess(
                req.id,
                const BotConnectorPairingListResult(
                  requests: <BotConnectorPairingSummary>[],
                ).toJson(),
              );
            case RpcMethods.botLearningList:
              t.respondSuccess(
                req.id,
                const BotLearningListResult(
                  proposals: <BotLearningProposal>[],
                  forgottenCount: 0,
                ).toJson(),
              );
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
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused',
              );
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(transport: transport),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              secureStoreProvider.overrideWithValue(store),
              connectionDriverFactoryProvider.overrideWithValue(factory),
              clockProvider.overrideWithValue(() => fixedTestNow),
            ],
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: BotChannelPage(hostId: hostId, channelId: channel.id),
            ),
          ),
        );

        final container = ProviderScope.containerOf(
          tester.element(find.byType(BotChannelPage)),
        );
        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '测试主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-ch',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await tester.pumpAndSettle();

        expect(
          find.byKey(const ValueKey<String>('bot-channel-estop-banner')),
          findsOneWidget,
        );
        expect(find.textContaining('夜间维护'), findsOneWidget);

        await tester.enterText(
          find.byKey(const ValueKey<String>('bot-channel-input')),
          '@ops 检查一下',
        );
        await tester.pump();
        await tester.tap(
          find.byKey(const ValueKey<String>('bot-channel-send-button')),
        );
        await tester.pumpAndSettle();

        expect(
          find.byKey(const ValueKey<String>('bot-channel-skipped-snackbar')),
          findsOneWidget,
        );
        expect(
          find.textContaining('部分 Bot 未触发回复：运维助手: 全局急停已开启'),
          findsOneWidget,
        );
      },
    );

    test(
      'isPairingExpired fails closed on empty or malformed expiresAt and seedHostSnapshot preserves loaded data',
      () {
        const emptyExpiry = BotConnectorPairingSummary(
          code: 'ABCD2345',
          connectorId: 'conn_1',
          botId: 'bot_1',
          hostId: 'host_1',
          kind: BotConnectorKind.telegram,
          connectorName: 'TG',
          senderId: 'u_1',
          senderLabel: 'Alice',
          status: BotConnectorPairingStatus.pending,
          expiresAt: '',
          createdAt: '2026-12-07T09:00:00.000Z',
        );
        const invalidExpiry = BotConnectorPairingSummary(
          code: 'EFGH6789',
          connectorId: 'conn_1',
          botId: 'bot_1',
          hostId: 'host_1',
          kind: BotConnectorKind.telegram,
          connectorName: 'TG',
          senderId: 'u_2',
          senderLabel: 'Bob',
          status: BotConnectorPairingStatus.pending,
          expiresAt: 'not-a-timestamp',
          createdAt: '2026-12-07T09:00:00.000Z',
        );
        expect(BotsState.isPairingExpired(emptyExpiry, fixedTestNow), isTrue);
        expect(BotsState.isPairingExpired(invalidExpiry, fixedTestNow), isTrue);

        final container = ProviderContainer(
          overrides: <Override>[
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        const routineResult = BotRoutineListResult(
          routines: <BotRoutineSummary>[],
          recentRuns: <BotRoutineRunSummary>[],
        );
        const msg = BotChannelMessage(
          id: 'cmsg_keep',
          channelId: 'ch_keep',
          hostId: 'host_a',
          authorKind: BotChannelAuthorKind.user,
          authorName: '你',
          text: '历史消息',
          handoffDepth: 0,
          createdAt: '2026-12-07T09:00:00.000Z',
        );
        final notifier = container.read(botsProvider.notifier);
        notifier.seedHostSnapshot(
          'host_a',
          const BotsState(
            hostId: 'host_a',
            hasLoadedItems: true,
            routinesByBot: <BotId, BotRoutineListResult>{
              'bot_1': routineResult,
            },
            channelMessagesById: <BotChannelId, List<BotChannelMessage>>{
              'ch_keep': <BotChannelMessage>[msg],
            },
          ),
        );
        // An unloaded snapshot must not overwrite an already-loaded cache entry.
        notifier.seedHostSnapshot(
          'host_a',
          const BotsState(hostId: 'host_a', hasLoadedItems: false),
        );
        expect(
          container.read(botsProvider).cachedByHost['host_a']?.hasLoadedItems,
          isTrue,
        );
        // A loaded snapshot with empty routine/message maps must preserve cached routines & messages.
        notifier.seedHostSnapshot(
          'host_a',
          const BotsState(hostId: 'host_a', hasLoadedItems: true),
        );
        final cached = container.read(botsProvider).cachedByHost['host_a']!;
        expect(cached.routinesByBot['bot_1'], isNotNull);
        expect(cached.channelMessagesById['ch_keep']?.length, equals(1));
      },
    );

    testWidgets(
      'InlineApprovalCard long MCP tool name renders cleanly at 360px and 1.3x text scale without overflow',
      (tester) async {
        tester.view.physicalSize = const Size(360, 720);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

        const req = PendingRequestView(
          id: 'req_long_mcp_tool',
          threadId: 'th_bot_1',
          runId: 'run_1',
          kind: PendingRequestKind.approval,
          createdAt: '2026-12-07T10:00:00.000Z',
          approval: ApprovalPayload(
            toolName:
                'mcp__github_enterprise_organization_server__create_pull_request_review_comment',
            summary: '提交代码评审意见',
            riskLevel: 'high',
            allowsSessionGrant: false,
          ),
        );

        await tester.pumpWidget(
          ProviderScope(
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: MediaQuery(
                data: const MediaQueryData(
                  size: Size(360, 720),
                  textScaler: TextScaler.linear(1.3),
                ),
                child: Scaffold(
                  body: Padding(
                    padding: const EdgeInsets.all(12),
                    child: InlineApprovalCard(
                      request: req,
                      isSubmitting: false,
                      onDecision: (_) {},
                    ),
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(
          find.byKey(const ValueKey<String>('approval-card-req_long_mcp_tool')),
          findsOneWidget,
        );
      },
    );

    test(
      'ApprovalNotifier concurrent hydratePendingForThreads merges sibling calls without cancellation',
      () async {
        final hostKey = await testHostKeyPair(seedByte: 88);
        final hostId = await hostKey.fingerprintHex();
        final store = InMemorySecureStore();
        final transport = FakeRpcTransport();

        const req1 = PendingRequestView(
          id: 'req_sidebar_1',
          threadId: 'th_user_1',
          runId: 'run_u1',
          kind: PendingRequestKind.approval,
          createdAt: '2026-12-07T10:00:00.000Z',
          approval: ApprovalPayload(
            toolName: 'bash',
            command: 'echo hi',
            allowsSessionGrant: false,
          ),
        );
        const req2 = PendingRequestView(
          id: 'req_bot_1',
          threadId: 'th_bot_1',
          runId: 'run_b1',
          kind: PendingRequestKind.approval,
          createdAt: '2026-12-07T10:00:01.000Z',
          approval: ApprovalPayload(
            toolName: 'mcp__gh__comment',
            allowsSessionGrant: false,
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
                  activeRuns: 2,
                  pendingRequests: 2,
                ).toJson(),
              );
            case RpcMethods.threadEvents:
              final tid =
                  (req.params as Map<String, Object?>)['threadId'] as String;
              final ev = tid == 'th_user_1'
                  ? ThreadEvent(
                      seq: 1,
                      threadId: tid,
                      runId: 'run_u1',
                      createdAt: req1.createdAt,
                      payload: ThreadEventPayloadApprovalRequested(
                        requestId: req1.id,
                        approval: req1.approval!,
                      ),
                    )
                  : ThreadEvent(
                      seq: 1,
                      threadId: tid,
                      runId: 'run_b1',
                      createdAt: req2.createdAt,
                      payload: ThreadEventPayloadApprovalRequested(
                        requestId: req2.id,
                        approval: req2.approval!,
                      ),
                    );
              t.respondSuccess(
                req.id,
                ThreadEventsResult(
                  events: <ThreadEvent>[ev],
                  latestSeq: 1,
                  hasMore: false,
                ).toJson(),
              );
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused',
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
              relayToken: 'tok-ap',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        final notifier = container.read(approvalProvider.notifier);
        await Future.wait(<Future<void>>[
          notifier.hydratePendingForThreads(const <ThreadId>['th_user_1']),
          notifier.hydratePendingForThreads(const <ThreadId>['th_bot_1']),
        ]);

        final ids = container
            .read(approvalProvider)
            .allPending
            .map((r) => r.id)
            .toSet();
        expect(ids, containsAll(<String>['req_sidebar_1', 'req_bot_1']));
      },
    );

    test(
      'M1: subdomain live push during initial refresh schedules bounded follow-up and recovers untouched siblings',
      () async {
        final store = InMemorySecureStore();
        final transport = FakeRpcTransport();
        final hostKey = await testHostKeyPair(seedByte: 91);
        final hostId = await hostKey.fingerprintHex();
        final now = DateTime.utc(2026, 12, 7, 10, 0, 0);

        final pairingSibling = BotConnectorPairingSummary(
          code: 'SIBL1111',
          botId: 'bot_1',
          hostId: hostId,
          connectorId: 'conn_1',
          connectorName: '飞书',
          kind: BotConnectorKind.feishu,
          senderId: 'ou_sibl',
          senderLabel: '同事A',
          status: BotConnectorPairingStatus.pending,
          createdAt: '2026-12-07T09:50:00.000Z',
          expiresAt: '2026-12-07T10:50:00.000Z',
        );
        final pairingLive = BotConnectorPairingSummary(
          code: 'LIVE2222',
          botId: 'bot_1',
          hostId: hostId,
          connectorId: 'conn_1',
          connectorName: '飞书',
          kind: BotConnectorKind.feishu,
          senderId: 'ou_live',
          senderLabel: '同事B',
          status: BotConnectorPairingStatus.pending,
          createdAt: '2026-12-07T09:59:00.000Z',
          expiresAt: '2026-12-07T10:59:00.000Z',
        );

        var pairingCalls = 0;
        final firstPairingGate = Completer<void>();
        final secondPairingDone = Completer<void>();

        transport.onRequest = (req, t) async {
          switch (req.method) {
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                BotListResult(
                  bots: <BotSummary>[
                    BotSummary(
                      id: 'bot_1',
                      hostId: hostId,
                      slug: 'bot-1',
                      name: '测试 Bot',
                      title: '飞书值班助手',
                      description: '',
                      avatar: const BotAvatarConfig(),
                      defaultAgentId: 'claude',
                      homeThreadId: 'th_bot_1',
                      permissionLevel: BotPermissionLevel.workspace,
                      paused: false,
                      needsYouCount: 0,
                      activeTaskCount: 0,
                      mainUnread: false,
                      sideUnreadDot: false,
                      updatedAt: '2026-12-07T10:00:00.000Z',
                    ),
                  ],
                  estop: const BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botLearningList:
              t.respondSuccess(
                req.id,
                const BotLearningListResult(
                  proposals: <BotLearningProposal>[],
                  forgottenCount: 0,
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            case RpcMethods.botConnectorPairingList:
              pairingCalls += 1;
              if (pairingCalls == 1) {
                await firstPairingGate.future;
                // First snapshot predates the live push (only has sibling).
                t.respondSuccess(
                  req.id,
                  BotConnectorPairingListResult(
                    requests: <BotConnectorPairingSummary>[pairingSibling],
                  ).toJson(),
                );
              } else {
                // Follow-up snapshot includes BOTH untouched sibling AND live event.
                t.respondSuccess(
                  req.id,
                  BotConnectorPairingListResult(
                    requests: <BotConnectorPairingSummary>[
                      pairingSibling,
                      pairingLive,
                    ],
                  ).toJson(),
                );
                if (!secondPairingDone.isCompleted) {
                  secondPairingDone.complete();
                }
              }
            case RpcMethods.botChannelList:
              t.respondSuccess(
                req.id,
                const BotChannelListResult(
                  channels: <BotChannelSummary>[],
                ).toJson(),
              );
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused',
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
            clockProvider.overrideWithValue(() => now),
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
              relayToken: 'tok-m1',
            );
        // Listen so BotsNotifier stays alive and connects.
        container.listen<BotsState>(botsProvider, (_, _) {});
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        // Wait for initial pairing list request to be in-flight.
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(pairingCalls, equals(1));

        // Deliver live pairing notification while initial snapshot is still in flight.
        transport.deliverNotification(
          RpcNotifications.botConnectorPairingChanged,
          BotConnectorPairingChangedParams(request: pairingLive).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(
          container.read(botsProvider).pairings.map((p) => p.code),
          contains('LIVE2222'),
        );

        // Release initial stale snapshot -> triggers bounded follow-up re-fetch!
        firstPairingGate.complete();
        await secondPairingDone.future.timeout(const Duration(seconds: 2));
        await Future<void>.delayed(const Duration(milliseconds: 20));

        expect(pairingCalls, equals(2));
        expect(
          container.read(botsProvider).pairings.map((p) => p.code).toSet(),
          equals(<String>{'SIBL1111', 'LIVE2222'}),
        );
      },
    );

    test(
      'M2: ApprovalNotifier re-hydrates after zero-pending pass or transient RPC failure',
      () async {
        final store = InMemorySecureStore();
        final transport = FakeRpcTransport();
        final hostKey = await testHostKeyPair(seedByte: 92);
        final hostId = await hostKey.fingerprintHex();
        var phase = 0;

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              phase += 1;
              if (phase == 1) {
                // Pass 1: transient failure
                t.respondFailure(
                  req.id,
                  code: ErrorCode.internalError,
                  message: 'temporary hiccup',
                );
              } else if (phase == 2) {
                // Pass 2: zero pending requests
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
              } else {
                // Pass 3: pending approval now present!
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
              }
            case RpcMethods.threadEvents:
              t.respondSuccess(
                req.id,
                const ThreadEventsResult(
                  events: <ThreadEvent>[
                    ThreadEvent(
                      seq: 5,
                      threadId: 'th_m2',
                      runId: 'run_m2',
                      createdAt: '2026-12-07T10:00:00.000Z',
                      payload: ThreadEventPayloadApprovalRequested(
                        requestId: 'req_m2_recovered',
                        approval: ApprovalPayload(
                          toolName: 'bash',
                          command: 'ls',
                          allowsSessionGrant: false,
                        ),
                      ),
                    ),
                  ],
                  latestSeq: 5,
                  hasMore: false,
                ).toJson(),
              );
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused',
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
              relayToken: 'tok-m2',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        // Reset phase after initial connectToHost handshake's own host.status call.
        phase = 0;

        final notifier = container.read(approvalProvider.notifier);
        await notifier.hydratePendingForThreads(const <ThreadId>['th_m2']);
        expect(container.read(approvalProvider).allPending, isEmpty);

        await notifier.hydratePendingForThreads(const <ThreadId>['th_m2']);
        expect(container.read(approvalProvider).allPending, isEmpty);

        // Pass 3 MUST NOT be permanently skipped by earlier zero/error passes.
        await notifier.hydratePendingForThreads(const <ThreadId>['th_m2']);
        expect(
          container.read(approvalProvider).allPending.map((r) => r.id),
          equals(<String>['req_m2_recovered']),
        );
      },
    );

    test(
      'M3 & M6: revoking host clears in-flight refresh/cache and seedHostSnapshot merges per-key',
      () async {
        final store = InMemorySecureStore();
        final transport = FakeRpcTransport();
        final hostKey = await testHostKeyPair(seedByte: 93);
        final hostId = await hostKey.fingerprintHex();
        final slowListGate = Completer<void>();

        transport.onRequest = (req, t) async {
          switch (req.method) {
            case RpcMethods.botList:
              await slowListGate.future;
              t.respondSuccess(
                req.id,
                BotListResult(
                  bots: <BotSummary>[
                    BotSummary(
                      id: 'bot_late',
                      hostId: hostId,
                      slug: 'late',
                      name: '延迟Bot',
                      title: '',
                      description: '',
                      avatar: const BotAvatarConfig(),
                      defaultAgentId: 'claude',
                      permissionLevel: BotPermissionLevel.workspace,
                      paused: false,
                      needsYouCount: 0,
                      activeTaskCount: 0,
                      mainUnread: false,
                      sideUnreadDot: false,
                      updatedAt: '2026-12-07T10:00:00.000Z',
                    ),
                  ],
                  estop: const BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              await slowListGate.future;
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused',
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
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '撤销主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-m3',
            );
        container.listen<BotsState>(botsProvider, (_, _) {});
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 20));

        // Revoke active host while bot.list is still in flight.
        await container
            .read(hostProfilesProvider.notifier)
            .markHostRevoked(hostId);
        slowListGate.complete();
        await Future<void>.delayed(const Duration(milliseconds: 30));

        final afterRevoke = container.read(botsProvider);
        expect(afterRevoke.bots, isEmpty);
        expect(afterRevoke.cachedByHost.containsKey(hostId), isFalse);

        // M6: seedHostSnapshot merges routinesByBot and channelMessagesById per-key.
        const msgA = BotChannelMessage(
          id: 'm_a',
          channelId: 'ch_a',
          hostId: 'host_merge',
          authorKind: BotChannelAuthorKind.user,
          authorName: '你',
          text: 'hello a',
          createdAt: '2026-12-07T10:00:00.000Z',
        );
        const msgB = BotChannelMessage(
          id: 'm_b',
          channelId: 'ch_b',
          hostId: 'host_merge',
          authorKind: BotChannelAuthorKind.user,
          authorName: '你',
          text: 'hello b',
          createdAt: '2026-12-07T10:01:00.000Z',
        );
        final notifier = container.read(botsProvider.notifier);
        notifier.seedHostSnapshot(
          'host_merge',
          const BotsState(
            hostId: 'host_merge',
            hasLoadedItems: true,
            channelMessagesById: <BotChannelId, List<BotChannelMessage>>{
              'ch_a': <BotChannelMessage>[msgA],
            },
          ),
        );
        notifier.seedHostSnapshot(
          'host_merge',
          const BotsState(
            hostId: 'host_merge',
            hasLoadedItems: true,
            channelMessagesById: <BotChannelId, List<BotChannelMessage>>{
              'ch_b': <BotChannelMessage>[msgB],
            },
          ),
        );
        final mergedSnap = container
            .read(botsProvider)
            .cachedByHost['host_merge']!;
        expect(
          mergedSnap.channelMessagesById.keys.toSet(),
          equals(<BotChannelId>{'ch_a', 'ch_b'}),
        );
      },
    );

    test(
      'M4: BotChannelPage mention matching aligns with Host boundaries, masking, and overlapping slugs/names',
      () {
        // Whitespace and CJK punctuation boundaries (matching Host `channels.rs`)
        expect(
          BotChannelPage.containsMentionToken('请，@ops，处理', '@ops'),
          isTrue,
        );
        expect(
          BotChannelPage.removeMentionToken('请，@ops，处理', '@ops'),
          equals('请，，处理'),
        );
        expect(
          BotChannelPage.containsMentionToken('请 @ops 处理', '@ops'),
          isTrue,
        );
        expect(
          BotChannelPage.removeMentionToken('请 @ops 处理', '@ops'),
          equals('请 处理'),
        );
        expect(
          BotChannelPage.removeMentionToken('@ops，处理', '@ops'),
          equals('，处理'),
        );

        // Non-boundary CJK adjacency without space/punctuation does NOT trigger Host dispatch
        expect(BotChannelPage.containsMentionToken('请@ops处理', '@ops'), isFalse);

        // Overlapping ASCII slugs (`@ops` MUST NOT match or strip `@ops-2`)
        expect(
          BotChannelPage.containsMentionToken('@ops-2 请看下', '@ops'),
          isFalse,
        );
        expect(
          BotChannelPage.removeMentionToken('@ops-2 请看下', '@ops'),
          equals('@ops-2 请看下'),
        );
        expect(
          BotChannelPage.removeMentionToken('@ops @ops-2 请看', '@ops'),
          equals('@ops-2 请看'),
        );

        // Email addresses must not false-match
        expect(
          BotChannelPage.containsMentionToken('联系 user@ops.com', '@ops'),
          isFalse,
        );

        // Overlapping CJK member names (`@运维` vs `@运维助手`)
        const members = <String>['@运维', '@运维助手'];
        expect(
          BotChannelPage.containsMentionToken(
            '@运维助手 帮我查日志',
            '@运维',
            longerTokens: members,
          ),
          isFalse,
        );
        expect(
          BotChannelPage.containsMentionToken(
            '请 @运维 处理一下',
            '@运维',
            longerTokens: members,
          ),
          isTrue,
        );
        expect(
          BotChannelPage.removeMentionToken(
            '请 @运维 处理一下',
            '@运维',
            longerTokens: members,
          ),
          equals('请 处理一下'),
        );
      },
    );

    testWidgets(
      'M5: InlineApprovalCard header does not truncate short bash title or overflow long MCP name at 360px @ 1.3x',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(360, 720);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        const shortReq = PendingRequestView(
          id: 'req_short_bash',
          threadId: 'th_1',
          runId: 'run_1',
          kind: PendingRequestKind.approval,
          createdAt: '2026-12-07T10:00:00.000Z',
          approval: ApprovalPayload(
            toolName: 'bash',
            command: 'git status',
            riskLevel: 'high',
            allowsSessionGrant: false,
          ),
        );
        const longReq = PendingRequestView(
          id: 'req_long_mcp',
          threadId: 'th_1',
          runId: 'run_1',
          kind: PendingRequestKind.approval,
          createdAt: '2026-12-07T10:00:00.000Z',
          approval: ApprovalPayload(
            toolName: 'mcp__very_long_server_name__execute_production_deploy',
            command: 'deploy --prod',
            riskLevel: 'high',
            allowsSessionGrant: false,
          ),
        );

        await tester.pumpWidget(
          ProviderScope(
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: MediaQuery(
                data: const MediaQueryData(
                  size: Size(360, 720),
                  textScaler: TextScaler.linear(1.3),
                ),
                child: Scaffold(
                  body: Padding(
                    padding: const EdgeInsets.all(12),
                    child: Column(
                      children: <Widget>[
                        InlineApprovalCard(
                          request: shortReq,
                          isSubmitting: false,
                          onDecision: (_) {},
                        ),
                        const SizedBox(height: 12),
                        InlineApprovalCard(
                          request: longReq,
                          isSubmitting: false,
                          onDecision: (_) {},
                        ),
                      ],
                    ),
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        final shortTitleFinder = find.text('运行这条命令？').first;
        final titleSize = tester.getSize(shortTitleFinder);
        // At 14 * 1.3 = 18.2px font size, 7 CJK chars need ~128px; verify
        // title receives generous width (> 135px) instead of 50/50 squeezing.
        expect(titleSize.width, greaterThan(135));
      },
    );

    test(
      'SidebarState.groupedThreadsExcluding and unreadThreadCountExcluding filter Bot threads cleanly',
      () {
        const proj = ProjectSummary(
          id: 'p_1',
          name: '主仓库',
          createdAt: '2026-12-07T00:00:00.000Z',
        );
        const userThread = ThreadSummary(
          id: 'th_user',
          projectId: 'p_1',
          hostId: 'host_1',
          title: '普通会话',
          status: ThreadStatus.idle,
          defaultAgentId: 'claude',
          permissionMode: PermissionMode.approvalRequired,
          planMode: false,
          pinned: false,
          archived: false,
          updatedAt: '2026-12-07T10:00:00.000Z',
          unread: true,
          latestSeq: 5,
          readSeq: 2,
        );
        const botThread = ThreadSummary(
          id: 'th_bot_home',
          projectId: 'p_1',
          hostId: 'host_1',
          title: 'Bot 主对话',
          status: ThreadStatus.idle,
          defaultAgentId: 'claude',
          permissionMode: PermissionMode.approvalRequired,
          planMode: false,
          pinned: false,
          archived: false,
          updatedAt: '2026-12-07T10:01:00.000Z',
          unread: true,
          latestSeq: 9,
          readSeq: 1,
        );
        const sidebar = SidebarState(
          hostId: 'host_1',
          projects: <ProjectSummary>[proj],
          threads: <ThreadSummary>[userThread, botThread],
        );

        bool isBot(ThreadId id) => id == 'th_bot_home';
        final groups = sidebar.groupedThreadsExcluding(isBot);
        expect(groups, hasLength(1));
        expect(
          groups.single.threads.map((t) => t.id),
          equals(<ThreadId>['th_user']),
        );
        expect(sidebar.totalUnreadThreads, equals(2));
        expect(sidebar.unreadThreadCountExcluding(isBot), equals(1));
      },
    );

    test(
      'Round 3: BotChannelPage mention matching is case-insensitive and rejects scoped @ops/pkg',
      () {
        expect(
          BotChannelPage.containsMentionToken('@OPS 请查看构建', '@ops'),
          isTrue,
        );
        expect(
          BotChannelPage.removeMentionToken('@OPS 请查看构建', '@ops'),
          equals('请查看构建'),
        );
        expect(
          BotChannelPage.containsMentionToken('安装 @ops/pkg 依赖', '@ops'),
          isFalse,
        );
        expect(
          BotChannelPage.removeMentionToken('安装 @ops/pkg 依赖', '@ops'),
          equals('安装 @ops/pkg 依赖'),
        );
      },
    );

    test(
      'Round 3: seedHostSnapshot prunes routines/messages for deleted bots and channels',
      () {
        final container = ProviderContainer();
        addTearDown(container.dispose);

        const botKeep = BotSummary(
          id: 'bot_keep',
          hostId: 'host_prune',
          slug: 'keep',
          name: '保留Bot',
          title: '',
          description: '',
          avatar: BotAvatarConfig(),
          defaultAgentId: 'claude',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 0,
          activeTaskCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: '2026-12-07T10:00:00.000Z',
        );
        const botGone = BotSummary(
          id: 'bot_gone',
          hostId: 'host_prune',
          slug: 'gone',
          name: '已删Bot',
          title: '',
          description: '',
          avatar: BotAvatarConfig(),
          defaultAgentId: 'claude',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 0,
          activeTaskCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: '2026-12-07T10:00:00.000Z',
        );
        const chKeep = BotChannelSummary(
          id: 'ch_keep',
          hostId: 'host_prune',
          name: '保留频道',
          memberBotIds: <BotId>['bot_keep'],
          createdAt: '2026-12-07T10:00:00.000Z',
          updatedAt: '2026-12-07T10:00:00.000Z',
        );
        const chGone = BotChannelSummary(
          id: 'ch_gone',
          hostId: 'host_prune',
          name: '已删频道',
          memberBotIds: <BotId>['bot_gone'],
          createdAt: '2026-12-07T10:00:00.000Z',
          updatedAt: '2026-12-07T10:00:00.000Z',
        );
        const routineList = BotRoutineListResult(
          routines: <BotRoutineSummary>[],
          recentRuns: <BotRoutineRunSummary>[],
        );
        const goneMsg = BotChannelMessage(
          id: 'm_gone',
          channelId: 'ch_gone',
          hostId: 'host_prune',
          authorKind: BotChannelAuthorKind.user,
          authorName: '你',
          text: 'bye',
          createdAt: '2026-12-07T10:00:00.000Z',
        );

        final notifier = container.read(botsProvider.notifier);
        notifier.seedHostSnapshot(
          'host_prune',
          const BotsState(
            hostId: 'host_prune',
            hasLoadedItems: true,
            hasLoadedChannels: true,
            bots: <BotSummary>[botKeep, botGone],
            channels: <BotChannelSummary>[chKeep, chGone],
            routinesByBot: <BotId, BotRoutineListResult>{
              'bot_keep': routineList,
              'bot_gone': routineList,
            },
            channelMessagesById: <BotChannelId, List<BotChannelMessage>>{
              'ch_gone': <BotChannelMessage>[goneMsg],
            },
          ),
        );

        // Next snapshot drops bot_gone and ch_gone.
        notifier.seedHostSnapshot(
          'host_prune',
          const BotsState(
            hostId: 'host_prune',
            hasLoadedItems: true,
            hasLoadedChannels: true,
            bots: <BotSummary>[botKeep],
            channels: <BotChannelSummary>[chKeep],
          ),
        );
        final pruned = container.read(botsProvider).cachedByHost['host_prune']!;
        expect(pruned.routinesByBot.keys, equals(<BotId>['bot_keep']));
        expect(pruned.channelMessagesById.containsKey('ch_gone'), isFalse);

        // Dropping the last remaining Bot clears remaining routinesByBot too.
        notifier.seedHostSnapshot(
          'host_prune',
          const BotsState(
            hostId: 'host_prune',
            hasLoadedItems: true,
            bots: <BotSummary>[],
          ),
        );
        final emptied = container
            .read(botsProvider)
            .cachedByHost['host_prune']!;
        expect(emptied.routinesByBot, isEmpty);

        // Round 4: dropping the LAST remaining channel with `hasLoadedChannels: true`
        // MUST also prune cached `channelMessagesById` for that deleted channel!
        notifier.seedHostSnapshot(
          'host_prune',
          const BotsState(
            hostId: 'host_prune',
            hasLoadedItems: true,
            hasLoadedChannels: true,
            channels: <BotChannelSummary>[chKeep],
            channelMessagesById: <BotChannelId, List<BotChannelMessage>>{
              'ch_keep': <BotChannelMessage>[
                BotChannelMessage(
                  id: 'm_keep',
                  channelId: 'ch_keep',
                  hostId: 'host_prune',
                  authorKind: BotChannelAuthorKind.user,
                  authorName: '你',
                  text: 'last channel msg',
                  createdAt: '2026-12-07T10:00:00.000Z',
                ),
              ],
            },
          ),
        );
        notifier.seedHostSnapshot(
          'host_prune',
          const BotsState(
            hostId: 'host_prune',
            hasLoadedItems: true,
            hasLoadedChannels: true,
            channels: <BotChannelSummary>[],
          ),
        );
        final emptiedChannels = container
            .read(botsProvider)
            .cachedByHost['host_prune']!;
        expect(emptiedChannels.channelMessagesById, isEmpty);
      },
    );

    test(
      'Round 4: BotChannelPage mention matching ignores code/quotes and avoids false longerToken shadowing',
      () {
        // Inline code, fenced code blocks, and Markdown blockquotes must not count as mentions.
        expect(
          BotChannelPage.containsMentionToken('示例 `@ops` 命令', '@ops'),
          isFalse,
        );
        expect(
          BotChannelPage.containsMentionToken('```\n@ops run\n```', '@ops'),
          isFalse,
        );
        expect(
          BotChannelPage.containsMentionToken('> @ops 历史引用', '@ops'),
          isFalse,
        );

        // A longer token `@bot v2` MUST NOT shadow `@bot` in `@bot v20` because `@bot v2` does
        // not end on a boundary before `0`.
        expect(
          BotChannelPage.containsMentionToken(
            '@bot v20 帮我检查',
            '@bot',
            longerTokens: const <String>['@bot', '@bot v2'],
          ),
          isTrue,
        );
      },
    );

    testWidgets(
      'Round 4: BotChannelPage renders handoff badge only when handoffDepth >= 2 as 接力 #(depth - 1)',
      (WidgetTester tester) async {
        final hostKey = await testHostKeyPair(seedByte: 91);
        final hostId = await hostKey.fingerprintHex();
        final store = InMemorySecureStore();

        final botA = BotSummary(
          id: 'bot_a',
          hostId: hostId,
          slug: 'alpha',
          name: 'Alpha',
          title: '',
          description: '',
          avatar: const BotAvatarConfig(),
          defaultAgentId: 'claude',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 0,
          activeTaskCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: '2026-12-07T10:00:00.000Z',
        );
        final ch = BotChannelSummary(
          id: 'ch_ho',
          hostId: hostId,
          name: '接力测试频道',
          memberBotIds: const <BotId>['bot_a'],
          createdAt: '2026-12-07T10:00:00.000Z',
          updatedAt: '2026-12-07T10:00:00.000Z',
        );
        final msgDirect = BotChannelMessage(
          id: 'm_direct',
          channelId: 'ch_ho',
          hostId: hostId,
          authorKind: BotChannelAuthorKind.bot,
          authorBotId: 'bot_a',
          authorName: 'Alpha',
          text: '首次直接回复',
          handoffDepth: 1,
          createdAt: '2026-12-07T10:01:00.000Z',
        );
        final msgHandoff = BotChannelMessage(
          id: 'm_handoff',
          channelId: 'ch_ho',
          hostId: hostId,
          authorKind: BotChannelAuthorKind.bot,
          authorBotId: 'bot_a',
          authorName: 'Alpha',
          text: '一次接力回复',
          handoffDepth: 2,
          createdAt: '2026-12-07T10:02:00.000Z',
        );

        final transport = FakeRpcTransport();
        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                BotListResult(
                  bots: <BotSummary>[botA],
                  estop: const BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            case RpcMethods.botChannelList:
              t.respondSuccess(
                req.id,
                BotChannelListResult(
                  channels: <BotChannelSummary>[ch],
                ).toJson(),
              );
            case RpcMethods.botChannelMessages:
              t.respondSuccess(
                req.id,
                BotChannelMessagesResult(
                  messages: <BotChannelMessage>[msgDirect, msgHandoff],
                ).toJson(),
              );
            case RpcMethods.botConnectorPairingList:
              t.respondSuccess(
                req.id,
                const BotConnectorPairingListResult(
                  requests: <BotConnectorPairingSummary>[],
                ).toJson(),
              );
            case RpcMethods.botLearningList:
              t.respondSuccess(
                req.id,
                const BotLearningListResult(
                  proposals: <BotLearningProposal>[],
                  forgottenCount: 0,
                ).toJson(),
              );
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
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused',
              );
          }
        };
        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(transport: transport),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              secureStoreProvider.overrideWithValue(store),
              connectionDriverFactoryProvider.overrideWithValue(factory),
              clockProvider.overrideWithValue(() => fixedTestNow),
            ],
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: BotChannelPage(hostId: hostId, channelId: ch.id),
            ),
          ),
        );

        final container = ProviderScope.containerOf(
          tester.element(find.byType(BotChannelPage)),
        );
        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '测试主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-ho',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await container.read(botsProvider.notifier).loadChannelMessages(ch.id);
        await tester.pumpAndSettle();

        expect(find.text('首次直接回复'), findsOneWidget);
        expect(find.text('一次接力回复'), findsOneWidget);
        expect(find.text('接力 #1'), findsOneWidget);
        expect(find.text('接力 #2'), findsNothing);
      },
    );

    test(
      'Round 5: removeMentionToken preserves code-block indentation, channel sort uses lastMessageAt, and redaction detects URL masks',
      () {
        // M4: Removing a mention must NEVER collapse multi-space indentation inside code blocks.
        const source =
            '@ops 请排查\n```dart\nvoid main() {\n    final x = 1;\n}\n```';
        final removed = BotChannelPage.removeMentionToken(source, '@ops');
        expect(
          removed,
          '请排查\n```dart\nvoid main() {\n    final x = 1;\n}\n```',
        );
        expect(BotChannelPage.removeMentionToken('请查看 @ops', '@ops'), '请查看');

        // M6: Channel sorting matches Host SQL `COALESCE(lastMessageAt, updatedAt) DESC, name ASC`.
        const chOlder = BotChannelSummary(
          id: 'ch_1',
          hostId: 'h1',
          name: 'Beta',
          memberBotIds: <BotId>['b1'],
          messageCount: 1,
          lastMessageAt: '2026-12-08T01:00:00.000Z',
          createdAt: '2026-12-08T00:00:00.000Z',
          updatedAt: '2026-12-08T05:00:00.000Z',
        );
        const chNewerMsg = BotChannelSummary(
          id: 'ch_2',
          hostId: 'h1',
          name: 'Alpha',
          memberBotIds: <BotId>['b1'],
          messageCount: 2,
          lastMessageAt: '2026-12-08T03:00:00.000Z',
          createdAt: '2026-12-08T00:00:00.000Z',
          updatedAt: '2026-12-08T03:00:00.000Z',
        );
        final list = <BotChannelSummary>[chOlder, chNewerMsg]
          ..sort(BotsNotifier.compareChannels);
        expect(list.first.id, 'ch_2');

        // M6: URL-mask markers trigger mobile redaction detection.
        expect(containsMobileRedactedContent('已配置自定义 URL'), isTrue);
        expect(
          containsMobileRedactedContent('目标地址 https://hooks.slack.com/…'),
          isTrue,
        );
      },
    );

    testWidgets(
      'Round 5: ApprovalNotifier preserves live request.pending when in-flight host.status returns 0 and seedHostSnapshot preserves channels',
      (WidgetTester tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 95);
        final hostId = await hostKey.fingerprintHex();
        final statusCompleter = Completer<void>();

        final transport = FakeRpcTransport();
        transport.onRequest = (RpcRequest req, FakeRpcTransport t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              unawaited(() async {
                await statusCompleter.future;
                t.respondSuccess(
                  req.id,
                  HostStatusResult(
                    hostId: hostId,
                    hostName: 'R5 主机',
                    protocolVersion: 1,
                    runtime: 'pigcode-host',
                    activeRuns: 0,
                    pendingRequests: 0,
                  ).toJson(),
                );
              }());
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused',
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
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: 'R5 主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-r5',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        // M1: Start hydration (`host.status` is in flight), deliver a live
        // `request.pending` while it is in flight, then complete `host.status`
        // with `pendingRequests: 0` — the live approval MUST survive!
        final hydrateFuture = container
            .read(approvalProvider.notifier)
            .hydratePendingForThreads(const <ThreadId>['th_r5']);
        await tester.pump();

        transport.deliverNotification(
          RpcNotifications.requestPending,
          const RequestPendingParams(
            request: PendingRequestView(
              id: 'req_r5_live',
              threadId: 'th_r5',
              runId: 'run_r5',
              kind: PendingRequestKind.approval,
              createdAt: '2026-12-08T01:00:00.000Z',
              approval: ApprovalPayload(
                toolName: 'Bash',
                summary: 'live approval',
              ),
            ),
          ).toJson(),
        );
        await tester.pump();
        expect(
          container
              .read(approvalProvider)
              .pendingById
              .containsKey('req_r5_live'),
          isTrue,
        );

        statusCompleter.complete();
        await hydrateFuture;
        await tester.pump();
        expect(
          container
              .read(approvalProvider)
              .pendingById
              .containsKey('req_r5_live'),
          isTrue,
          reason:
              'stale host.status(pendingRequests=0) must not wipe live request.pending that arrived while in flight',
        );

        // M2: `seedHostSnapshot` with `hasLoadedChannels: false` must NOT wipe
        // previously cached channels or `hasLoadedChannels: true`.
        final ch = BotChannelSummary(
          id: 'ch_r5_keep',
          hostId: hostId,
          name: '值班群',
          memberBotIds: const <BotId>['bot_1'],
          messageCount: 1,
          createdAt: '2026-12-08T00:00:00.000Z',
          updatedAt: '2026-12-08T01:00:00.000Z',
        );
        final botsNotifier = container.read(botsProvider.notifier);
        botsNotifier.seedHostSnapshot(
          hostId,
          BotsState(
            hostId: hostId,
            channels: <BotChannelSummary>[ch],
            hasLoadedItems: true,
            hasLoadedChannels: true,
          ),
        );
        botsNotifier.seedHostSnapshot(
          hostId,
          BotsState(
            hostId: hostId,
            channels: const <BotChannelSummary>[],
            hasLoadedItems: true,
            hasLoadedChannels: false,
          ),
        );
        final cached = container.read(botsProvider).cachedByHost[hostId]!;
        expect(cached.channels.map((c) => c.id), contains('ch_r5_keep'));
        expect(cached.hasLoadedChannels, isTrue);
      },
    );

    test(
      'Round 6: _mobileMaskedUrlPattern matches Host masked URLs without false-positiving on Chinese prose',
      () {
        // M-P2-2: Normal unredacted Chinese/English prose containing URLs followed by `…`
        // must NOT trigger mobile redaction warnings.
        expect(
          containsMobileRedactedContent('正在访问https://docs.rs/tokio获取最新文档…'),
          isFalse,
        );
        expect(
          containsMobileRedactedContent(
            '检查 https://github.com/org/repo，正在等待构建…',
          ),
          isFalse,
        );
        expect(
          containsMobileRedactedContent('(https://example.com/docs)…'),
          isFalse,
        );
        // Exact Host `mask_url_preview` outputs MUST still be detected.
        expect(
          containsMobileRedactedContent('目标地址 https://hooks.slack.com/…'),
          isTrue,
        );
        expect(
          containsMobileRedactedContent(
            'Endpoint: https://api.example.com:8443/…，请检查',
          ),
          isTrue,
        );
      },
    );

    testWidgets(
      'Round 6: ApprovalNotifier blocks resolved resurrection, seedHostSnapshot merges partial live channels, hydrateChannels prunes removed channel messages, and AppShell cold-start deep-link falls back to selectedHostId',
      (WidgetTester tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 96);
        final hostId = await hostKey.fingerprintHex();
        final threadEventsCompleter = Completer<void>();
        var includeChA = true;

        final chA = BotChannelSummary(
          id: 'ch_r6_a',
          hostId: hostId,
          name: '值班群 A',
          memberBotIds: const <BotId>['bot_r6'],
          messageCount: 1,
          createdAt: '2026-12-08T00:00:00.000Z',
          updatedAt: '2026-12-08T01:00:00.000Z',
        );
        final chB = BotChannelSummary(
          id: 'ch_r6_b',
          hostId: hostId,
          name: '值班群 B',
          memberBotIds: const <BotId>['bot_r6'],
          messageCount: 1,
          createdAt: '2026-12-08T00:00:00.000Z',
          updatedAt: '2026-12-08T02:00:00.000Z',
        );
        final msgA = BotChannelMessage(
          id: 'cmsg_r6_a',
          channelId: chA.id,
          hostId: hostId,
          authorKind: BotChannelAuthorKind.user,
          authorName: '主人',
          text: '群 A 历史消息',
          handoffDepth: 0,
          createdAt: '2026-12-08T01:00:00.000Z',
        );
        final msgB = BotChannelMessage(
          id: 'cmsg_r6_b',
          channelId: chB.id,
          hostId: hostId,
          authorKind: BotChannelAuthorKind.user,
          authorName: '主人',
          text: '群 B 历史消息',
          handoffDepth: 0,
          createdAt: '2026-12-08T02:00:00.000Z',
        );

        final transport = FakeRpcTransport();
        transport.onRequest = (RpcRequest req, FakeRpcTransport t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: 'R6 主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 1,
                ).toJson(),
              );
            case RpcMethods.threadEvents:
              unawaited(() async {
                await threadEventsCompleter.future;
                t.respondSuccess(
                  req.id,
                  const ThreadEventsResult(
                    latestSeq: 1,
                    hasMore: false,
                    events: <ThreadEvent>[
                      ThreadEvent(
                        seq: 1,
                        threadId: 'th_r6',
                        runId: 'run_r6',
                        createdAt: '2026-12-08T01:00:00.000Z',
                        payload: ThreadEventPayloadApprovalRequested(
                          requestId: 'req_r6_resolved',
                          approval: ApprovalPayload(
                            toolName: 'Bash',
                            summary: 'old pending snapshot',
                          ),
                        ),
                      ),
                    ],
                  ).toJson(),
                );
              }());
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                const BotListResult(
                  bots: <BotSummary>[],
                  estop: BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            case RpcMethods.botChannelList:
              final channels = includeChA
                  ? <BotChannelSummary>[chA, chB]
                  : <BotChannelSummary>[chB];
              t.respondSuccess(
                req.id,
                BotChannelListResult(channels: channels).toJson(),
              );
            case RpcMethods.botChannelMessages:
              final map = req.params as Map<String, Object?>?;
              final cid = (map?['channelId'] as String?) ?? chB.id;
              final msgs = cid == chA.id
                  ? <BotChannelMessage>[msgA]
                  : <BotChannelMessage>[msgB];
              t.respondSuccess(
                req.id,
                BotChannelMessagesResult(messages: msgs).toJson(),
              );
            case RpcMethods.botConnectorPairingList:
              t.respondSuccess(
                req.id,
                const BotConnectorPairingListResult(
                  requests: <BotConnectorPairingSummary>[],
                ).toJson(),
              );
            case RpcMethods.botLearningList:
              t.respondSuccess(
                req.id,
                const BotLearningListResult(
                  proposals: <BotLearningProposal>[],
                  forgottenCount: 0,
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
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused: ${req.method}',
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
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: 'R6 主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-r6',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        // 1. M-P1-1: Start hydration (returns pendingRequests=1 -> calls thread.events).
        //    While `thread.events` is in flight, live `request.resolved` arrives for
        //    `req_r6_resolved`. When `thread.events` completes with the stale snapshot,
        //    `req_r6_resolved` MUST NOT be resurrected!
        final hydrateFut = container
            .read(approvalProvider.notifier)
            .hydratePendingForThreads(const <ThreadId>['th_r6']);
        await tester.pump();

        transport.deliverNotification(
          RpcNotifications.requestResolved,
          const RequestResolvedParams(
            requestId: 'req_r6_resolved',
            threadId: 'th_r6',
            runId: 'run_r6',
            state: RequestActionState.applied,
          ).toJson(),
        );
        await tester.pump();

        threadEventsCompleter.complete();
        await hydrateFut;
        await tester.pump();
        expect(
          container
              .read(approvalProvider)
              .pendingById
              .containsKey('req_r6_resolved'),
          isFalse,
          reason:
              'Round 6 M-P1-1: stale thread.events must never resurrect a request resolved live while in flight',
        );

        // 2. M-P2-1: `seedHostSnapshot` with `hasLoadedChannels: false` and partial live-pushed
        //    `channels: [chB]` must preserve `chA`, `chA`'s cached messages, and `hasLoadedChannels: true`.
        final botsNotifier = container.read(botsProvider.notifier);
        botsNotifier.seedHostSnapshot(
          hostId,
          BotsState(
            hostId: hostId,
            channels: <BotChannelSummary>[chA, chB],
            channelMessagesById: <BotChannelId, List<BotChannelMessage>>{
              chA.id: <BotChannelMessage>[msgA],
              chB.id: <BotChannelMessage>[msgB],
            },
            hasLoadedItems: true,
            hasLoadedChannels: true,
          ),
        );
        botsNotifier.seedHostSnapshot(
          hostId,
          BotsState(
            hostId: hostId,
            channels: <BotChannelSummary>[chB],
            hasLoadedItems: true,
            hasLoadedChannels: false,
          ),
        );
        final cachedPartial = container
            .read(botsProvider)
            .cachedByHost[hostId]!;
        expect(
          cachedPartial.channels.map((c) => c.id),
          containsAll(<String>[chA.id, chB.id]),
          reason:
              'Round 6 M-P2-1: partial live-push snapshot must merge instead of dropping chA',
        );
        expect(cachedPartial.channelMessagesById.containsKey(chA.id), isTrue);
        expect(cachedPartial.hasLoadedChannels, isTrue);

        // 3. S-P2-5: Authoritative refresh (`hydrateChannels`) prunes `channelMessagesById` for deleted channels.
        includeChA = true;
        await botsNotifier.refresh();
        await tester.pump();
        await botsNotifier.loadChannelMessages(chA.id);
        await tester.pump();
        expect(
          container.read(botsProvider).channelMessagesById.containsKey(chA.id),
          isTrue,
        );
        includeChA = false;
        await botsNotifier.refresh();
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 50));
        expect(
          container.read(botsProvider).channelMessagesById.containsKey(chA.id),
          isFalse,
          reason:
              'Round 6 S-P2-5: authoritative hydrateChannels must prune messages of removed channels',
        );
      },
    );

    testWidgets(
      'Round 6 S-P2-5a: AppShell cold-start deep-link falls back to selectedHostId',
      (WidgetTester tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 97);
        final hostId = await hostKey.fingerprintHex();

        final transport = FakeRpcTransport();
        transport.onRequest = (RpcRequest req, FakeRpcTransport t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: 'R6 冷启主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                const BotListResult(
                  bots: <BotSummary>[],
                  estop: BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            case RpcMethods.botChannelList:
              t.respondSuccess(
                req.id,
                const BotChannelListResult(
                  channels: <BotChannelSummary>[],
                ).toJson(),
              );
            case RpcMethods.botConnectorPairingList:
              t.respondSuccess(
                req.id,
                const BotConnectorPairingListResult(
                  requests: <BotConnectorPairingSummary>[],
                ).toJson(),
              );
            case RpcMethods.botLearningList:
              t.respondSuccess(
                req.id,
                const BotLearningListResult(
                  proposals: <BotLearningProposal>[],
                  forgottenCount: 0,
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
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused: ${req.method}',
              );
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(transport: transport),
        );
        final fakeBridge = FakeApnsPlatformBridge();

        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            apnsBridgeProvider.overrideWithValue(fakeBridge),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: 'R6 冷启主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-r6-cold',
            );

        expect(container.read(connectionProvider).activeHostId, isNull);
        expect(container.read(hostProfilesProvider).selectedHostId, hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const AppShell(autoBootstrap: false, initialTab: 0),
            ),
          ),
        );
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 100));

        fakeBridge.emitNotificationTap(
          const ApnsNotificationTap(
            requestId: 'item_r6_cold',
            event: 'bot_item_needs_you',
          ),
        );
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 200));
        expect(
          container.read(connectionProvider).activeHostId,
          hostId,
          reason:
              'cold-start deep-link with null hostId must auto-connect to profiles.selectedHostId',
        );
        expect(container.read(connectionProvider).isReady, isTrue);
      },
    );

    testWidgets(
      'Round 6 S-P2-5b: BotChannelPage reloads history automatically after reconnect',
      (WidgetTester tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 98);
        final hostId = await hostKey.fingerprintHex();
        var channelMsgCalls = 0;

        final ch = BotChannelSummary(
          id: 'ch_r6_reconn',
          hostId: hostId,
          name: '重连群聊',
          memberBotIds: const <BotId>['bot_r6'],
          messageCount: 1,
          createdAt: '2026-12-08T00:00:00.000Z',
          updatedAt: '2026-12-08T02:00:00.000Z',
        );

        FakeRpcTransport buildTransport() {
          final transport = FakeRpcTransport();
          transport.onRequest = (RpcRequest req, FakeRpcTransport t) {
            switch (req.method) {
              case RpcMethods.hostStatus:
                t.respondSuccess(
                  req.id,
                  HostStatusResult(
                    hostId: hostId,
                    hostName: 'R6 重连主机',
                    protocolVersion: 1,
                    runtime: 'pigcode-host',
                    activeRuns: 0,
                    pendingRequests: 0,
                  ).toJson(),
                );
              case RpcMethods.botList:
                t.respondSuccess(
                  req.id,
                  const BotListResult(
                    bots: <BotSummary>[],
                    estop: BotEstopStatus(engaged: false),
                  ).toJson(),
                );
              case RpcMethods.botItemList:
                t.respondSuccess(
                  req.id,
                  const BotItemListResult(items: <BotItemSummary>[]).toJson(),
                );
              case RpcMethods.botChannelList:
                t.respondSuccess(
                  req.id,
                  BotChannelListResult(
                    channels: <BotChannelSummary>[ch],
                  ).toJson(),
                );
              case RpcMethods.botChannelMessages:
                channelMsgCalls += 1;
                t.respondSuccess(
                  req.id,
                  BotChannelMessagesResult(
                    messages: <BotChannelMessage>[
                      BotChannelMessage(
                        id: 'cmsg_reconn_$channelMsgCalls',
                        channelId: ch.id,
                        hostId: hostId,
                        authorKind: BotChannelAuthorKind.user,
                        authorName: '主人',
                        text: '重连消息 #$channelMsgCalls',
                        handoffDepth: 0,
                        createdAt: '2026-12-08T02:00:00.000Z',
                      ),
                    ],
                  ).toJson(),
                );
              case RpcMethods.botConnectorPairingList:
                t.respondSuccess(
                  req.id,
                  const BotConnectorPairingListResult(
                    requests: <BotConnectorPairingSummary>[],
                  ).toJson(),
                );
              case RpcMethods.botLearningList:
                t.respondSuccess(
                  req.id,
                  const BotLearningListResult(
                    proposals: <BotLearningProposal>[],
                    forgottenCount: 0,
                  ).toJson(),
                );
              default:
                t.respondFailure(
                  req.id,
                  code: ErrorCode.methodNotFound,
                  message: 'unused: ${req.method}',
                );
            }
          };
          return transport;
        }

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) =>
              FakeHostConnectionDriver(transport: buildTransport()),
        );
        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              secureStoreProvider.overrideWithValue(store),
              connectionDriverFactoryProvider.overrideWithValue(factory),
              clockProvider.overrideWithValue(() => fixedTestNow),
            ],
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: BotChannelPage(hostId: hostId, channelId: ch.id),
            ),
          ),
        );
        final container = ProviderScope.containerOf(
          tester.element(find.byType(BotChannelPage)),
        );
        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: 'R6 重连主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-r6-reconn',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 200));
        final callsBeforeReconnect = channelMsgCalls;
        expect(callsBeforeReconnect, greaterThanOrEqualTo(1));
        expect(find.text('重连消息 #1'), findsOneWidget);

        // Simulate link drop and reconnect on the same host while BotChannelPage
        // remains mounted; pump FakeAsync so BroadcastStreamController.close()
        // timers complete cleanly.
        factory.createdDrivers.first.simulateDisconnect('network drop');
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 50));

        final reconnectFuture = container
            .read(connectionProvider.notifier)
            .connectToHost(hostId);
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 50));
        expect(await reconnectFuture, isTrue);
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 200));
        expect(
          channelMsgCalls,
          greaterThan(callsBeforeReconnect),
          reason:
              'BotChannelPage must reload channel messages automatically after reconnect',
        );
        expect(find.text('重连消息 #$channelMsgCalls'), findsOneWidget);
      },
    );

    test(
      'Round 7 P1-7 & P2-12: ApprovalNotifier resolved-ID hardening & Markdown masked URL detection',
      () async {
        // 1. P2-12: Host `is_url_delimiter` & Markdown wrappers around masked URLs.
        for (final redacted in const <String>[
          '调用 `https://hooks.slack.com/…` 通知群组',
          '目标：**https://hooks.slack.com/…**',
          '回调“https://hooks.slack.com/…”已配置',
          '目标：https://hooks.slack.com/…、其他说明',
          '地址：https://hooks.slack.com/…·详情',
          '链接<https://hooks.slack.com/…>',
        ]) {
          expect(
            containsMobileRedactedContent(redacted),
            isTrue,
            reason: 'Expected masked URL to be detected in: $redacted',
          );
        }
        expect(
          containsMobileRedactedContent('详见 https://example.com/…省略号测试'),
          isFalse,
        );

        // 2. P1-7: ApprovalNotifier records `resolvedIds` from `hydrateFromThreadEvents`,
        //    ignores late duplicate `RequestPending` / `ApprovalRequested` for already-resolved
        //    IDs, deduplicates within 512-cap, and guards `fetchRequestDetails`.
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 99);
        final hostId = await hostKey.fingerprintHex();
        final detailsCompleter = Completer<void>();
        final transport = FakeRpcTransport();
        transport.onRequest = (RpcRequest req, FakeRpcTransport t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: 'R7 审批测试',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.requestDetails:
              detailsCompleter.future.then((_) {
                t.respondSuccess(
                  req.id,
                  const RequestDetailsResult(
                    request: PendingRequestView(
                      id: 'req_r7_resolved_in_history',
                      threadId: 'th_r7',
                      runId: 'run_r7',
                      kind: PendingRequestKind.approval,
                      createdAt: '2026-12-08T00:00:00.000Z',
                      approval: ApprovalPayload(
                        toolName: 'Bash',
                        command: 'echo stale',
                      ),
                    ),
                  ).toJson(),
                );
              });
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused: ${req.method}',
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
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: 'R7 审批测试',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-r7-app',
            );
        container.read(approvalProvider);
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 20));

        // Start a slow `fetchRequestDetails` before `hydrateFromThreadEvents` records resolution.
        final detailsFut = container
            .read(approvalProvider.notifier)
            .fetchRequestDetails('req_r7_resolved_in_history');

        // Hydrate thread events carrying ONLY ApprovalResolved -> must record in `_resolvedRequestIds`.
        container
            .read(approvalProvider.notifier)
            .hydrateFromThreadEvents('th_r7', const <ThreadEvent>[
              ThreadEvent(
                seq: 2,
                threadId: 'th_r7',
                runId: 'run_r7',
                createdAt: '2026-12-08T00:01:00.000Z',
                payload: ThreadEventPayloadApprovalResolved(
                  requestId: 'req_r7_resolved_in_history',
                  decision: ApprovalDecision.allowOnce,
                ),
              ),
            ]);

        // Older snapshot hydrate with only `ApprovalRequested` MUST NOT resurrect it!
        container.read(approvalProvider.notifier).hydrateFromThreadEvents(
          'th_r7',
          const <ThreadEvent>[
            ThreadEvent(
              seq: 1,
              threadId: 'th_r7',
              runId: 'run_r7',
              createdAt: '2026-12-08T00:00:00.000Z',
              payload: ThreadEventPayloadApprovalRequested(
                requestId: 'req_r7_resolved_in_history',
                approval: ApprovalPayload(toolName: 'Bash', command: 'echo 1'),
              ),
            ),
          ],
        );
        expect(
          container.read(approvalProvider).pendingById,
          isEmpty,
          reason:
              'hydrateFromThreadEvents must record resolvedIds so older snapshot cannot resurrect',
        );

        // Late duplicate `RequestPending` / `ApprovalRequested` live notifications for the same
        // already-resolved ID MUST be ignored (never re-inserted).
        transport.deliverNotification(
          RpcNotifications.requestPending,
          const RequestPendingParams(
            request: PendingRequestView(
              id: 'req_r7_resolved_in_history',
              threadId: 'th_r7',
              runId: 'run_r7',
              kind: PendingRequestKind.approval,
              createdAt: '2026-12-08T00:00:00.000Z',
              approval: ApprovalPayload(toolName: 'Bash', command: 'echo 1'),
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(
          container.read(approvalProvider).pendingById,
          isEmpty,
          reason:
              'late duplicate RequestPending must not resurrect resolved ID',
        );

        // Completing the in-flight `fetchRequestDetails` MUST also refuse to write back resolved ID.
        detailsCompleter.complete();
        await detailsFut;
        expect(
          container.read(approvalProvider).pendingById,
          isEmpty,
          reason:
              'fetchRequestDetails must not resurrect an already-resolved request ID',
        );
      },
    );

    test(
      'Round 7 P1-8: BotsNotifier._runRefresh preserves live bot.item.changed and prunes tasks when activeTaskCount == 0',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 100);
        final hostId = await hostKey.fingerprintHex();
        final refreshGate = Completer<void>();
        var refreshPass = 0;

        BotSummary makeBot(int activeTasks) => BotSummary(
          id: 'bot_r7_sync',
          hostId: hostId,
          slug: 'r7-sync',
          name: 'R7 同步助手',
          title: '助手',
          description: '',
          avatar: const BotAvatarConfig(),
          defaultAgentId: 'claude',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          activeTaskCount: activeTasks,
          needsYouCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: '2026-12-08T00:00:00.000Z',
        );

        final transport = FakeRpcTransport();
        transport.onRequest = (RpcRequest req, FakeRpcTransport t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: 'R7 同步主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.botList:
              refreshPass += 1;
              final pass = refreshPass;
              if (pass == 1) {
                t.respondSuccess(
                  req.id,
                  BotListResult(
                    bots: <BotSummary>[makeBot(1)],
                    estop: const BotEstopStatus(engaged: false),
                  ).toJson(),
                );
              } else {
                refreshGate.future.then((_) {
                  t.respondSuccess(
                    req.id,
                    BotListResult(
                      bots: <BotSummary>[makeBot(0)],
                      estop: const BotEstopStatus(engaged: false),
                    ).toJson(),
                  );
                });
              }
            case RpcMethods.botItemList:
              if (refreshPass <= 1) {
                t.respondSuccess(
                  req.id,
                  const BotItemListResult(items: <BotItemSummary>[]).toJson(),
                );
              } else {
                refreshGate.future.then((_) {
                  t.respondSuccess(
                    req.id,
                    const BotItemListResult(items: <BotItemSummary>[]).toJson(),
                  );
                });
              }
            case RpcMethods.botTaskList:
              t.respondSuccess(
                req.id,
                BotTaskListResult(
                  tasks: refreshPass <= 1
                      ? <BotTaskSummary>[
                          BotTaskSummary(
                            threadId: 'th_r7_stale_task',
                            botId: 'bot_r7_sync',
                            hostId: hostId,
                            title: '离线前侧线程',
                            state: BotTaskState.running,
                            unread: false,
                            updatedAt: '2026-12-08T00:00:00.000Z',
                          ),
                        ]
                      : const <BotTaskSummary>[],
                ).toJson(),
              );
            case RpcMethods.botChannelList:
              t.respondSuccess(
                req.id,
                const BotChannelListResult(
                  channels: <BotChannelSummary>[],
                ).toJson(),
              );
            case RpcMethods.botConnectorPairingList:
              t.respondSuccess(
                req.id,
                const BotConnectorPairingListResult(
                  requests: <BotConnectorPairingSummary>[],
                ).toJson(),
              );
            case RpcMethods.botLearningList:
              t.respondSuccess(
                req.id,
                const BotLearningListResult(
                  proposals: <BotLearningProposal>[],
                  forgottenCount: 0,
                ).toJson(),
              );
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused: ${req.method}',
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
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: 'R7 同步主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-r7-sync',
            );
        container.read(botsProvider);
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 40));
        expect(
          container.read(botsProvider).tasksForBot('bot_r7_sync'),
          hasLength(1),
        );

        // Start refresh pass 2 (gated in flight, returns `activeTaskCount == 0` and empty items).
        final refreshFut = container.read(botsProvider.notifier).refresh();
        await Future<void>.delayed(const Duration(milliseconds: 20));

        // While refresh pass 2 is in flight, a brand-new live `bot.item.changed` arrives!
        transport.deliverNotification(
          RpcNotifications.botItemChanged,
          BotItemChangedParams(
            item: BotItemSummary(
              id: 'item_r7_live_push',
              botId: 'bot_r7_sync',
              hostId: hostId,
              number: 99,
              title: '刷新窗口实时新卡片',
              description: '',
              status: BotItemStatus.needsYou,
              source: 'routine',
              version: 1,
              createdAt: '2026-12-08T01:00:00.000Z',
              updatedAt: '2026-12-08T01:00:00.000Z',
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 20));

        refreshGate.complete();
        await refreshFut;
        await Future<void>.delayed(const Duration(milliseconds: 20));

        final after = container.read(botsProvider);
        expect(
          after.findItem('item_r7_live_push'),
          isNotNull,
          reason:
              'R7-P1-8: _runRefresh must preserve brand-new live bot.item.changed arriving during refresh',
        );
        expect(
          after.tasksForBot('bot_r7_sync'),
          isEmpty,
          reason:
              'R7-P1-8: _runRefresh must clean up archived tasks via bot.task.list when activeTaskCount drops to 0',
        );
      },
    );

    testWidgets(
      'Round 8 P1-16, P1-17, P2-9 & P2-10: Idle side tasks survive refresh, deleted Bot never resurrects, ApprovalNotifier session/null-fetch guards, and deep/escaped redaction warning',
      (WidgetTester tester) async {
        // 1. R8-P2-10: Masked URL followed by JSON-escaped `\"` or Markdown table `|` AND
        //    redacted value beyond `formatCompactJson`'s 600-char cap both trigger warning.
        expect(
          containsMobileRedactedContent(
            r'{"body": "POST \"https://hooks.slack.com/…\""}',
          ),
          isTrue,
          reason: 'JSON-escaped quote after masked URL must be detected',
        );
        expect(
          containsMobileRedactedContent('| https://hooks.slack.com/…|ok |'),
          isTrue,
          reason: 'Markdown table pipe after masked URL must be detected',
        );
        final deepPayload = <String, Object?>{
          'padding': 'a' * 750,
          'nested': <String, Object?>{'secretPath': '[host path]'},
        };
        expect(containsMobileRedactedValue(deepPayload), isTrue);

        await tester.pumpWidget(
          MaterialApp(
            theme: PigcodeTheme.light(),
            home: Scaffold(
              body: InlineApprovalCard(
                request: PendingRequestView(
                  id: 'req_r8_deep_redact',
                  threadId: 'th_r8_redact',
                  runId: 'run_r8_redact',
                  kind: PendingRequestKind.approval,
                  approval: ApprovalPayload(
                    toolName: 'Write',
                    summary: 'Update config',
                    input: deepPayload,
                    allowsSessionGrant: false,
                  ),
                  createdAt: '2026-12-08T00:00:00.000Z',
                ),
                isSubmitting: false,
                onDecision: (_) {},
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(
            const ValueKey<String>(
              'approval-redacted-notice-req_r8_deep_redact',
            ),
          ),
          findsOneWidget,
          reason:
              'R8-P2-10: InlineApprovalCard must show Desktop redaction warning even past 600 chars',
        );
        expect(find.textContaining('在桌面端核对完整内容'), findsOneWidget);
      },
    );

    test(
      'Bots Round 8: Idle side tasks preserved, live-deleted Bot guard, and ApprovalNotifier session/null-fetch guards',
      () async {
        // 2. R8-P1-16 & R8-P2-9: BotsNotifier._runRefresh preserves non-archived `Idle` side
        //    tasks when `activeTaskCount == 0` AND never resurrects a live-deleted Bot/items.
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 101);
        final hostId = await hostKey.fingerprintHex();
        final refreshGate = Completer<void>();
        var refreshPass = 0;

        BotSummary makeBot(String id, String name, int activeTasks) =>
            BotSummary(
              id: id,
              hostId: hostId,
              slug: id,
              name: name,
              title: '助手',
              description: '',
              avatar: const BotAvatarConfig(),
              defaultAgentId: 'claude',
              homeThreadId: 'th_home_$id',
              permissionLevel: BotPermissionLevel.workspace,
              paused: false,
              needsYouCount: 0,
              activeTaskCount: activeTasks,
              mainUnread: false,
              sideUnreadDot: false,
              updatedAt: '2026-12-08T00:00:00.000Z',
            );

        final idleTask = BotTaskSummary(
          threadId: 'th_r8_idle_side',
          botId: 'bot_r8_keep',
          hostId: hostId,
          title: '已完成的侧线程（未归档）',
          state: BotTaskState.idle,
          unread: false,
          updatedAt: '2026-12-08T00:00:00.000Z',
        );

        final transport = FakeRpcTransport();
        final respondGate = Completer<void>();
        transport.onRequest = (RpcRequest req, FakeRpcTransport t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: 'R8 主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.botList:
              refreshPass += 1;
              if (refreshPass == 1) {
                t.respondSuccess(
                  req.id,
                  BotListResult(
                    bots: <BotSummary>[
                      makeBot('bot_r8_keep', '保留 Bot', 0),
                      makeBot('bot_r8_del', '将被删 Bot', 0),
                    ],
                    estop: const BotEstopStatus(engaged: false),
                  ).toJson(),
                );
              } else {
                refreshGate.future.then((_) {
                  t.respondSuccess(
                    req.id,
                    BotListResult(
                      bots: <BotSummary>[
                        makeBot('bot_r8_keep', '保留 Bot', 0),
                        makeBot('bot_r8_del', '将被删 Bot', 0),
                      ],
                      estop: const BotEstopStatus(engaged: false),
                    ).toJson(),
                  );
                });
              }
            case RpcMethods.botItemList:
              if (refreshPass <= 1) {
                t.respondSuccess(
                  req.id,
                  const BotItemListResult(items: <BotItemSummary>[]).toJson(),
                );
              } else {
                refreshGate.future.then((_) {
                  t.respondSuccess(
                    req.id,
                    BotItemListResult(
                      items: <BotItemSummary>[
                        BotItemSummary(
                          id: 'item_r8_del_bot',
                          botId: 'bot_r8_del',
                          hostId: hostId,
                          number: 1,
                          title: '已删 Bot 旧条目',
                          description: '',
                          status: BotItemStatus.needsYou,
                          source: 'routine',
                          version: 1,
                          createdAt: '2026-12-08T00:00:00.000Z',
                          updatedAt: '2026-12-08T00:00:00.000Z',
                        ),
                      ],
                    ).toJson(),
                  );
                });
              }
            case RpcMethods.botTaskList:
              final bid = (req.params as Map?)?['botId'] as String?;
              t.respondSuccess(
                req.id,
                BotTaskListResult(
                  tasks: bid == 'bot_r8_keep'
                      ? <BotTaskSummary>[idleTask]
                      : const <BotTaskSummary>[],
                ).toJson(),
              );
            case RpcMethods.botRoutineList:
              t.respondSuccess(
                req.id,
                const BotRoutineListResult(
                  routines: <BotRoutineSummary>[],
                  recentRuns: <BotRoutineRunSummary>[],
                ).toJson(),
              );
            case RpcMethods.botChannelList:
              t.respondSuccess(
                req.id,
                const BotChannelListResult(
                  channels: <BotChannelSummary>[],
                ).toJson(),
              );
            case RpcMethods.botConnectorPairingList:
              t.respondSuccess(
                req.id,
                const BotConnectorPairingListResult(
                  requests: <BotConnectorPairingSummary>[],
                ).toJson(),
              );
            case RpcMethods.botLearningList:
              t.respondSuccess(
                req.id,
                const BotLearningListResult(
                  proposals: <BotLearningProposal>[],
                  forgottenCount: 0,
                ).toJson(),
              );
            case RpcMethods.requestDetails:
              t.respondSuccess(
                req.id,
                const RequestDetailsResult(request: null).toJson(),
              );
            case RpcMethods.runRespondApproval:
              respondGate.future.then((_) {
                t.respondFailure(
                  req.id,
                  code: ErrorCode.internalError,
                  message: 'stale session failure',
                );
              });
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused: ${req.method}',
              );
          }
        };

        Completer<void>? hostStatus2Gate;
        Completer<void>? pairingList2Gate;
        Completer<void>? respond2Gate;
        final transport2 = FakeRpcTransport();
        transport2.onRequest = (RpcRequest req, FakeRpcTransport t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              final gate = hostStatus2Gate;
              void reply() {
                t.respondSuccess(
                  req.id,
                  HostStatusResult(
                    hostId: hostId,
                    hostName: 'R8 主机',
                    protocolVersion: 1,
                    runtime: 'pigcode-host',
                    activeRuns: 0,
                    pendingRequests: 0,
                  ).toJson(),
                );
              }
              if (gate != null && !gate.isCompleted) {
                gate.future.then((_) => reply());
              } else {
                reply();
              }
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                BotListResult(
                  bots: <BotSummary>[makeBot('bot_r8_keep', '保留 Bot', 0)],
                  estop: const BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            case RpcMethods.botTaskList:
              t.respondSuccess(
                req.id,
                BotTaskListResult(tasks: <BotTaskSummary>[idleTask]).toJson(),
              );
            case RpcMethods.botChannelList:
              t.respondSuccess(
                req.id,
                const BotChannelListResult(
                  channels: <BotChannelSummary>[],
                ).toJson(),
              );
            case RpcMethods.botConnectorPairingList:
              final gate = pairingList2Gate;
              void reply() {
                t.respondSuccess(
                  req.id,
                  BotConnectorPairingListResult(
                    requests: <BotConnectorPairingSummary>[
                      BotConnectorPairingSummary(
                        code: '99887766',
                        botId: 'bot_r8_del',
                        hostId: hostId,
                        connectorId: 'conn_r10_del',
                        connectorName: 'Telegram Bot',
                        kind: BotConnectorKind.telegram,
                        senderId: 'u_del',
                        senderLabel: 'Deleted Sender',
                        status: BotConnectorPairingStatus.pending,
                        createdAt: '2026-12-08T00:00:00.000Z',
                        expiresAt: '2099-12-08T00:00:00.000Z',
                      ),
                    ],
                  ).toJson(),
                );
              }
              if (gate != null && !gate.isCompleted) {
                gate.future.then((_) => reply());
              } else {
                reply();
              }
            case RpcMethods.botLearningList:
              t.respondSuccess(
                req.id,
                const BotLearningListResult(
                  proposals: <BotLearningProposal>[],
                  forgottenCount: 0,
                ).toJson(),
              );
            case RpcMethods.runRespondApproval:
              final gate = respond2Gate;
              if (gate != null && !gate.isCompleted) {
                gate.future.then((_) {
                  t.respondFailure(
                    req.id,
                    code: ErrorCode.internalError,
                    message: 'late response after revoke',
                  );
                });
              } else {
                t.respondSuccess(
                  req.id,
                  const RunRespondApprovalResult(
                    state: RequestActionState.applied,
                  ).toJson(),
                );
              }
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused: ${req.method}',
              );
          }
        };

        var driverBuilds = 0;
        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) {
            driverBuilds += 1;
            return FakeHostConnectionDriver(
              transport: driverBuilds == 1 ? transport : transport2,
            );
          },
        );
        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: 'R8 主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-r8',
            );
        container.read(botsProvider);
        container.read(approvalProvider);
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 40));

        // Load `bot_r8_keep` details -> populates non-archived `Idle` side task!
        await container
            .read(botsProvider.notifier)
            .loadBotDetails('bot_r8_keep');
        expect(
          container.read(botsProvider).tasksForBot('bot_r8_keep'),
          hasLength(1),
        );

        // Start refresh pass 2 (gated in flight); while in flight, `bot_r8_del` is deleted live!
        final refreshFut = container.read(botsProvider.notifier).refresh();
        await Future<void>.delayed(const Duration(milliseconds: 20));
        transport.deliverNotification(
          RpcNotifications.botChanged,
          BotChangedParams(
            bot: makeBot('bot_r8_del', '将被删 Bot', 0),
            removed: true,
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 20));
        refreshGate.complete();
        await refreshFut;
        await Future<void>.delayed(const Duration(milliseconds: 20));

        final afterRefresh = container.read(botsProvider);
        expect(
          afterRefresh.tasksForBot('bot_r8_keep'),
          hasLength(1),
          reason:
              'R8-P1-16: _runRefresh must preserve non-archived Idle side tasks when activeTaskCount == 0',
        );
        expect(
          afterRefresh.bots.any((b) => b.id == 'bot_r8_del'),
          isFalse,
          reason:
              'R8-P2-9: _runRefresh must NOT resurrect a Bot deleted live while bot.list was in flight',
        );
        expect(
          afterRefresh.findItem('item_r8_del_bot'),
          isNull,
          reason:
              'R8-P2-9: _runRefresh must NOT resurrect items belonging to a live-deleted Bot',
        );

        // 3. R8-P1-17: `fetchRequestDetails` returning `null` records resolved ID so a stale
        //    `hydrateFromThreadEvents` snapshot cannot resurrect it, AND same-host reconnect
        //    prevents stale `respondApproval` error from poisoning the new session!
        final approvalNotifier = container.read(approvalProvider.notifier);
        await approvalNotifier.fetchRequestDetails('req_r8_null_gone');
        approvalNotifier
            .hydrateFromThreadEvents('th_r8_null', const <ThreadEvent>[
              ThreadEvent(
                threadId: 'th_r8_null',
                runId: 'run_r8_null',
                seq: 1,
                createdAt: '2026-12-08T00:00:00.000Z',
                payload: ThreadEventPayloadApprovalRequested(
                  requestId: 'req_r8_null_gone',
                  approval: ApprovalPayload(
                    toolName: 'Bash',
                    command: 'ls',
                    allowsSessionGrant: false,
                  ),
                ),
              ),
            ]);
        expect(
          container
              .read(approvalProvider)
              .pendingById
              .containsKey('req_r8_null_gone'),
          isFalse,
          reason:
              'R8-P1-17: fetchRequestDetails(null) must record resolved ID so stale hydrateFromThreadEvents cannot resurrect it',
        );

        // Same-host disconnect & reconnect while `respondApproval` is in flight:
        // R9-P1-14 & D4-P2-3: `disconnect()` detaches `_boundSessionId` BEFORE
        // closing the RPC client AND clears `submittingIds` immediately so the
        // closed-transport rejection never injects a stale `errorMessage` or
        // leaves `submittingIds` stuck while offline!
        final respondFut = approvalNotifier.respondApproval(
          requestId: 'req_r8_inflight',
          decision: ApprovalDecision.allowOnce,
        );
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(
          container.read(approvalProvider).submittingIds,
          contains('req_r8_inflight'),
        );
        await container.read(connectionProvider.notifier).disconnect();
        await respondFut;
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(
          container.read(approvalProvider).submittingIds,
          isEmpty,
          reason:
              'R9-P1-14: same-host disconnect must clear submittingIds immediately',
        );
        expect(
          container.read(approvalProvider).errorMessage,
          isNull,
          reason:
              'D4-P2-3: disconnect() must detach session before closing RPC so in-flight respondApproval failure never injects errorMessage',
        );

        // Reconnect to the SAME host with session 2 (`transport2`) and verify
        // R9-P1-15 (CJK opening-delimiter masked URL detection) & R9-P2-11
        // (late live events for deleted Bots ignored, live task upserts kept).
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 30));
        expect(
          containsMobileRedactedContent(
            '目标地址：https://hooks.slack.com/…（生产报警群）',
          ),
          isTrue,
          reason:
              'R9-P1-15: masked URL followed by Chinese opening parenthesis must trigger redaction warning',
        );
        expect(
          containsMobileRedactedContent(
            'Webhook https://hooks.slack.com/…[prod] 已触发',
          ),
          isTrue,
          reason:
              'R9-P1-15: masked URL followed by `[` must trigger redaction warning',
        );

        // R9-P2-12 / R10-P2-10: Genuinely suspend an in-flight `host.status`
        // (`pendingRequests == 0`) inside `hydratePendingForThreads`, inject
        // `hydrateFromThreadEvents` while `host.status` is in flight, release
        // `host.status`, and assert `req_r9_hydrated` survives (fails if
        // `_livePendingEventGen += 1` is reverted!).
        hostStatus2Gate = Completer<void>();
        final hydratePendingFut = approvalNotifier.hydratePendingForThreads(
          const <ThreadId>['th_r9_live_gen'],
        );
        await Future<void>.delayed(const Duration(milliseconds: 20));
        approvalNotifier
            .hydrateFromThreadEvents('th_r9_live_gen', const <ThreadEvent>[
              ThreadEvent(
                threadId: 'th_r9_live_gen',
                runId: 'run_r9_live_gen',
                seq: 1,
                createdAt: '2026-12-08T00:00:00.000Z',
                payload: ThreadEventPayloadApprovalRequested(
                  requestId: 'req_r9_hydrated',
                  approval: ApprovalPayload(
                    toolName: 'Bash',
                    command: 'echo hi',
                    allowsSessionGrant: false,
                  ),
                ),
              ),
            ]);
        hostStatus2Gate.complete();
        await hydratePendingFut;
        expect(
          container
              .read(approvalProvider)
              .pendingById
              .containsKey('req_r9_hydrated'),
          isTrue,
          reason:
              'R9-P2-12: hydrateFromThreadEvents must bump _livePendingEventGen so an in-flight host.status(pendingRequests=0) cannot wipe newly hydrated approvals',
        );
        // Live `bot.task.changed`, `bot.routineRun.changed`, and stale
        // `bot.connector.pairingList` for a deleted Bot must all be ignored:
        pairingList2Gate = Completer<void>();
        final refreshWithDeletedPairing = container
            .read(botsProvider.notifier)
            .refresh();
        await Future<void>.delayed(const Duration(milliseconds: 20));
        transport2.deliverNotification(
          RpcNotifications.botChanged,
          BotChangedParams(
            bot: makeBot('bot_r8_del', '已删 Bot', 0),
            removed: true,
          ).toJson(),
        );
        pairingList2Gate.complete();
        await refreshWithDeletedPairing;
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(
          container
              .read(botsProvider)
              .pairings
              .where((p) => p.botId == 'bot_r8_del'),
          isEmpty,
          reason:
              'R10-P2-8: hydratePairings must filter out pairings belonging to deleted Bots',
        );
        transport2.deliverNotification(
          RpcNotifications.botTaskChanged,
          BotTaskChangedParams(
            task: BotTaskSummary(
              threadId: 'th_r9_deleted_bot_task',
              botId: 'bot_r8_del',
              hostId: hostId,
              title: '已删 Bot 延迟任务',
              state: BotTaskState.idle,
              unread: false,
              updatedAt: '2026-12-08T00:00:00.000Z',
            ),
          ).toJson(),
        );
        transport2.deliverNotification(
          RpcNotifications.botRoutineRunChanged,
          const BotRoutineRunChangedParams(
            botId: 'bot_r8_del',
            run: BotRoutineRunSummary(
              id: 'rr_r10_del',
              routineId: 'rt_r10_del',
              status: BotRoutineRunStatus.failed,
              scheduledInstant: '2026-12-08T00:00:00.000Z',
              startedAt: '2026-12-08T00:00:00.000Z',
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(
          container.read(botsProvider).tasksForBot('bot_r8_del'),
          isEmpty,
          reason:
              'R9-P2-11: live bot.task.changed for a deleted Bot must be ignored',
        );
        expect(
          container.read(botsProvider).routinesByBot.containsKey('bot_r8_del'),
          isFalse,
          reason:
              'R10-P2-8: live bot.routineRun.changed for a deleted Bot must be ignored',
        );

        // R10-P2-9: `handleDeviceRevoked` must transition `linkStatus` out of
        // `ready` BEFORE closing RPC so an in-flight `respondApproval` never
        // writes a spurious disconnected errorMessage into `ApprovalState`.
        respond2Gate = Completer<void>();
        final revokedRespondFut = approvalNotifier.respondApproval(
          requestId: 'req_r9_hydrated',
          decision: ApprovalDecision.allowOnce,
        );
        await Future<void>.delayed(const Duration(milliseconds: 20));
        await container
            .read(connectionProvider.notifier)
            .handleDeviceRevoked(hostId);
        await revokedRespondFut;
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(
          container.read(approvalProvider).errorMessage,
          isNull,
          reason:
              'R10-P2-9: handleDeviceRevoked must transition linkStatus before closing RPC so in-flight respondApproval does not write a spurious errorMessage',
        );
        expect(container.read(approvalProvider).submittingIds, isEmpty);
        respond2Gate.complete();
        respondGate.complete();
      },
    );

    test(
      'R11-P2: _promoteDriverToActive leaves ready before teardown and resets on cancel, and BotInboxConnections prunes/guards deleted Bots',
      () async {
        final store = InMemorySecureStore();
        final keyA = await testHostKeyPair(seedByte: 111);
        final hostA = await keyA.fingerprintHex();
        final keyB = await testHostKeyPair(seedByte: 112);
        final keyAux = await testHostKeyPair(seedByte: 113);
        final hostAux = await keyAux.fingerprintHex();

        final closeAGate = Completer<void>();
        final respondAGate = Completer<void>();
        final rpcA = FakeRpcTransport();
        rpcA.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostA,
                  hostName: '主主机 A',
                  protocolVersion: 1,
                  runtime: 'pigcode-host 0.1.0',
                  activeRuns: 0,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                const BotListResult(
                  bots: <BotSummary>[],
                  estop: BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            case RpcMethods.botConnectorPairingList:
              t.respondSuccess(
                req.id,
                const BotConnectorPairingListResult(
                  requests: <BotConnectorPairingSummary>[],
                ).toJson(),
              );
            case RpcMethods.botChannelList:
              t.respondSuccess(
                req.id,
                const BotChannelListResult(
                  channels: <BotChannelSummary>[],
                ).toJson(),
              );
            case RpcMethods.runRespondApproval:
              respondAGate.future.then((_) {
                if (!t.isClosed) {
                  t.respondSuccess(
                    req.id,
                    const RunRespondApprovalResult(
                      state: RequestActionState.applied,
                    ).toJson(),
                  );
                }
              });
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'Unused',
              );
          }
        };

        var includeDeletedBot = true;
        final botAlive = BotSummary(
          id: 'bot_r11_alive',
          hostId: hostAux,
          slug: 'alive',
          name: '在线助手',
          title: 'Alive',
          description: '',
          avatar: const BotAvatarConfig(),
          defaultAgentId: 'claude',
          homeThreadId: 'th_r11_alive',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 0,
          activeTaskCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: '2026-12-09T10:00:00.000Z',
        );
        final botDeleted = BotSummary(
          id: 'bot_r11_del',
          hostId: hostAux,
          slug: 'deleted',
          name: '待删助手',
          title: 'Deleted',
          description: '',
          avatar: const BotAvatarConfig(),
          defaultAgentId: 'claude',
          homeThreadId: 'th_r11_del',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 0,
          activeTaskCount: 1,
          mainUnread: false,
          sideUnreadDot: true,
          updatedAt: '2026-12-09T10:00:00.000Z',
        );

        FakeRpcTransport buildAuxTransport() {
          final rpc = FakeRpcTransport();
          rpc.onRequest = (req, t) {
            switch (req.method) {
              case RpcMethods.hostStatus:
                t.respondSuccess(
                  req.id,
                  HostStatusResult(
                    hostId: hostAux,
                    hostName: '辅助主机',
                    protocolVersion: 1,
                    runtime: 'pigcode-host 0.1.0',
                    activeRuns: 0,
                    pendingRequests: 0,
                  ).toJson(),
                );
              case RpcMethods.botList:
                t.respondSuccess(
                  req.id,
                  BotListResult(
                    bots: includeDeletedBot
                        ? <BotSummary>[botAlive, botDeleted]
                        : <BotSummary>[botAlive],
                    estop: const BotEstopStatus(engaged: false),
                  ).toJson(),
                );
              case RpcMethods.botItemList:
                t.respondSuccess(
                  req.id,
                  const BotItemListResult(items: <BotItemSummary>[]).toJson(),
                );
              case RpcMethods.botTaskList:
                final botId =
                    (req.params as Map<String, Object?>)['botId'] as String;
                t.respondSuccess(
                  req.id,
                  BotTaskListResult(
                    tasks: botId == botDeleted.id
                        ? <BotTaskSummary>[
                            BotTaskSummary(
                              threadId: 'th_r11_del_side',
                              botId: botDeleted.id,
                              hostId: hostAux,
                              title: '待删侧栏任务',
                              state: BotTaskState.running,
                              unread: true,
                              updatedAt: '2026-12-09T10:00:00.000Z',
                            ),
                          ]
                        : const <BotTaskSummary>[],
                  ).toJson(),
                );
              case RpcMethods.botRoutineList:
                t.respondSuccess(
                  req.id,
                  BotRoutineListResult(
                    routines: <BotRoutineSummary>[
                      BotRoutineSummary(
                        id: 'rt_r11_del',
                        botId: botDeleted.id,
                        hostId: hostAux,
                        name: '待删定时任务',
                        enabled: true,
                        triggerKind: BotRoutineTriggerKind.cron,
                        scheduleSpec: '0 9 * * *',
                        timezone: 'Asia/Shanghai',
                        sessionMode: BotRoutineSessionMode.isolated,
                        prompt: 'check',
                        missedRunPolicy: BotRoutineMissedPolicy.skip,
                        consecutiveFailures: 0,
                        updatedAt: '2026-12-09T10:00:00.000Z',
                      ),
                    ],
                    recentRuns: const <BotRoutineRunSummary>[],
                  ).toJson(),
                );
              case RpcMethods.botLearningList:
                final botId =
                    (req.params as Map<String, Object?>)['botId'] as String;
                t.respondSuccess(
                  req.id,
                  BotLearningListResult(
                    proposals: botId == botDeleted.id
                        ? <BotLearningProposal>[
                            BotLearningProposal(
                              id: 'lrn_r11_del',
                              botId: botDeleted.id,
                              hostId: hostAux,
                              kind: BotLearningKind.memoryAdd,
                              status: BotLearningStatus.pending,
                              title: '待删记忆建议',
                              targetDoc: 'MEMORY.md',
                              summary: 'summary',
                              proposedText: 'rule',
                              factHash: 'hash_r11_del',
                              createdAt: '2026-12-09T10:00:00.000Z',
                              updatedAt: '2026-12-09T10:00:00.000Z',
                            ),
                          ]
                        : const <BotLearningProposal>[],
                    forgottenCount: 0,
                  ).toJson(),
                );
              case RpcMethods.botConnectorPairingList:
                t.respondSuccess(
                  req.id,
                  const BotConnectorPairingListResult(
                    requests: <BotConnectorPairingSummary>[],
                  ).toJson(),
                );
              case RpcMethods.botChannelList:
                t.respondSuccess(
                  req.id,
                  const BotChannelListResult(
                    channels: <BotChannelSummary>[],
                  ).toJson(),
                );
              default:
                t.respondFailure(
                  req.id,
                  code: ErrorCode.methodNotFound,
                  message: 'Unused',
                );
            }
          };
          return rpc;
        }

        FakeRpcTransport? rpcAuxInbox;
        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (index) {
            switch (index) {
              case 0:
                // connectToHost(hostAux) primary
                return FakeHostConnectionDriver(transport: buildAuxTransport());
              case 1:
                // botsInboxProvider aux link for hostA while hostAux is primary
                return FakeHostConnectionDriver(transport: FakeRpcTransport());
              case 2:
                // botsInboxProvider aux link for hostAux when activeHostId switches to hostA
                rpcAuxInbox = buildAuxTransport();
                return FakeHostConnectionDriver(transport: rpcAuxInbox!);
              case 3:
                // connectToHost(hostA) primary (after tearing down hostAux)
                return FakeHostConnectionDriver(
                  transport: rpcA,
                  closeGate: closeAGate,
                );
              default:
                // pairWithPayload(hostB) driver
                return FakeHostConnectionDriver(transport: FakeRpcTransport());
            }
          },
        );

        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostA,
              hostName: '主主机 A',
              hostPublicKey: keyA.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-a',
            );
        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostAux,
              hostName: '辅助主机',
              hostPublicKey: keyAux.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-aux',
            );

        // Connect to hostAux first and load bot_r11_del details so its
        // tasksByBot, routinesByBot, and learningsByBot are cached when
        // switching primary to hostA.
        container.read(botsProvider);
        container.read(approvalProvider);
        await container
            .read(connectionProvider.notifier)
            .connectToHost(hostAux);
        await Future<void>.delayed(const Duration(milliseconds: 50));
        await container
            .read(botsProvider.notifier)
            .loadBotDetails('bot_r11_del');
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(
          container.read(botsProvider).routinesByBot.containsKey('bot_r11_del'),
          isTrue,
        );

        // Subscribe botsInboxProvider while hostAux is still primary so
        // `_cachePreviousPrimary` preserves hostAux's snapshot on switch.
        final inboxSub = container.listen(botsInboxProvider, (_, _) {});
        addTearDown(inboxSub.close);
        await Future<void>.delayed(const Duration(milliseconds: 50));

        // Now switch primary to hostA (using driverA with closeAGate) and let
        // hostAux connect as an auxiliary inbox host.
        await container.read(connectionProvider.notifier).connectToHost(hostA);
        await Future<void>.delayed(const Duration(milliseconds: 80));
        expect(rpcAuxInbox, isNotNull);

        final auxBefore = container
            .read(botsInboxProvider)
            .firstWhere((e) => e.profile.hostId == hostAux);
        expect(auxBefore.bots.tasksByBot.containsKey('bot_r11_del'), isTrue);
        expect(auxBefore.bots.routinesByBot.containsKey('bot_r11_del'), isTrue);
        expect(
          auxBefore.bots.learningsByBot.containsKey('bot_r11_del'),
          isTrue,
        );

        // R11 Mobile P2-2: Full refresh after bot_r11_del is removed must prune
        // tasksByBot, routinesByBot, and learningsByBot, and subsequent orphan
        // bot.item.changed / bot.learning.changed pushes must be ignored.
        includeDeletedBot = false;
        await container.read(botInboxConnectionsProvider.notifier).refresh();
        await Future<void>.delayed(const Duration(milliseconds: 60));
        final auxAfterPrune = container
            .read(botsInboxProvider)
            .firstWhere((e) => e.profile.hostId == hostAux);
        expect(
          auxAfterPrune.bots.tasksByBot.containsKey('bot_r11_del'),
          isFalse,
        );
        expect(
          auxAfterPrune.bots.routinesByBot.containsKey('bot_r11_del'),
          isFalse,
        );
        expect(
          auxAfterPrune.bots.learningsByBot.containsKey('bot_r11_del'),
          isFalse,
        );

        rpcAuxInbox!.deliverNotification(
          RpcNotifications.botItemChanged,
          BotItemChangedParams(
            item: BotItemSummary(
              id: 'item_r11_orphan',
              botId: 'bot_r11_del',
              hostId: hostAux,
              number: 99,
              title: '孤儿待办',
              description: 'desc',
              status: BotItemStatus.needsYou,
              source: 'routine',
              version: 1,
              createdAt: '2026-12-09T10:00:00.000Z',
              updatedAt: '2026-12-09T10:00:00.000Z',
            ),
          ).toJson(),
        );
        rpcAuxInbox!.deliverNotification(
          RpcNotifications.botLearningChanged,
          BotLearningChangedParams(
            proposal: BotLearningProposal(
              id: 'lrn_r11_orphan',
              botId: 'bot_r11_del',
              hostId: hostAux,
              kind: BotLearningKind.memoryAdd,
              status: BotLearningStatus.pending,
              title: '孤儿记忆',
              targetDoc: 'MEMORY.md',
              summary: 'summary',
              proposedText: 'rule',
              factHash: 'hash_r11_orphan',
              createdAt: '2026-12-09T10:00:00.000Z',
              updatedAt: '2026-12-09T10:00:00.000Z',
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 20));
        final auxAfterOrphans = container
            .read(botsInboxProvider)
            .firstWhere((e) => e.profile.hostId == hostAux);
        expect(
          auxAfterOrphans.bots.items.where((i) => i.botId == 'bot_r11_del'),
          isEmpty,
        );
        expect(
          auxAfterOrphans.bots.learningsByBot.containsKey('bot_r11_del'),
          isFalse,
        );

        // R11 Mobile P2-1: Pairing promotion must leave `ready` BEFORE tearing
        // down the old RPC and transition to `disconnected` if cancelled during
        // teardown.
        final approvalNotifier = container.read(approvalProvider.notifier);
        approvalNotifier.hydrateFromThreadEvents('th_a', const <ThreadEvent>[
          ThreadEvent(
            seq: 1,
            threadId: 'th_a',
            runId: 'run_a',
            createdAt: '2026-12-09T10:00:00.000Z',
            payload: ThreadEventPayloadApprovalRequested(
              requestId: 'req_r11_promote',
              approval: ApprovalPayload(
                toolName: 'Bash',
                command: 'echo ok',
                allowsSessionGrant: false,
              ),
            ),
          ),
        ]);
        final pendingRespondFut = approvalNotifier.respondApproval(
          requestId: 'req_r11_promote',
          decision: ApprovalDecision.allowOnce,
        );
        await Future<void>.delayed(const Duration(milliseconds: 20));

        final pairPayload = MobilePairPayload(
          version: 1,
          relayUrl: 'wss://relay.example.com/ws/v1/connect',
          relayToken: 'tok-b',
          hostKey: keyB.publicKeyBase64Url,
          secret: 'pair-secret-r11',
          expiresAt: fixedTestNow.millisecondsSinceEpoch + 300000,
          hostName: '新主机 B',
        );
        final pairFut = container
            .read(connectionProvider.notifier)
            .pairWithPayload(pairPayload);
        await Future<void>.delayed(const Duration(milliseconds: 30));

        // While driverA.close() is paused on closeAGate, linkStatus must
        // already be `connecting` (NOT `ready`).
        expect(
          container.read(connectionProvider).linkStatus,
          equals(SecureLinkStatus.connecting),
        );

        // Cancelling pairing mid-teardown must leave connection in
        // `disconnected` (never stuck in `ready` with null driver) and must not
        // write a spurious disconnected error into ApprovalState.
        final cancelFut = container
            .read(connectionProvider.notifier)
            .cancelPairing();
        closeAGate.complete();
        await pairFut;
        await cancelFut;
        await pendingRespondFut;
        await Future<void>.delayed(const Duration(milliseconds: 20));

        expect(
          container.read(connectionProvider).linkStatus,
          equals(SecureLinkStatus.disconnected),
        );
        expect(container.read(connectionProvider.notifier).rpcClient, isNull);
        expect(container.read(approvalProvider).errorMessage, isNull);
        respondAGate.complete();
      },
    );

    testWidgets(
      'PR6 P2-3, P2-5, P2-7: Mobile archived topics, disjoint reconnect + seq order, and Shared/Auto Worktree mode',
      (WidgetTester tester) async {
        final hostKey = await testHostKeyPair(seedByte: 91);
        final hostId = await hostKey.fingerprintHex();
        final store = InMemorySecureStore();

        final botShared = BotSummary(
          id: 'bot_shared_wt',
          hostId: hostId,
          slug: 'shared-bot',
          name: '共享目录助手',
          title: 'Shared Bot',
          description: '',
          avatar: const BotAvatarConfig(),
          defaultAgentId: 'opencode',
          homeThreadId: 'th_home_v2',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 0,
          activeTaskCount: 1,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: '2026-12-11T00:00:00.000Z',
        );
        var currentWorktreeMode = BotCodeWorktreeMode.shared;
        BotDetail currentBotDetail() => BotDetail(
          summary: botShared,
          externalActionPolicy: BotExternalActionPolicy.ask,
          unattendedPolicy: BotUnattendedPolicy.parkNeedsYou,
          codeTaskWorktreeMode: currentWorktreeMode,
          maxConcurrentTasks: 2,
          memoryMode: BotMemoryMode.review,
          notifyPolicy: const BotNotifyPolicy(),
          createdAt: '2026-12-10T00:00:00.000Z',
        );

        const gitProject = ProjectSummary(
          id: 'proj_git_1',
          name: 'Git App',
          rootPath: '/repo/git-app',
          isGit: true,
          createdAt: '2026-12-10T00:00:00.000Z',
        );
        const chId = 'chn_pr6_disjoint';
        final all200 = <BotChannelMessage>[
          for (var i = 1; i <= 200; i++)
            BotChannelMessage(
              id: 'cmsg_${(9999 - i).toString().padLeft(4, '0')}',
              channelId: chId,
              hostId: hostId,
              authorKind: BotChannelAuthorKind.user,
              authorName: '你',
              text: 'msg #$i',
              handoffDepth: 0,
              seq: i,
              createdAt: '2026-12-11T00:00:00.000Z',
            ),
        ];

        var taskListIncludedArchived = false;
        var channelFetchCall = 0;
        final submittedUseWorktree = <bool?>[];

        final transport = FakeRpcTransport();
        transport.onRequest = (req, t) {
          final paramsMap = req.params is Map<String, Object?>
              ? req.params! as Map<String, Object?>
              : const <String, Object?>{};
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '测试 Mac',
                  protocolVersion: ProtocolConstants.protocolVersion,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.projectList:
              t.respondSuccess(
                req.id,
                const ProjectListResult(
                  projects: <ProjectSummary>[gitProject],
                ).toJson(),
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
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                BotListResult(
                  bots: <BotSummary>[botShared],
                  estop: const BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botGet:
              t.respondSuccess(
                req.id,
                BotGetResult(bot: currentBotDetail()).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            case RpcMethods.botConnectorPairingList:
              t.respondSuccess(
                req.id,
                const BotConnectorPairingListResult(
                  requests: <BotConnectorPairingSummary>[],
                ).toJson(),
              );
            case RpcMethods.botChannelList:
              t.respondSuccess(
                req.id,
                BotChannelListResult(
                  channels: <BotChannelSummary>[
                    BotChannelSummary(
                      id: chId,
                      hostId: hostId,
                      name: '断页回归频道',
                      topic: '',
                      memberBotIds: <BotId>[botShared.id],
                      messageCount: 200,
                      createdAt: '2026-12-11T00:00:00.000Z',
                      updatedAt: '2026-12-11T00:00:00.000Z',
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.botChannelMessages:
              final before = paramsMap['beforeMessageId'] as String?;
              if (before == null) {
                channelFetchCall += 1;
                if (channelFetchCall == 1) {
                  // Initial cache: 1..=50 (no more older).
                  t.respondSuccess(
                    req.id,
                    BotChannelMessagesResult(
                      messages: all200.sublist(0, 50),
                      hasMore: false,
                      nextBeforeMessageId: null,
                    ).toJson(),
                  );
                } else {
                  // Reconnect after 150 offline msgs: latest 100 (101..=200).
                  t.respondSuccess(
                    req.id,
                    BotChannelMessagesResult(
                      messages: all200.sublist(100, 200),
                      hasMore: true,
                      nextBeforeMessageId: all200[100].id,
                    ).toJson(),
                  );
                }
              } else {
                // Older page before #101 -> 1..=100.
                t.respondSuccess(
                  req.id,
                  BotChannelMessagesResult(
                    messages: all200.sublist(0, 100),
                    hasMore: false,
                    nextBeforeMessageId: null,
                  ).toJson(),
                );
              }
            case RpcMethods.botTaskList:
              taskListIncludedArchived = paramsMap['includeArchived'] == true;
              t.respondSuccess(
                req.id,
                BotTaskListResult(
                  tasks: <BotTaskSummary>[
                    BotTaskSummary(
                      threadId: 'th_side_active_1',
                      botId: botShared.id,
                      hostId: hostId,
                      title: '活跃侧线程',
                      state: BotTaskState.idle,
                      unread: false,
                      updatedAt: '2026-12-11T00:05:00.000Z',
                    ),
                    BotTaskSummary(
                      threadId: 'th_old_home_topic',
                      botId: botShared.id,
                      hostId: hostId,
                      title: '历史话题 · 上次排查',
                      state: BotTaskState.archived,
                      isArchivedTopic: true,
                      unread: false,
                      updatedAt: '2026-12-11T00:01:00.000Z',
                    ),
                    BotTaskSummary(
                      threadId: 'th_old_side_archived',
                      botId: botShared.id,
                      hostId: hostId,
                      title: '已归档侧任务',
                      state: BotTaskState.archived,
                      isArchivedTopic: false,
                      unread: false,
                      updatedAt: '2026-12-11T00:02:00.000Z',
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.botRoutineList:
              t.respondSuccess(
                req.id,
                const BotRoutineListResult(
                  routines: <BotRoutineSummary>[],
                  recentRuns: <BotRoutineRunSummary>[],
                ).toJson(),
              );
            case RpcMethods.botLearningList:
              t.respondSuccess(
                req.id,
                const BotLearningListResult(
                  proposals: <BotLearningProposal>[],
                  forgottenCount: 0,
                ).toJson(),
              );
            case RpcMethods.botTaskCreate:
              submittedUseWorktree.add(paramsMap['useWorktree'] as bool?);
              t.respondSuccess(
                req.id,
                BotTaskCreateResult(
                  task: BotTaskSummary(
                    threadId: 'th_created_${submittedUseWorktree.length}',
                    botId: botShared.id,
                    hostId: hostId,
                    title: paramsMap['title'] as String? ?? '新任务',
                    state: BotTaskState.running,
                    projectId: gitProject.id,
                    unread: false,
                    updatedAt: '2026-12-11T00:10:00.000Z',
                  ),
                ).toJson(),
              );
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused: ${req.method}',
              );
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(transport: transport),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              secureStoreProvider.overrideWithValue(store),
              connectionDriverFactoryProvider.overrideWithValue(factory),
              clockProvider.overrideWithValue(() => fixedTestNow),
            ],
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: BotDetailPage(botId: botShared.id, hostId: hostId),
            ),
          ),
        );

        final container = ProviderScope.containerOf(
          tester.element(find.byType(BotDetailPage)),
        );
        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '测试 Mac',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-pr6',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await container.read(sidebarProvider.notifier).refresh();
        await container
            .read(botsProvider.notifier)
            .loadBotDetails(botShared.id);
        await tester.pumpAndSettle();

        // P2-3: `bot.task.list` requested `includeArchived: true` and UI shows both sections.
        expect(taskListIncludedArchived, isTrue);
        expect(find.text('历史话题与已归档'), findsOneWidget);
        expect(find.text('历史主话题（点按只读回访）'), findsOneWidget);
        expect(find.text('历史主话题'), findsOneWidget);
        expect(find.text('历史话题 · 上次排查'), findsOneWidget);
        expect(find.text('已归档侧线程'), findsOneWidget);
        expect(find.text('已归档侧任务'), findsOneWidget);

        // P2-5: Disjoint reconnect gap (50 cached + 150 offline) & same-ms `seq` order!
        final botsNotifier = container.read(botsProvider.notifier);
        await botsNotifier.loadChannelMessages(chId);
        expect(container.read(botsProvider).channelMessages(chId).length, 50);
        expect(container.read(botsProvider).channelHasMore(chId), isFalse);

        // Reconnect returns 101..=200 (disjoint from 1..=50) -> resets to 100 latest + cursor #101.
        await botsNotifier.loadChannelMessages(chId);
        expect(container.read(botsProvider).channelMessages(chId).length, 100);
        expect(container.read(botsProvider).channelHasMore(chId), isTrue);
        expect(
          container.read(botsProvider).channelNextBeforeMessageId(chId),
          equals(all200[100].id),
        );

        // Load older recovers ALL 200 contiguous in strict Host `seq` order despite reverse IDs!
        await botsNotifier.loadOlderChannelMessages(chId);
        final recovered = container.read(botsProvider).channelMessages(chId);
        expect(recovered.length, 200);
        for (var i = 0; i < 200; i++) {
          expect(recovered[i].seq, equals(i + 1));
        }

        // P2-7 (Shared): Selecting a Git project on a `BotCodeWorktreeMode.shared` Bot defaults
        // `_useWorktree` to `false` (respecting the Bot's Shared policy!).
        await tester.tap(
          find.byKey(ValueKey<String>('bot-detail-new-task-${botShared.id}')),
        );
        await tester.pumpAndSettle();
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-title-input')),
          '共享目录代码任务',
        );
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-prompt-input')),
          '直接修改共享工作区',
        );
        await tester.tap(find.byType(DropdownButtonFormField<ProjectId?>));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Git App').last);
        await tester.pumpAndSettle();

        final sharedSwitch = tester.widget<SwitchListTile>(
          find.byType(SwitchListTile),
        );
        expect(
          sharedSwitch.value,
          isFalse,
          reason:
              'P2-7: Bot with codeTaskWorktreeMode=Shared must default Worktree toggle to false on Git project',
        );
        await tester.tap(
          find.byKey(const ValueKey<String>('create-side-task-submit-button')),
        );
        await tester.pumpAndSettle();
        expect(submittedUseWorktree, equals(<bool?>[null]));

        // Pop pushed ThreadPage back to BotDetailPage, switch Bot policy to Auto, reload detail,
        // and confirm selecting a Git project now defaults `_useWorktree` to `true`.
        Navigator.of(tester.element(find.byType(Scaffold))).pop();
        await tester.pumpAndSettle();
        currentWorktreeMode = BotCodeWorktreeMode.auto;
        await botsNotifier.loadBotDetails(botShared.id);
        await tester.pumpAndSettle();

        await tester.tap(
          find.byKey(ValueKey<String>('bot-detail-new-task-${botShared.id}')),
        );
        await tester.pumpAndSettle();
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-title-input')),
          '自动隔离代码任务',
        );
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-prompt-input')),
          '在独立 worktree 修改代码',
        );
        await tester.tap(find.byType(DropdownButtonFormField<ProjectId?>));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Git App').last);
        await tester.pumpAndSettle();

        final autoSwitch = tester.widget<SwitchListTile>(
          find.byType(SwitchListTile),
        );
        expect(
          autoSwitch.value,
          isTrue,
          reason:
              'P2-7: Bot with codeTaskWorktreeMode=Auto must default Worktree toggle to true on Git project',
        );
        // The Host policy changes while the sheet still shows the cached Auto setting.
        currentWorktreeMode = BotCodeWorktreeMode.shared;
        await tester.tap(
          find.byKey(const ValueKey<String>('create-side-task-submit-button')),
        );
        await tester.pumpAndSettle();
        expect(submittedUseWorktree, equals(<bool?>[null, null]));
      },
    );

    testWidgets(
      'a509a06 retest P2-1 & P2-3: archived main topic is read-only until restored, and unloaded/failed bot.get never submits guessed useWorktree=true',
      (WidgetTester tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 118);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final nowIso = fixedTestNow.toIso8601String();

        final botShared = BotSummary(
          id: 'bot_retest_shared',
          hostId: hostId,
          slug: 'retest-shared',
          name: '复测共享策略 Bot',
          title: 'Shared Bot',
          description: '验证历史主话题只读与 Worktree 延迟/失败策略',
          avatar: const BotAvatarConfig(),
          defaultAgentId: 'claude',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 0,
          activeTaskCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          homeThreadId: 'th_retest_home_v2',
          updatedAt: nowIso,
        );
        const gitProject = ProjectSummary(
          id: 'proj_retest_git',
          name: 'Git Repo',
          rootPath: '/repo/git',
          isGit: true,
          createdAt: '2026-12-10T00:00:00.000Z',
        );
        var archivedTopicState = BotTaskState.archived;
        const directArchivedThread = 'th_bot_opened_from_notification';
        String? directSubscribeRequest;
        const archivedTopicFlag = true;
        final submittedUseWorktree = <bool?>[];
        final restoreCalls = <Map<String, Object?>>[];

        // Modes for `bot.get`: 'hold' (delayed), 'fail' (error), 'shared' (loaded).
        var botGetMode = 'hold';
        final heldBotGetReqIds = <String>[];

        void respondBotGetShared(String reqId) {
          transport.respondSuccess(
            reqId,
            BotGetResult(
              bot: BotDetail(
                summary: botShared,
                linkedProjectIds: <ProjectId>[gitProject.id],
                externalActionPolicy: BotExternalActionPolicy.ask,
                unattendedPolicy: BotUnattendedPolicy.failClosed,
                codeTaskWorktreeMode: BotCodeWorktreeMode.shared,
                maxConcurrentTasks: 2,
                memoryMode: BotMemoryMode.review,
                notifyPolicy: const BotNotifyPolicy(),
                createdAt: nowIso,
              ),
            ).toJson(),
          );
        }

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '本地主机',
                  protocolVersion: ProtocolConstants.protocolVersion,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.projectList:
              t.respondSuccess(
                req.id,
                const ProjectListResult(
                  projects: <ProjectSummary>[gitProject],
                ).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                const ThreadListResult(threads: <ThreadSummary>[]).toJson(),
              );
            case RpcMethods.threadDraftOptions:
              t.respondSuccess(req.id, buildTestDraftOptions().toJson());
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                BotListResult(
                  bots: <BotSummary>[botShared],
                  estop: const BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            case RpcMethods.botConnectorPairingList:
              t.respondSuccess(
                req.id,
                const BotConnectorPairingListResult(
                  requests: <BotConnectorPairingSummary>[],
                ).toJson(),
              );
            case RpcMethods.botChannelList:
              t.respondSuccess(
                req.id,
                const BotChannelListResult(
                  channels: <BotChannelSummary>[],
                ).toJson(),
              );
            case RpcMethods.botLearningList:
              t.respondSuccess(
                req.id,
                const BotLearningListResult(
                  proposals: <BotLearningProposal>[],
                  forgottenCount: 0,
                ).toJson(),
              );
            case RpcMethods.botGet:
              if (botGetMode == 'hold') {
                heldBotGetReqIds.add(req.id);
              } else if (botGetMode == 'fail') {
                t.respondFailure(
                  req.id,
                  code: ErrorCode.internalError,
                  message: 'bot.get 暂时不可用',
                );
              } else {
                respondBotGetShared(req.id);
              }
            case RpcMethods.botTaskList:
              t.respondSuccess(
                req.id,
                BotTaskListResult(
                  tasks: <BotTaskSummary>[
                    BotTaskSummary(
                      threadId: 'th_bot_legacy_qa_main_old',
                      botId: botShared.id,
                      hostId: hostId,
                      title: 'QA-MAIN-OLD',
                      state: archivedTopicState,
                      isArchivedTopic: archivedTopicFlag,
                      unread: false,
                      updatedAt: nowIso,
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.botRoutineList:
              t.respondSuccess(
                req.id,
                const BotRoutineListResult(
                  routines: <BotRoutineSummary>[],
                  recentRuns: <BotRoutineRunSummary>[],
                ).toJson(),
              );
            case RpcMethods.botTaskArchive:
              final p = req.params! as Map<String, Object?>;
              restoreCalls.add(p);
              final archived = p['archived'] as bool? ?? true;
              archivedTopicState = archived
                  ? BotTaskState.archived
                  : BotTaskState.idle;
              t.respondSuccess(
                req.id,
                BotTaskArchiveResult(
                  task: BotTaskSummary(
                    threadId: 'th_bot_legacy_qa_main_old',
                    botId: botShared.id,
                    hostId: hostId,
                    title: 'QA-MAIN-OLD',
                    state: archivedTopicState,
                    isArchivedTopic: archivedTopicFlag,
                    unread: false,
                    updatedAt: nowIso,
                  ),
                ).toJson(),
              );
            case RpcMethods.botTaskCreate:
              final p = req.params! as Map<String, Object?>;
              submittedUseWorktree.add(p['useWorktree'] as bool?);
              t.respondSuccess(
                req.id,
                BotTaskCreateResult(
                  task: BotTaskSummary(
                    threadId: 'th_side_${submittedUseWorktree.length}',
                    botId: botShared.id,
                    hostId: hostId,
                    title: p['title'] as String? ?? '侧线程',
                    state: BotTaskState.running,
                    projectId: p['projectId'] as String?,
                    unread: false,
                    updatedAt: nowIso,
                  ),
                ).toJson(),
              );
            case RpcMethods.threadSubscribe:
              final params = ThreadSubscribeParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              if (params.threadId == directArchivedThread) {
                directSubscribeRequest = req.id;
                break;
              }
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
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'unused: ${req.method}',
              );
          }
        };

        final driver = FakeHostConnectionDriver(transport: transport);
        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => driver,
        );
        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '本地主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-retest',
            );
        container.read(sidebarProvider);
        container.read(botsProvider);
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: BotDetailPage(botId: botShared.id),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // A cold notification opens a thread without any cached summary or Bot task metadata.
        final detailNavigator = Navigator.of(
          tester.element(find.byType(BotDetailPage)),
        );
        unawaited(
          detailNavigator.push<void>(
            MaterialPageRoute<void>(
              builder: (_) => const ThreadPage(
                threadId: directArchivedThread,
                verifyThreadState: true,
              ),
            ),
          ),
        );
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 400));
        expect(directSubscribeRequest, isNotNull);
        expect(
          find.byKey(const ValueKey<String>('thread-composer-input')),
          findsNothing,
        );
        final archivedSummary = buildTestThread(
          id: directArchivedThread,
          hostId: hostId,
          projectId: 'proj-retest',
          title: '从通知打开的历史',
          archived: true,
        );
        transport.deliverNotification(
          RpcNotifications.threadChanged,
          ThreadChangedParams(thread: archivedSummary).toJson(),
        );
        await tester.pump();
        transport.respondSuccess(
          directSubscribeRequest!,
          ThreadSubscribeResult(
            events: const <ThreadEvent>[],
            latestSeq: 0,
            hasMore: false,
            thread: ThreadSummary.fromJson({
              ...archivedSummary.toJson(),
              'archived': false,
            }),
          ).toJson(),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('thread-archived-readonly-banner')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('thread-composer-input')),
          findsNothing,
        );
        detailNavigator.pop();
        await tester.pumpAndSettle();

        // -----------------------------------------------------------------
        // P2-1 Mobile: Archived main topic `QA-MAIN-OLD` opens strictly
        // read-only (no composer / no send button) until explicitly restored!
        // -----------------------------------------------------------------
        final archivedExpansion = find.text('历史话题与已归档');
        await tester.scrollUntilVisible(archivedExpansion, 200);
        await tester.tap(archivedExpansion);
        await tester.pumpAndSettle();
        expect(find.text('历史主话题（点按只读回访）'), findsOneWidget);
        await tester.tap(find.text('QA-MAIN-OLD'));
        await tester.pumpAndSettle();

        final renamed = BotTaskSummary(
          threadId: 'th_bot_legacy_qa_main_old',
          botId: botShared.id,
          hostId: hostId,
          title: '模型生成的话题名',
          state: archivedTopicState,
          isArchivedTopic: true,
          hasConversation: true,
          unread: false,
          updatedAt: nowIso,
        );
        transport.deliverNotification(
          RpcNotifications.botTaskChanged,
          BotTaskChangedParams(task: renamed).toJson(),
        );
        await tester.pumpAndSettle();
        expect(
          find.descendant(
            of: find.byType(AppBar),
            matching: find.text('模型生成的话题名'),
          ),
          findsOneWidget,
        );

        expect(
          find.byKey(const ValueKey<String>('thread-archived-readonly-banner')),
          findsOneWidget,
          reason:
              'P2-1: archived main topic must display read-only banner on entry',
        );
        expect(
          find.byKey(const ValueKey<String>('thread-composer-input')),
          findsNothing,
          reason:
              'P2-1: archived main topic must NOT render an editable composer before restore',
        );
        expect(
          find.byKey(const ValueKey<String>('thread-send-button')),
          findsNothing,
        );

        // Tap explicit restore button -> calls bot.task.archive(archived: false) and unlocks composer!
        await tester.tap(
          find.byKey(const ValueKey<String>('thread-archived-restore-button')),
        );
        await tester.pumpAndSettle();
        expect(restoreCalls, hasLength(1));
        expect(restoreCalls.first['archived'], isFalse);
        expect(
          find.byKey(const ValueKey<String>('thread-archived-readonly-banner')),
          findsNothing,
          reason: 'P2-1: restoring topic must clear read-only banner',
        );
        expect(
          find.byKey(const ValueKey<String>('thread-composer-input')),
          findsOneWidget,
          reason: 'P2-1: composer must appear only after explicit restore',
        );

        // Return to BotDetailPage for P2-3 Worktree checks.
        Navigator.of(tester.element(find.byType(Scaffold))).pop();
        await tester.pumpAndSettle();

        // -----------------------------------------------------------------
        // P2-3 Case A: Delayed `bot.get` (still in-flight!) on Shared Bot:
        // must NOT guess `useWorktree: true`; submits `useWorktree: null`!
        // -----------------------------------------------------------------
        await tester.scrollUntilVisible(
          find.byKey(ValueKey<String>('bot-detail-new-task-${botShared.id}')),
          -200,
        );
        await tester.tap(
          find.byKey(ValueKey<String>('bot-detail-new-task-${botShared.id}')),
        );
        await tester.pumpAndSettle();
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-title-input')),
          '迟到策略任务',
        );
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-prompt-input')),
          '验证策略未到达时不猜 true',
        );
        await tester.tap(find.byType(DropdownButtonFormField<ProjectId?>));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Git Repo').last);
        await tester.pumpAndSettle();

        expect(
          find.byType(SwitchListTile),
          findsNothing,
          reason:
              'P2-3: must not show guessed Switch(true) while bot.get is pending',
        );
        expect(
          find.byKey(
            const ValueKey<String>('create-side-task-worktree-policy-pending'),
          ),
          findsOneWidget,
        );
        await tester.tap(
          find.byKey(const ValueKey<String>('create-side-task-submit-button')),
        );
        await tester.pumpAndSettle();
        expect(
          submittedUseWorktree,
          equals(<bool?>[null]),
          reason:
              'P2-3: pending bot.get must submit useWorktree=null so Host applies Shared policy',
        );

        // Pop pushed ThreadPage back to BotDetailPage.
        Navigator.of(tester.element(find.byType(Scaffold))).pop();
        await tester.pumpAndSettle();

        // -----------------------------------------------------------------
        // P2-3 Case B: Failed `bot.get` on Shared Bot -> must STILL submit
        // `useWorktree: null` (NEVER `true`), and explicit manual override works!
        // -----------------------------------------------------------------
        botGetMode = 'fail';
        // Fail any previously held `bot.get` requests so loading state clears.
        for (final rid in List<String>.of(heldBotGetReqIds)) {
          transport.respondFailure(
            rid,
            code: ErrorCode.internalError,
            message: 'bot.get failed',
          );
        }
        heldBotGetReqIds.clear();
        await tester.pumpAndSettle();

        await tester.tap(
          find.byKey(ValueKey<String>('bot-detail-new-task-${botShared.id}')),
        );
        await tester.pumpAndSettle();
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-title-input')),
          '失败策略任务',
        );
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-prompt-input')),
          '验证 bot.get 失败时不提交猜测 true',
        );
        await tester.tap(find.byType(DropdownButtonFormField<ProjectId?>));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Git Repo').last);
        await tester.pumpAndSettle();
        expect(find.byType(SwitchListTile), findsNothing);
        await tester.tap(
          find.byKey(const ValueKey<String>('create-side-task-submit-button')),
        );
        await tester.pumpAndSettle();
        expect(
          submittedUseWorktree,
          equals(<bool?>[null, null]),
          reason:
              'P2-3: failed bot.get must submit useWorktree=null (never guessed true)',
        );
        Navigator.of(tester.element(find.byType(Scaffold))).pop();
        await tester.pumpAndSettle();

        // -----------------------------------------------------------------
        // P2-3 Case C: Late `bot.get(shared)` arrives WHILE sheet is already
        // open on a Git project -> reactively flips to Switch(false) + Shared dir!
        // -----------------------------------------------------------------
        botGetMode = 'hold';
        await tester.tap(
          find.byKey(ValueKey<String>('bot-detail-new-task-${botShared.id}')),
        );
        await tester.pumpAndSettle();
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-title-input')),
          '迟到回填策略任务',
        );
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-prompt-input')),
          '等待 bot.get 到达后自动同步 Shared',
        );
        await tester.tap(find.byType(DropdownButtonFormField<ProjectId?>));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Git Repo').last);
        await tester.pumpAndSettle();
        expect(find.byType(SwitchListTile), findsNothing);

        // Now deliver the delayed `bot.get(shared)` response while the sheet stays open!
        for (final rid in List<String>.of(heldBotGetReqIds)) {
          respondBotGetShared(rid);
        }
        heldBotGetReqIds.clear();
        await tester.pumpAndSettle();

        final lateSharedSwitch = tester.widget<SwitchListTile>(
          find.byType(SwitchListTile),
        );
        expect(
          lateSharedSwitch.value,
          isFalse,
          reason:
              'P2-3: delayed bot.get(shared) must reactively sync toggle to false',
        );
        await tester.tap(find.byType(SwitchListTile));
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('create-side-task-submit-button')),
        );
        await tester.pumpAndSettle();
        expect(submittedUseWorktree, equals(<bool?>[null, null, true]));
      },
    );
  });
}
