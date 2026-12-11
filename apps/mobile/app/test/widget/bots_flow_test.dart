import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/app_shell.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/core/apns_bridge.dart';
import 'package:pigcode_mobile/features/bots/bot_channel_page.dart';
import 'package:pigcode_mobile/features/bots/bots_page.dart';
import 'package:pigcode_mobile/features/thread/thread_page.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  group('Bots tab, Needs-You inbox, ESTOP & APNs deep-link widget flows', () {
    testWidgets(
      'shows both Hosts without selecting the second and routes same-ID decisions to their owner',
      (tester) async {
        tester.view.physicalSize = const Size(430, 1050);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        final keyA = await testHostKeyPair(seedByte: 91);
        final keyB = await testHostKeyPair(seedByte: 92);
        final hostA = await keyA.fingerprintHex();
        final hostB = await keyB.fingerprintHex();
        final answeredBy = <HostId>[];
        final snoozedBy = <HostId>[];

        BotItemSummary item(HostId hostId, BotItemId id, String title) {
          return BotItemSummary(
            id: id,
            botId: 'same_both_hosts',
            hostId: hostId,
            number: 1,
            title: title,
            description: '',
            status: BotItemStatus.needsYou,
            source: 'routine',
            version: 1,
            question: BotItemQuestion(
              options: <String>['处理$title'],
              prompt: '',
            ),
            createdAt: fixedTestNow.toIso8601String(),
            updatedAt: fixedTestNow.toIso8601String(),
          );
        }

        FakeRpcTransport transport(
          HostId id,
          String label,
          List<BotItemSummary> items,
        ) {
          final rpc = FakeRpcTransport();
          final bot = BotSummary(
            id: 'same_both_hosts',
            hostId: id,
            slug: 'inbox-bot',
            name: 'Bot $label',
            defaultAgentId: 'mock',
            permissionLevel: BotPermissionLevel.workspace,
            avatar: const BotAvatarConfig(),
            title: '',
            description: '',
            homeThreadId: 'shared-bot-thread',
            activeTaskCount: 0,
            needsYouCount: items.length,
            mainUnread: false,
            sideUnreadDot: false,
            paused: false,
            updatedAt: fixedTestNow.toIso8601String(),
          );
          BotItemSummary update(BotItemId id, Map<String, Object?> changes) {
            final index = items.indexWhere((item) => item.id == id);
            final updated = BotItemSummary.fromJson(<String, Object?>{
              ...items[index].toJson(),
              'version': 2,
              ...changes,
            });
            items[index] = updated;
            return updated;
          }

          rpc.onRequest = (request, sender) {
            switch (request.method) {
              case RpcMethods.hostStatus:
                sender.respondSuccess(
                  request.id,
                  HostStatusResult(
                    hostId: id,
                    hostName: label,
                    protocolVersion: 1,
                    runtime: 'mock',
                    activeRuns: 0,
                    pendingRequests: 0,
                  ).toJson(),
                );
              case RpcMethods.botList:
                sender.respondSuccess(
                  request.id,
                  BotListResult(
                    bots: [bot],
                    estop: const BotEstopStatus(engaged: false),
                  ).toJson(),
                );
              case RpcMethods.botItemList:
                sender.respondSuccess(
                  request.id,
                  BotItemListResult(items: items).toJson(),
                );
              case RpcMethods.botItemAnswer:
                final params = BotItemAnswerParams.fromJson(
                  request.params! as Map<String, Object?>,
                );
                answeredBy.add(id);
                sender.respondSuccess(
                  request.id,
                  BotItemAnswerResult(
                    item: update(params.itemId, {'status': 'working'}),
                  ).toJson(),
                );
              case RpcMethods.botItemSnooze:
                final params = BotItemSnoozeParams.fromJson(
                  request.params! as Map<String, Object?>,
                );
                snoozedBy.add(id);
                sender.respondSuccess(
                  request.id,
                  BotItemSnoozeResult(
                    item: update(params.itemId, {
                      'snoozedUntil': fixedTestNow
                          .add(Duration(minutes: params.snoozeMinutes))
                          .toIso8601String(),
                    }),
                  ).toJson(),
                );
              case RpcMethods.projectList:
                sender.respondSuccess(
                  request.id,
                  const ProjectListResult(projects: []).toJson(),
                );
              case RpcMethods.threadList:
                sender.respondSuccess(
                  request.id,
                  const ThreadListResult(threads: []).toJson(),
                );
              case RpcMethods.threadDraftOptions:
                sender.respondSuccess(
                  request.id,
                  buildTestDraftOptions().toJson(),
                );
              default:
                sender.respondFailure(
                  request.id,
                  code: ErrorCode.methodNotFound,
                  message: 'Unused test RPC',
                );
            }
          };
          return rpc;
        }

        final itemA = item(hostA, 'same_item', '甲主机事项');
        final itemsB = [
          item(hostB, 'same_item', '乙主机事项'),
          item(hostB, 'reminder', '乙主机稍后提醒'),
        ];
        final rpcA = transport(hostA, '甲主机', [itemA]);
        final rpcB = transport(hostB, '乙主机', itemsB);
        final primaryHandshake = Completer<void>();
        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (index) => FakeHostConnectionDriver(
            connectGate: index == 0 ? primaryHandshake : null,
            transport: switch (index) {
              0 => rpcA,
              1 => rpcB,
              _ => transport(hostB, '乙主机', itemsB),
            },
          ),
        );
        final container = ProviderContainer(
          overrides: [
            secureStoreProvider.overrideWithValue(InMemorySecureStore()),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            apnsBridgeProvider.overrideWithValue(FakeApnsPlatformBridge()),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(container.dispose);
        for (final host in [(hostA, keyA, '甲主机'), (hostB, keyB, '乙主机')]) {
          await container
              .read(hostProfilesProvider.notifier)
              .savePairedHost(
                hostId: host.$1,
                hostPublicKey: host.$2.publicKeyBase64Url,
                hostName: host.$3,
                relayUrl: 'wss://relay.example.com/ws/v1/connect',
                relayToken: 'fixture-token',
              );
        }
        final connecting = container
            .read(connectionProvider.notifier)
            .connectToHost(hostA);
        await tester.pump();
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const AppShell(
                autoBootstrap: false,
                initialTab: AppShell.botsTab,
              ),
            ),
          ),
        );
        await tester.pump(const Duration(milliseconds: 100));
        await tester.pump();

        expect(
          container.read(connectionProvider).linkStatus,
          SecureLinkStatus.connecting,
        );
        expect(find.text('乙主机事项'), findsOneWidget);
        primaryHandshake.complete();
        await connecting;
        await tester.pumpAndSettle();

        final tab = find.byKey(const ValueKey<String>('nav-bots-tab'));
        expect(find.text('甲主机事项'), findsOneWidget);
        expect(find.text('乙主机事项'), findsOneWidget);
        expect(
          find.descendant(of: tab, matching: find.text('3')),
          findsOneWidget,
        );
        expect(container.read(connectionProvider).activeHostId, hostA);

        await tester.ensureVisible(find.text('处理乙主机事项'));
        await tester.tap(find.text('处理乙主机事项'));
        await tester.pumpAndSettle();
        expect(answeredBy, [hostB]);
        expect(find.text('甲主机事项'), findsOneWidget);
        expect(find.text('乙主机事项'), findsNothing);
        expect(
          find.descendant(of: tab, matching: find.text('2')),
          findsOneWidget,
        );

        final snooze = find.byKey(
          const ValueKey<String>('bot-item-snooze-15-reminder'),
        );
        await tester.ensureVisible(snooze);
        await tester.tap(snooze);
        await tester.pumpAndSettle();
        expect(snoozedBy, [hostB]);
        expect(find.text('乙主机稍后提醒'), findsNothing);
        expect(container.read(connectionProvider).activeHostId, hostA);

        final incoming = item(hostB, 'incoming', '乙主机新到事项');
        itemsB.add(incoming);
        rpcB.deliverNotification(
          RpcNotifications.botItemChanged,
          BotItemChangedParams(item: incoming).toJson(),
        );
        await tester.pumpAndSettle();
        expect(find.text('乙主机新到事项'), findsOneWidget);
        expect(
          find.descendant(of: tab, matching: find.text('2')),
          findsOneWidget,
        );

        rpcB.deliverNotification(
          RpcNotifications.requestPending,
          RequestPendingParams(
            request: PendingRequestView(
              id: 'remote-approval',
              threadId: 'shared-bot-thread',
              runId: 'remote-run',
              kind: PendingRequestKind.approval,
              createdAt: fixedTestNow.toIso8601String(),
            ),
          ).toJson(),
        );
        await tester.pumpAndSettle();
        expect(find.text('待审批确认'), findsOneWidget);
        expect(
          find.descendant(of: tab, matching: find.text('3')),
          findsOneWidget,
        );

        for (final phase in [
          AppLifecycleState.inactive,
          AppLifecycleState.hidden,
          AppLifecycleState.paused,
        ]) {
          tester.binding.handleAppLifecycleStateChanged(phase);
        }
        expect(factory.createdDrivers[1].closed, isTrue);
        expect(factory.createdDrivers.first.closed, isFalse);
        for (final phase in [
          AppLifecycleState.hidden,
          AppLifecycleState.inactive,
          AppLifecycleState.resumed,
        ]) {
          tester.binding.handleAppLifecycleStateChanged(phase);
        }
        await tester.pumpAndSettle();
        expect(factory.createdDrivers, hasLength(3));
        expect(container.read(connectionProvider).activeHostId, hostA);

        factory.createdDrivers.last.simulateDisconnect();
        await tester.pumpAndSettle();
        expect(find.text('乙主机新到事项'), findsOneWidget);
        await tester.ensureVisible(find.text('处理乙主机新到事项'));
        await tester.tap(find.text('处理乙主机新到事项'));
        await tester.pumpAndSettle();
        expect(answeredBy, [hostB], reason: 'offline snapshot cannot submit');

        await tester.pump(const Duration(seconds: 5));
        await tester.pumpAndSettle();
        expect(factory.createdDrivers, hasLength(4));
        factory.createdDrivers.last.simulateRevoked();
        await tester.pumpAndSettle();
        expect(
          container.read(hostProfilesProvider).findById(hostB)?.revoked,
          isTrue,
        );
        expect(find.text('乙主机新到事项'), findsNothing);
        expect(container.read(connectionProvider).activeHostId, hostA);

        await container.read(hostProfilesProvider.notifier).removeHost(hostB);
        await tester.pumpAndSettle();
        expect(container.read(hostProfilesProvider).findById(hostB), isNull);
        expect(find.text('甲主机事项'), findsOneWidget);
        await tester.pumpWidget(const SizedBox.shrink());
        container.dispose();
      },
    );

    testWidgets(
      'shows strict NeedsYou badge, answers & snoozes decision cards, toggles ESTOP, opens BotDetailPage -> ThreadPage, and handles APNs item_* deep-link',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 95);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final fakeBridge = FakeApnsPlatformBridge();

        final bot = BotSummary(
          id: 'bot_ops',
          hostId: hostId,
          name: 'Ops Guardian',
          slug: 'ops-guardian',
          title: '生产发布与巡检值守',
          description: '负责每日构建检查和灰度发布确认',
          avatar: const BotAvatarConfig(accentHex: '#0F766E', emoji: '🛡️'),
          defaultAgentId: 'claude',
          homeThreadId: 'th-bot-home-1',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 2,
          activeTaskCount: 1,
          mainUnread: false,
          sideUnreadDot: true,
          updatedAt: fixedTestNow.toIso8601String(),
        );

        var items = <BotItemSummary>[
          BotItemSummary(
            id: 'item_deploy_1',
            botId: bot.id,
            hostId: hostId,
            number: 12,
            title: '批准 v1.4 生产发布',
            description: '所有自动化回归已通过',
            status: BotItemStatus.needsYou,
            source: 'routine',
            version: 4,
            threadId: bot.homeThreadId,
            question: const BotItemQuestion(
              prompt: '请选择发布策略',
              options: <String>['立即全量发布', '仅发布灰度'],
              recommendedIndex: 0,
              allowFreeText: true,
            ),
            createdAt: fixedTestNow.toIso8601String(),
            updatedAt: '2026-11-30T11:50:00Z',
          ),
          BotItemSummary(
            id: 'item_review_2',
            botId: bot.id,
            hostId: hostId,
            number: 13,
            title: '确认归档旧分支',
            description: '发现 3 条 30 天未更新的远程分支',
            status: BotItemStatus.needsYou,
            source: 'routine',
            version: 2,
            threadId: bot.homeThreadId,
            question: const BotItemQuestion(
              prompt: '是否清理这些旧分支？',
              options: <String>['确认清理', '保留'],
              recommendedIndex: 1,
              allowFreeText: true,
            ),
            createdAt: fixedTestNow.toIso8601String(),
            updatedAt: '2026-11-30T11:55:00Z',
          ),
          // Snoozed item MUST NOT count toward badge or render in inbox.
          BotItemSummary(
            id: 'item_snoozed_3',
            botId: bot.id,
            hostId: hostId,
            number: 14,
            title: '延后的低优先级任务',
            description: '将在 2 小时后提醒',
            status: BotItemStatus.needsYou,
            source: 'routine',
            version: 1,
            snoozedUntil: fixedTestNow
                .add(const Duration(hours: 2))
                .toIso8601String(),
            createdAt: fixedTestNow.toIso8601String(),
            updatedAt: '2026-11-30T11:40:00Z',
          ),
        ];

        var estop = const BotEstopStatus(engaged: false);
        final tasks = <BotTaskSummary>[
          BotTaskSummary(
            botId: bot.id,
            hostId: hostId,
            threadId: 'th-side-wt',
            title: '隔离修复 Lint 警告',
            state: BotTaskState.running,
            unread: true,
            worktreeId: 'wt-bot-1',
            updatedAt: fixedTestNow.toIso8601String(),
          ),
        ];
        var routine = BotRoutineSummary(
          id: 'rtn_nightly',
          botId: bot.id,
          hostId: hostId,
          name: '夜间构建检查',
          enabled: true,
          triggerKind: BotRoutineTriggerKind.cron,
          scheduleSpec: '0 2 * * *',
          timezone: 'Asia/Shanghai',
          // Even if a fixture carries precheckCmd, Mobile UI MUST NOT render it.
          precheckCmd: 'SECRET_PRECHECK_CMD_DO_NOT_SHOW',
          prompt: '检查夜间构建',
          sessionMode: BotRoutineSessionMode.isolated,
          missedRunPolicy: BotRoutineMissedPolicy.skip,
          consecutiveFailures: 3,
          autoPausedReason: '连续失败 3 次已自动暂停',
          updatedAt: fixedTestNow.toIso8601String(),
        );

        final answeredCalls = <BotItemAnswerParams>[];
        final snoozeCalls = <BotItemSnoozeParams>[];
        final estopCalls = <BotEstopSetParams>[];
        var runNowCalls = 0;

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '生产主机',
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
                    buildTestProject(id: 'proj-1', name: '核心服务'),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                ThreadListResult(
                  threads: <ThreadSummary>[
                    buildTestThread(
                      id: bot.homeThreadId!,
                      hostId: hostId,
                      projectId: 'proj-1',
                      title: 'Ops Guardian 主对话',
                    ),
                  ],
                ).toJson(),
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
                BotListResult(bots: <BotSummary>[bot], estop: estop).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                BotItemListResult(items: items).toJson(),
              );
            case RpcMethods.botTaskList:
              t.respondSuccess(
                req.id,
                BotTaskListResult(tasks: tasks).toJson(),
              );
            case RpcMethods.botRoutineList:
              t.respondSuccess(
                req.id,
                BotRoutineListResult(
                  routines: <BotRoutineSummary>[routine],
                  recentRuns: <BotRoutineRunSummary>[
                    BotRoutineRunSummary(
                      id: 'rrun_1',
                      routineId: routine.id,
                      scheduledInstant: fixedTestNow.toIso8601String(),
                      startedAt: fixedTestNow.toIso8601String(),
                      status: BotRoutineRunStatus.quietOk,
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.botItemAnswer:
              final params = BotItemAnswerParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              answeredCalls.add(params);
              final idx = items.indexWhere((i) => i.id == params.itemId);
              final existing = items[idx];
              final updated = BotItemSummary(
                id: existing.id,
                botId: existing.botId,
                hostId: existing.hostId,
                number: existing.number,
                title: existing.title,
                description: existing.description,
                status: BotItemStatus.working,
                source: existing.source,
                version: existing.version + 1,
                threadId: existing.threadId,
                question: existing.question,
                createdAt: existing.createdAt,
                updatedAt: fixedTestNow.toIso8601String(),
              );
              items = List<BotItemSummary>.of(items)..[idx] = updated;
              t.respondSuccess(
                req.id,
                BotItemAnswerResult(item: updated).toJson(),
              );
            case RpcMethods.botItemSnooze:
              final params = BotItemSnoozeParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              snoozeCalls.add(params);
              final idx = items.indexWhere((i) => i.id == params.itemId);
              final existing = items[idx];
              final updated = BotItemSummary(
                id: existing.id,
                botId: existing.botId,
                hostId: existing.hostId,
                number: existing.number,
                title: existing.title,
                description: existing.description,
                status: existing.status,
                source: existing.source,
                version: existing.version + 1,
                snoozedUntil: fixedTestNow
                    .add(Duration(minutes: params.snoozeMinutes))
                    .toIso8601String(),
                threadId: existing.threadId,
                question: existing.question,
                createdAt: existing.createdAt,
                updatedAt: fixedTestNow.toIso8601String(),
              );
              items = List<BotItemSummary>.of(items)..[idx] = updated;
              t.respondSuccess(
                req.id,
                BotItemSnoozeResult(item: updated).toJson(),
              );
            case RpcMethods.botEstopSet:
              final params = BotEstopSetParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              estopCalls.add(params);
              estop = BotEstopStatus(
                engaged: params.engaged,
                reason: params.reason,
                updatedAt: fixedTestNow.toIso8601String(),
              );
              t.respondSuccess(req.id, estop.toJson());
            case RpcMethods.botRoutineToggle:
              final params = BotRoutineToggleParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              routine = BotRoutineSummary(
                id: routine.id,
                botId: routine.botId,
                hostId: routine.hostId,
                name: routine.name,
                enabled: params.enabled,
                triggerKind: routine.triggerKind,
                scheduleSpec: routine.scheduleSpec,
                timezone: routine.timezone,
                prompt: routine.prompt,
                sessionMode: routine.sessionMode,
                missedRunPolicy: routine.missedRunPolicy,
                consecutiveFailures: 0,
                updatedAt: fixedTestNow.toIso8601String(),
              );
              t.respondSuccess(
                req.id,
                BotRoutineToggleResult(routine: routine).toJson(),
              );
            case RpcMethods.botRoutineRunNow:
              runNowCalls += 1;
              t.respondSuccess(
                req.id,
                BotRoutineRunNowResult(
                  run: BotRoutineRunSummary(
                    id: 'rrun_now_$runNowCalls',
                    routineId: routine.id,
                    scheduledInstant: fixedTestNow.toIso8601String(),
                    startedAt: fixedTestNow.toIso8601String(),
                    status: BotRoutineRunStatus.quietOk,
                  ),
                ).toJson(),
              );
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'Unused test RPC',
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
            apnsBridgeProvider.overrideWithValue(fakeBridge),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        var containerDisposed = false;
        void disposeContainerOnce() {
          if (!containerDisposed) {
            containerDisposed = true;
            container.dispose();
          }
        }

        addTearDown(disposeContainerOnce);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '生产主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-bots-ui',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const AppShell(
                autoBootstrap: false,
                initialTab: AppShell.threadsTab,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // 1. Bots tab badge shows ONLY the 2 unsnoozed NeedsYou items (not snoozed item).
        final botsTab = find.byKey(const ValueKey<String>('nav-bots-tab'));
        expect(botsTab, findsOneWidget);
        expect(
          find.descendant(of: botsTab, matching: find.text('2')),
          findsOneWidget,
        );

        // Silent routine run notification must NOT inflate the Bots tab badge.
        transport.deliverNotification(
          RpcNotifications.botRoutineRunChanged,
          BotRoutineRunChangedParams(
            botId: bot.id,
            run: BotRoutineRunSummary(
              id: 'rrun_quiet_extra',
              routineId: routine.id,
              scheduledInstant: fixedTestNow.toIso8601String(),
              startedAt: fixedTestNow.toIso8601String(),
              status: BotRoutineRunStatus.quietOk,
            ),
          ).toJson(),
        );
        await tester.pumpAndSettle();
        expect(
          find.descendant(of: botsTab, matching: find.text('2')),
          findsOneWidget,
        );

        // 2. Tap Bots tab -> inspect 待你处理 stack.
        await tester.tap(botsTab);
        await tester.pumpAndSettle();

        expect(find.text('待你处理'), findsOneWidget);
        expect(find.text('批准 v1.4 生产发布'), findsOneWidget);
        expect(find.text('确认归档旧分支'), findsOneWidget);
        expect(find.text('延后的低优先级任务'), findsNothing);

        // 3. One-tap recommended option answer -> sends expectedVersion=4 and removes card.
        final option0 = find.byKey(
          const ValueKey<String>('bot-item-option-item_deploy_1-0'),
        );
        await tester.ensureVisible(option0);
        await tester.tap(option0);
        await tester.pumpAndSettle();

        expect(answeredCalls, hasLength(1));
        expect(answeredCalls.single.itemId, equals('item_deploy_1'));
        expect(answeredCalls.single.selectedOptionIndex, equals(0));
        expect(answeredCalls.single.expectedVersion, equals(4));
        expect(find.text('批准 v1.4 生产发布'), findsNothing);
        expect(
          find.descendant(of: botsTab, matching: find.text('1')),
          findsOneWidget,
        );

        // 4. Snooze second card for 1 hour -> badge drops to 0.
        final snooze1h = find.byKey(
          const ValueKey<String>('bot-item-snooze-60-item_review_2'),
        );
        await tester.ensureVisible(snooze1h);
        await tester.tap(snooze1h);
        await tester.pumpAndSettle();

        expect(snoozeCalls, hasLength(1));
        expect(snoozeCalls.single.itemId, equals('item_review_2'));
        expect(snoozeCalls.single.snoozeMinutes, equals(60));
        expect(find.text('确认归档旧分支'), findsNothing);
        expect(
          find.descendant(of: botsTab, matching: find.text('1')),
          findsNothing,
        );

        // 5. Global ESTOP toggle dialog -> engages ESTOP banner -> release button disengages.
        await tester.tap(
          find.byKey(const ValueKey<String>('bots-estop-button')),
        );
        await tester.pumpAndSettle();
        await tester.enterText(
          find.byKey(const ValueKey<String>('bots-estop-reason-input')),
          '夜间静默维护',
        );
        await tester.tap(
          find.byKey(const ValueKey<String>('bots-estop-confirm-button')),
        );
        await tester.pumpAndSettle();

        expect(estopCalls, hasLength(1));
        expect(estopCalls.single.engaged, isTrue);
        expect(estopCalls.single.reason, equals('夜间静默维护'));
        expect(
          find.byKey(const ValueKey<String>('bots-estop-banner')),
          findsOneWidget,
        );
        expect(find.text('夜间静默维护'), findsOneWidget);

        await tester.tap(
          find.byKey(const ValueKey<String>('bots-estop-release-button')),
        );
        await tester.pumpAndSettle();
        expect(estopCalls, hasLength(2));
        expect(estopCalls.last.engaged, isFalse);
        expect(
          find.byKey(const ValueKey<String>('bots-estop-banner')),
          findsNothing,
        );

        // 6. Open BotDetailPage -> verifies side task WT badge, routine switch/runNow,
        // fatigue notice, ZERO precheckCmd leakage, and navigating into ThreadPage!
        final botRow = find.byKey(const ValueKey<String>('bot-row-bot_ops'));
        await tester.ensureVisible(botRow);
        await tester.tap(botRow);
        await tester.pumpAndSettle();

        expect(find.byType(BotDetailPage), findsOneWidget);
        expect(find.text('隔离修复 Lint 警告'), findsOneWidget);
        expect(find.text('WT'), findsOneWidget);
        expect(find.text('夜间构建检查'), findsOneWidget);
        expect(find.textContaining('连续失败 3 次已自动暂停'), findsOneWidget);
        expect(
          find.textContaining('SECRET_PRECHECK_CMD_DO_NOT_SHOW'),
          findsNothing,
        );

        await tester.tap(
          find.byKey(const ValueKey<String>('bot-routine-run-now-rtn_nightly')),
        );
        await tester.pumpAndSettle();
        expect(runNowCalls, equals(1));

        await tester.tap(
          find.byKey(const ValueKey<String>('bot-detail-open-home-bot_ops')),
        );
        await tester.pumpAndSettle();
        expect(find.byType(ThreadPage), findsOneWidget);

        // 7. APNs item_* deep-link pops back to root, switches to Bots tab, and focuses item!
        final deepLinkedItem = BotItemSummary(
          id: 'item_push_99',
          botId: bot.id,
          hostId: hostId,
          number: 99,
          title: '紧急回滚决策',
          description: '检测到错误率飙升',
          status: BotItemStatus.needsYou,
          source: 'routine',
          version: 1,
          threadId: bot.homeThreadId,
          question: const BotItemQuestion(
            prompt: '是否立即回滚？',
            options: <String>['立即回滚', '继续观察'],
            recommendedIndex: 0,
          ),
          createdAt: fixedTestNow.toIso8601String(),
          updatedAt: '2026-11-30T11:59:00Z',
        );
        items = <BotItemSummary>[deepLinkedItem, ...items];

        fakeBridge.emitNotificationTap(
          ApnsNotificationTap(
            hostId: hostId,
            threadId: bot.homeThreadId,
            requestId: 'item_push_99',
          ),
        );
        await tester.pumpAndSettle();

        expect(find.byType(ThreadPage), findsNothing);
        expect(find.byType(BotDetailPage), findsNothing);
        expect(
          container.read(botsProvider).focusedItemId,
          equals('item_push_99'),
        );
        expect(find.text('紧急回滚决策'), findsOneWidget);

        // Unmount and dispose external ProviderContainer before FakeAsync timer invariant check.
        await tester.pumpWidget(const SizedBox.shrink());
        disposeContainerOnce();
      },
    );

    testWidgets(
      'renders dark theme free-text reply, side task create/archive, routine toggle, and unpaired empty state',
      (tester) async {
        // 1. Unpaired empty state routes to Hosts tab on button tap.
        var navigatedToHosts = false;
        final emptyContainer = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(InMemorySecureStore()),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        addTearDown(emptyContainer.dispose);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: emptyContainer,
            child: MaterialApp(
              theme: PigcodeTheme.dark(),
              home: BotsPage(
                onNavigateToHosts: () {
                  navigatedToHosts = true;
                },
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(find.text('尚未连接任何主机'), findsOneWidget);
        await tester.tap(
          find.byKey(const ValueKey<String>('bots-go-hosts-button')),
        );
        expect(navigatedToHosts, isTrue);
        await tester.pumpWidget(const SizedBox.shrink());
        emptyContainer.dispose();

        // 2. Dark theme: free-text answer + BotDetailPage routine toggle, archive & create side task.
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 97);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();

        final bot = BotSummary(
          id: 'bot_dark',
          hostId: hostId,
          name: 'Night Watcher',
          slug: 'night-watcher',
          title: '夜间值守',
          description: '深色主题测试助手',
          avatar: const BotAvatarConfig(accentHex: '#7C3AED'),
          defaultAgentId: 'claude',
          homeThreadId: 'th-dark-home',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 1,
          activeTaskCount: 1,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: fixedTestNow.toIso8601String(),
        );

        var items = <BotItemSummary>[
          BotItemSummary(
            id: 'item_free_1',
            botId: bot.id,
            hostId: hostId,
            number: 5,
            title: '补充发布说明',
            description: '请提供变更摘要',
            status: BotItemStatus.needsYou,
            source: 'bot',
            version: 1,
            question: const BotItemQuestion(
              prompt: '请输入要写入 release notes 的重点内容',
              options: <String>[],
              allowFreeText: true,
            ),
            createdAt: fixedTestNow.toIso8601String(),
            updatedAt: fixedTestNow.toIso8601String(),
          ),
        ];

        var tasks = <BotTaskSummary>[
          BotTaskSummary(
            botId: bot.id,
            hostId: hostId,
            threadId: 'th-unsent-desktop',
            title: '桌面未发送草稿',
            hasConversation: false,
            state: BotTaskState.idle,
            unread: false,
            updatedAt: fixedTestNow.toIso8601String(),
          ),
          for (final id in ['legacy-blank', 'legacy-sent'])
            BotTaskSummary(
              botId: bot.id,
              hostId: hostId,
              threadId: id,
              title: '新话题',
              state: BotTaskState.idle,
              unread: false,
              updatedAt: fixedTestNow.toIso8601String(),
            ),
          BotTaskSummary(
            botId: bot.id,
            hostId: hostId,
            threadId: 'th-side-archive',
            title: '旧侧线程',
            state: BotTaskState.idle,
            unread: false,
            updatedAt: fixedTestNow.toIso8601String(),
          ),
        ];

        var routine = BotRoutineSummary(
          id: 'rtn_dark',
          botId: bot.id,
          hostId: hostId,
          name: '每小时健康检查',
          enabled: true,
          triggerKind: BotRoutineTriggerKind.interval,
          scheduleSpec: '60m',
          timezone: 'UTC',
          prompt: '检查服务健康',
          sessionMode: BotRoutineSessionMode.isolated,
          missedRunPolicy: BotRoutineMissedPolicy.skip,
          consecutiveFailures: 0,
          updatedAt: fixedTestNow.toIso8601String(),
        );

        BotItemAnswerParams? freeTextAnswer;
        BotTaskCreateParams? createdTask;
        BotTaskArchiveParams? archivedTask;
        BotRoutineToggleParams? toggledRoutine;

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '暗色主机',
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
                    buildTestProject(id: 'proj-dark', name: '前端项目'),
                  ],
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
                  bots: <BotSummary>[bot],
                  estop: const BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                BotItemListResult(items: items).toJson(),
              );
            case RpcMethods.botTaskList:
              t.respondSuccess(
                req.id,
                BotTaskListResult(tasks: tasks).toJson(),
              );
            case RpcMethods.threadEvents:
              final params = ThreadEventsParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                ThreadEventsResult(
                  events: const [],
                  hasMore: false,
                  latestSeq:
                      params.threadId == 'legacy-sent' ||
                          params.threadId == 'legacy-live-sent'
                      ? 1
                      : 0,
                ).toJson(),
              );
            case RpcMethods.botRoutineList:
              t.respondSuccess(
                req.id,
                BotRoutineListResult(
                  routines: <BotRoutineSummary>[routine],
                  recentRuns: const <BotRoutineRunSummary>[],
                ).toJson(),
              );
            case RpcMethods.botItemAnswer:
              freeTextAnswer = BotItemAnswerParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              items = const <BotItemSummary>[];
              t.respondSuccess(
                req.id,
                BotItemAnswerResult(
                  item: BotItemSummary(
                    id: freeTextAnswer!.itemId,
                    botId: bot.id,
                    hostId: hostId,
                    number: 5,
                    title: '补充发布说明',
                    description: '请提供变更摘要',
                    status: BotItemStatus.working,
                    source: 'bot',
                    version: 2,
                    createdAt: fixedTestNow.toIso8601String(),
                    updatedAt: fixedTestNow.toIso8601String(),
                  ),
                ).toJson(),
              );
            case RpcMethods.botTaskArchive:
              archivedTask = BotTaskArchiveParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              tasks = <BotTaskSummary>[
                BotTaskSummary(
                  botId: bot.id,
                  hostId: hostId,
                  threadId: archivedTask!.threadId,
                  title: '旧侧线程',
                  state: archivedTask!.archived
                      ? BotTaskState.archived
                      : BotTaskState.idle,
                  unread: false,
                  updatedAt: fixedTestNow.toIso8601String(),
                ),
              ];
              t.respondSuccess(
                req.id,
                BotTaskArchiveResult(task: tasks.single).toJson(),
              );
            case RpcMethods.botTaskCreate:
              createdTask = BotTaskCreateParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              final added = BotTaskSummary(
                botId: bot.id,
                hostId: hostId,
                threadId: 'th-side-created',
                title: createdTask!.title,
                state: BotTaskState.running,
                unread: false,
                updatedAt: fixedTestNow.toIso8601String(),
              );
              tasks = <BotTaskSummary>[added, ...tasks];
              t.respondSuccess(
                req.id,
                BotTaskCreateResult(task: added).toJson(),
              );
            case RpcMethods.botRoutineToggle:
              toggledRoutine = BotRoutineToggleParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              routine = BotRoutineSummary(
                id: routine.id,
                botId: routine.botId,
                hostId: routine.hostId,
                name: routine.name,
                enabled: toggledRoutine!.enabled,
                triggerKind: routine.triggerKind,
                scheduleSpec: routine.scheduleSpec,
                timezone: routine.timezone,
                prompt: routine.prompt,
                sessionMode: routine.sessionMode,
                missedRunPolicy: routine.missedRunPolicy,
                consecutiveFailures: 0,
                updatedAt: fixedTestNow.toIso8601String(),
              );
              t.respondSuccess(
                req.id,
                BotRoutineToggleResult(routine: routine).toJson(),
              );
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'Unused test RPC',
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
        var containerDisposed = false;
        void disposeContainerOnce() {
          if (!containerDisposed) {
            containerDisposed = true;
            container.dispose();
          }
        }

        addTearDown(disposeContainerOnce);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '暗色主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-dark-bots',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.dark(),
              home: const AppShell(
                autoBootstrap: false,
                initialTab: AppShell.botsTab,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Free-text reply submits cleanly.
        await tester.enterText(
          find.byKey(
            const ValueKey<String>('bot-item-reply-input-item_free_1'),
          ),
          '包含性能与安全修复',
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(
            const ValueKey<String>('bot-item-reply-submit-item_free_1'),
          ),
        );
        await tester.pumpAndSettle();
        expect(freeTextAnswer?.text, equals('包含性能与安全修复'));
        expect(freeTextAnswer?.expectedVersion, equals(1));

        // Open BotDetailPage -> archive task, toggle routine, create side task.
        await tester.tap(
          find.byKey(const ValueKey<String>('bot-row-bot_dark')),
        );
        await tester.pumpAndSettle();
        expect(find.text('桌面未发送草稿'), findsNothing);
        expect(
          find.byKey(const ValueKey('bot-task-archive-legacy-blank')),
          findsNothing,
        );
        expect(
          find.byKey(const ValueKey('bot-task-archive-legacy-sent')),
          findsOneWidget,
        );
        for (final id in ['legacy-live-blank', 'legacy-live-sent']) {
          transport.deliverNotification(
            RpcNotifications.botTaskChanged,
            BotTaskChangedParams(
              task: BotTaskSummary(
                botId: bot.id,
                hostId: hostId,
                threadId: id,
                title: '新话题',
                state: BotTaskState.idle,
                unread: false,
                updatedAt: fixedTestNow.toIso8601String(),
              ),
            ).toJson(),
          );
        }
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey('bot-task-archive-legacy-live-blank')),
          findsNothing,
        );
        expect(
          find.byKey(const ValueKey('bot-task-archive-legacy-live-sent')),
          findsOneWidget,
        );

        await tester.tap(
          find.byKey(
            const ValueKey<String>('bot-task-archive-th-side-archive'),
          ),
        );
        await tester.pumpAndSettle();
        expect(archivedTask?.archived, isTrue);

        final detailList = find
            .descendant(
              of: find.byType(BotDetailPage),
              matching: find.byType(Scrollable),
            )
            .first;
        final routineSwitch = find.byKey(
          const ValueKey<String>('bot-routine-switch-rtn_dark'),
        );
        await tester.scrollUntilVisible(
          routineSwitch,
          180,
          scrollable: detailList,
        );
        await tester.tap(routineSwitch);
        await tester.pumpAndSettle();
        expect(toggledRoutine?.enabled, isFalse);

        final newTask = find.byKey(
          const ValueKey<String>('bot-detail-new-task-bot_dark'),
        );
        await tester.scrollUntilVisible(newTask, -180, scrollable: detailList);
        await tester.tap(newTask);
        await tester.pumpAndSettle();
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-title-input')),
          '排查内存泄漏',
        );
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-prompt-input')),
          '分析最近一次压测火焰图',
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('create-side-task-submit-button')),
        );
        await tester.pumpAndSettle();
        expect(createdTask?.title, equals('排查内存泄漏'));
        expect(find.byType(ThreadPage), findsOneWidget);
        await tester.pumpWidget(const SizedBox.shrink());
        disposeContainerOnce();
      },
    );

    testWidgets(
      'partitions Bots vs 会话 tab badges without double-counting and renders pending Bot side-thread approval card',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 101);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();

        final bot = BotSummary(
          id: 'bot_split',
          hostId: hostId,
          name: 'Deploy Bot',
          slug: 'deploy-bot',
          title: '发布机器人',
          description: '管理发布流水线',
          avatar: const BotAvatarConfig(accentHex: '#2563EB', emoji: '🚀'),
          defaultAgentId: 'claude',
          homeThreadId: 'th-bot-home-split',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 1,
          activeTaskCount: 1,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: fixedTestNow.toIso8601String(),
        );

        final needsYouItem = BotItemSummary(
          id: 'item_split_1',
          botId: bot.id,
          hostId: hostId,
          number: 1,
          title: '确认预发回归',
          description: '是否继续推进到生产',
          status: BotItemStatus.needsYou,
          source: 'routine',
          version: 1,
          threadId: bot.homeThreadId,
          question: const BotItemQuestion(
            prompt: '请确认',
            options: <String>['继续', '暂停'],
            recommendedIndex: 0,
          ),
          createdAt: fixedTestNow.toIso8601String(),
          updatedAt: fixedTestNow.toIso8601String(),
        );

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '发布主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 2,
                ).toJson(),
              );
            case RpcMethods.projectList:
              t.respondSuccess(
                req.id,
                ProjectListResult(
                  projects: <ProjectSummary>[
                    buildTestProject(id: 'proj-split', name: '核心服务'),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                ThreadListResult(
                  threads: <ThreadSummary>[
                    buildTestThread(
                      id: 'th-user-normal',
                      hostId: hostId,
                      projectId: 'proj-split',
                      title: '普通会话',
                    ),
                    buildTestThread(
                      id: 'th-side-approval',
                      hostId: hostId,
                      projectId: 'proj-split',
                      title: '侧线程发布排查',
                    ),
                  ],
                ).toJson(),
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
                  bots: <BotSummary>[bot],
                  estop: const BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                BotItemListResult(
                  items: <BotItemSummary>[needsYouItem],
                ).toJson(),
              );
            case RpcMethods.botTaskList:
              t.respondSuccess(
                req.id,
                BotTaskListResult(
                  tasks: <BotTaskSummary>[
                    BotTaskSummary(
                      botId: bot.id,
                      hostId: hostId,
                      threadId: 'th-side-approval',
                      title: '侧线程发布排查',
                      state: BotTaskState.running,
                      unread: true,
                      updatedAt: fixedTestNow.toIso8601String(),
                    ),
                  ],
                ).toJson(),
              );
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'Unused test RPC',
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
        var containerDisposed = false;
        void disposeContainerOnce() {
          if (!containerDisposed) {
            containerDisposed = true;
            container.dispose();
          }
        }

        addTearDown(disposeContainerOnce);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '发布主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-split',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.dark(),
              home: const AppShell(
                autoBootstrap: false,
                initialTab: AppShell.botsTab,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Deliver 1 pending approval on Bot side thread + 1 on normal user thread.
        transport.deliverNotification(
          RpcNotifications.requestPending,
          RequestPendingParams(
            request: PendingRequestView(
              id: 'req-bot-side',
              threadId: 'th-side-approval',
              runId: 'run-bot-1',
              kind: PendingRequestKind.approval,
              createdAt: fixedTestNow.toIso8601String(),
              approval: const ApprovalPayload(toolName: 'kubectl apply'),
            ),
          ).toJson(),
        );
        transport.deliverNotification(
          RpcNotifications.requestPending,
          RequestPendingParams(
            request: PendingRequestView(
              id: 'req-user-normal',
              threadId: 'th-user-normal',
              runId: 'run-user-1',
              kind: PendingRequestKind.approval,
              createdAt: fixedTestNow.toIso8601String(),
              approval: const ApprovalPayload(toolName: 'bash'),
            ),
          ).toJson(),
        );
        await tester.pumpAndSettle();

        // Bots tab = 1 NeedsYou + 1 Bot side-thread approval = 2.
        // 会话 tab = 1 user-thread approval ONLY (zero double-counting!).
        final threadsTab = find.byKey(
          const ValueKey<String>('nav-threads-tab'),
        );
        final botsTab = find.byKey(const ValueKey<String>('nav-bots-tab'));
        expect(
          find.descendant(of: botsTab, matching: find.text('2')),
          findsOneWidget,
        );
        expect(
          find.descendant(of: threadsTab, matching: find.text('1')),
          findsOneWidget,
        );

        // BotsPage renders 待审批确认 section with clickable approval card -> ThreadPage.
        expect(find.text('待审批确认'), findsOneWidget);
        final approvalCard = find.byKey(
          const ValueKey<String>('bot-approval-card-req-bot-side'),
        );
        expect(approvalCard, findsOneWidget);
        expect(find.text('kubectl apply'), findsOneWidget);

        await tester.ensureVisible(approvalCard);
        await tester.tap(approvalCard);
        await tester.pumpAndSettle();
        expect(find.byType(ThreadPage), findsOneWidget);
      },
    );

    testWidgets(
      'preserves _NeedsYouDecisionCard draft text across RPC failure and list reordering',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 102);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();

        final bot = BotSummary(
          id: 'bot_draft',
          hostId: hostId,
          name: 'Draft Keeper',
          slug: 'draft-keeper',
          title: '草稿测试',
          description: '验证输入保留',
          avatar: const BotAvatarConfig(accentHex: '#0F766E'),
          defaultAgentId: 'claude',
          homeThreadId: 'th-draft-home',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 2,
          activeTaskCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: fixedTestNow.toIso8601String(),
        );

        final itemA = BotItemSummary(
          id: 'item_draft_a',
          botId: bot.id,
          hostId: hostId,
          number: 10,
          title: '第一个卡片',
          description: '描述 A',
          status: BotItemStatus.needsYou,
          source: 'bot',
          version: 1,
          question: const BotItemQuestion(
            prompt: '请输入 A 的回复',
            options: <String>[],
            allowFreeText: true,
          ),
          createdAt: fixedTestNow.toIso8601String(),
          updatedAt: '2026-11-30T11:55:00Z',
        );
        final itemB = BotItemSummary(
          id: 'item_draft_b',
          botId: bot.id,
          hostId: hostId,
          number: 11,
          title: '第二个卡片',
          description: '描述 B',
          status: BotItemStatus.needsYou,
          source: 'bot',
          version: 1,
          question: const BotItemQuestion(
            prompt: '请输入 B 的回复',
            options: <String>[],
            allowFreeText: true,
          ),
          createdAt: fixedTestNow.toIso8601String(),
          updatedAt: '2026-11-30T11:50:00Z',
        );

        var failAnswer = true;
        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '草稿主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                BotListResult(
                  bots: <BotSummary>[bot],
                  estop: const BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                BotItemListResult(
                  items: <BotItemSummary>[itemA, itemB],
                ).toJson(),
              );
            case RpcMethods.botItemAnswer:
              if (failAnswer) {
                t.respondFailure(
                  req.id,
                  code: ErrorCode.internalError,
                  message: '网络抖动，请稍后重试',
                );
              } else {
                final params = BotItemAnswerParams.fromJson(
                  req.params! as Map<String, Object?>,
                );
                t.respondSuccess(
                  req.id,
                  BotItemAnswerResult(
                    item: BotItemSummary(
                      id: params.itemId,
                      botId: bot.id,
                      hostId: hostId,
                      number: 11,
                      title: '第二个卡片',
                      description: '描述 B',
                      status: BotItemStatus.working,
                      source: 'bot',
                      version: 2,
                      createdAt: fixedTestNow.toIso8601String(),
                      updatedAt: fixedTestNow.toIso8601String(),
                    ),
                  ).toJson(),
                );
              }
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'Unused test RPC',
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
        var containerDisposed = false;
        void disposeContainerOnce() {
          if (!containerDisposed) {
            containerDisposed = true;
            container.dispose();
          }
        }

        addTearDown(disposeContainerOnce);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '草稿主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-draft',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const BotsPage(),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Enter draft into item_draft_b.
        final inputB = find.byKey(
          const ValueKey<String>('bot-item-reply-input-item_draft_b'),
        );
        await tester.ensureVisible(inputB);
        await tester.enterText(inputB, '千万不能丢失的长草稿');
        await tester.pumpAndSettle();

        // Reorder list by focusing item_draft_b (moves it to top) -> draft MUST stay on item_draft_b!
        container.read(botsProvider.notifier).focusItem('item_draft_b');
        await tester.pumpAndSettle();
        final textFieldAfterReorder = tester.widget<TextField>(inputB);
        expect(textFieldAfterReorder.controller?.text, equals('千万不能丢失的长草稿'));

        // Submit while RPC fails -> error banner shown AND draft text MUST remain intact!
        final submitB = find.byKey(
          const ValueKey<String>('bot-item-reply-submit-item_draft_b'),
        );
        await tester.ensureVisible(submitB);
        await tester.tap(submitB);
        await tester.pumpAndSettle();

        expect(find.textContaining('网络抖动'), findsOneWidget);
        expect(
          tester.widget<TextField>(inputB).controller?.text,
          equals('千万不能丢失的长草稿'),
        );

        // Retry after RPC recovers -> card completes and disappears cleanly.
        failAnswer = false;
        await tester.tap(submitB);
        await tester.pumpAndSettle();
        expect(find.text('第二个卡片'), findsNothing);
      },
    );

    testWidgets(
      'aborts APNs item_* deep-link targeting unknown or revoked host without popping current page',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKeyA = await testHostKeyPair(seedByte: 103);
        final hostIdA = await hostKeyA.fingerprintHex();
        final hostKeyRevoked = await testHostKeyPair(seedByte: 104);
        final hostIdRevoked = await hostKeyRevoked.fingerprintHex();
        final transportA = FakeRpcTransport();
        final fakeBridge = FakeApnsPlatformBridge();

        final botA = BotSummary(
          id: 'bot_a_deep',
          hostId: hostIdA,
          name: 'Safe Bot',
          slug: 'safe-bot',
          title: '安全检查',
          description: '主机 A Bot',
          avatar: const BotAvatarConfig(accentHex: '#0F766E'),
          defaultAgentId: 'claude',
          homeThreadId: 'th-safe-home',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 0,
          activeTaskCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: fixedTestNow.toIso8601String(),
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
                const ProjectListResult(projects: <ProjectSummary>[]).toJson(),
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
                  bots: <BotSummary>[botA],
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
                const BotTaskListResult(tasks: <BotTaskSummary>[]).toJson(),
              );
            case RpcMethods.botRoutineList:
              t.respondSuccess(
                req.id,
                const BotRoutineListResult(
                  routines: <BotRoutineSummary>[],
                  recentRuns: <BotRoutineRunSummary>[],
                ).toJson(),
              );
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'Unused test RPC',
              );
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(transport: transportA),
        );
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
              hostId: hostIdA,
              hostName: '主机 A',
              hostPublicKey: hostKeyA.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-a',
            );
        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostIdRevoked,
              hostName: '已撤销主机',
              hostPublicKey: hostKeyRevoked.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-rev',
            );
        await container
            .read(hostProfilesProvider.notifier)
            .markHostRevoked(hostIdRevoked);
        await container
            .read(connectionProvider.notifier)
            .connectToHost(hostIdA);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const AppShell(
                autoBootstrap: false,
                initialTab: AppShell.botsTab,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Push into BotDetailPage so we can verify invalid taps do NOT pop it.
        await tester.tap(
          find.byKey(const ValueKey<String>('bot-row-bot_a_deep')),
        );
        await tester.pumpAndSettle();
        expect(find.byType(BotDetailPage), findsOneWidget);

        // 1. Unknown hostId tap -> ignored cleanly.
        fakeBridge.emitNotificationTap(
          const ApnsNotificationTap(
            hostId: 'non-existent-host-id',
            requestId: 'item_unknown_1',
          ),
        );
        await tester.pumpAndSettle();
        expect(find.byType(BotDetailPage), findsOneWidget);
        expect(
          container.read(connectionProvider).activeHostId,
          equals(hostIdA),
        );
        expect(container.read(botsProvider).focusedItemId, isNull);

        // 2. Revoked hostId tap -> ignored cleanly.
        fakeBridge.emitNotificationTap(
          ApnsNotificationTap(
            hostId: hostIdRevoked,
            requestId: 'item_revoked_2',
          ),
        );
        await tester.pumpAndSettle();
        expect(find.byType(BotDetailPage), findsOneWidget);
        expect(
          container.read(connectionProvider).activeHostId,
          equals(hostIdA),
        );
        expect(container.read(botsProvider).focusedItemId, isNull);
      },
    );

    testWidgets(
      'renders 360px narrow screen at 1.3x text scale with keyboard-open _CreateSideTaskSheet and BotDetailPage error/offline banners without overflow',
      (tester) async {
        tester.view.devicePixelRatio = 1.0;
        tester.view.physicalSize = const Size(360, 640);
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 105);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final driver = FakeHostConnectionDriver(transport: transport);

        final bot = BotSummary(
          id: 'bot_narrow',
          hostId: hostId,
          name: '超长生产环境自动化巡检与多集群发布治理机器人名称',
          slug: 'narrow-bot',
          title: '窄屏与大字号压力测试',
          description: '验证 360px + 1.3x 文本缩放下所有卡片与弹窗零溢出',
          avatar: const BotAvatarConfig(accentHex: '#D97706', emoji: '🧭'),
          defaultAgentId: 'claude',
          homeThreadId: 'th-narrow-home',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 1,
          activeTaskCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: fixedTestNow.toIso8601String(),
        );
        final item = BotItemSummary(
          id: 'item_narrow_1',
          botId: bot.id,
          hostId: hostId,
          number: 888,
          title: '是否允许对核心服务执行滚动升级并开启流量切分？',
          description: '所有自动化检查已经通过，需要你做最终拍板',
          status: BotItemStatus.needsYou,
          source: 'routine',
          version: 1,
          threadId: bot.homeThreadId,
          question: const BotItemQuestion(
            prompt: '请选择执行方案',
            options: <String>['立即滚动升级', '延后至维护窗口'],
            recommendedIndex: 0,
            allowFreeText: true,
          ),
          createdAt: fixedTestNow.toIso8601String(),
          updatedAt: fixedTestNow.toIso8601String(),
        );

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '窄屏测试主机',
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
                    buildTestProject(
                      id: 'proj-long',
                      name: '超长企业级微服务核心基础设施平台主仓库名称-production-cluster-v2',
                    ),
                  ],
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
                  bots: <BotSummary>[bot],
                  estop: const BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                BotItemListResult(items: <BotItemSummary>[item]).toJson(),
              );
            case RpcMethods.botTaskList:
              t.respondSuccess(
                req.id,
                const BotTaskListResult(tasks: <BotTaskSummary>[]).toJson(),
              );
            case RpcMethods.botRoutineList:
              t.respondSuccess(
                req.id,
                const BotRoutineListResult(
                  routines: <BotRoutineSummary>[],
                  recentRuns: <BotRoutineRunSummary>[],
                ).toJson(),
              );
            case RpcMethods.botTaskCreate:
              t.respondFailure(
                req.id,
                code: ErrorCode.conflict,
                message: '侧线程配额已满，请先归档旧任务',
              );
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'Unused test RPC',
              );
          }
        };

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
        var containerDisposed = false;
        void disposeContainerOnce() {
          if (!containerDisposed) {
            containerDisposed = true;
            container.dispose();
          }
        }

        addTearDown(disposeContainerOnce);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '窄屏测试主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-narrow',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        final keyboardInset = ValueNotifier<double>(0);
        addTearDown(keyboardInset.dispose);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: ValueListenableBuilder<double>(
              valueListenable: keyboardInset,
              builder: (context, bottomInset, _) {
                return MediaQuery(
                  data: MediaQueryData(
                    size: const Size(360, 640),
                    textScaler: const TextScaler.linear(1.3),
                    viewInsets: EdgeInsets.only(bottom: bottomInset),
                  ),
                  child: MaterialApp(
                    theme: PigcodeTheme.dark(),
                    builder: (context, child) => MediaQuery(
                      data: MediaQuery.of(context).copyWith(
                        textScaler: const TextScaler.linear(1.3),
                        viewInsets: EdgeInsets.only(bottom: bottomInset),
                      ),
                      child: child!,
                    ),
                    home: const AppShell(
                      autoBootstrap: false,
                      initialTab: AppShell.botsTab,
                    ),
                  ),
                );
              },
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        // Open BotDetailPage at 360px + 1.3x scale -> zero overflow.
        final botRow = find.byKey(const ValueKey<String>('bot-row-bot_narrow'));
        await tester.scrollUntilVisible(
          botRow,
          200,
          scrollable: find
              .descendant(
                of: find.byType(BotsPage),
                matching: find.byType(Scrollable),
              )
              .first,
        );
        await tester.tap(botRow);
        await tester.pumpAndSettle();
        expect(find.byType(BotDetailPage), findsOneWidget);
        expect(tester.takeException(), isNull);

        // Open _CreateSideTaskSheet and then raise virtual keyboard (viewInsets.bottom: 320) -> zero overflow!
        final newTaskButton = find.byKey(
          const ValueKey<String>('bot-detail-new-task-bot_narrow'),
        );
        await tester.scrollUntilVisible(
          newTaskButton,
          200,
          scrollable: find
              .descendant(
                of: find.byType(BotDetailPage),
                matching: find.byType(Scrollable),
              )
              .first,
        );
        await tester.tap(newTaskButton);
        await tester.pumpAndSettle();
        keyboardInset.value = 320;
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        // Trigger bot.task.create failure -> inline error banner renders inside sheet!
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-title-input')),
          '窄屏侧线程',
        );
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-prompt-input')),
          '执行检查',
        );
        await tester.pumpAndSettle();
        final submitSheet = find.byKey(
          const ValueKey<String>('create-side-task-submit-button'),
        );
        await tester.ensureVisible(submitSheet);
        await tester.tap(submitSheet);
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(
          find.byKey(const ValueKey<String>('create-side-task-error-banner')),
          findsOneWidget,
        );
        expect(find.textContaining('侧线程配额已满'), findsOneWidget);

        // Close sheet and scroll back to top -> BotDetailPage shows error banner; disconnect -> shows offline banner.
        Navigator.of(
          tester.element(
            find.byKey(const ValueKey<String>('create-side-task-title-input')),
          ),
        ).pop();
        keyboardInset.value = 0;
        await tester.pumpAndSettle();
        final detailErrorBanner = find.byKey(
          const ValueKey<String>('bot-detail-error-banner'),
        );
        await tester.scrollUntilVisible(
          detailErrorBanner,
          -200,
          scrollable: find
              .descendant(
                of: find.byType(BotDetailPage),
                matching: find.byType(Scrollable),
              )
              .first,
        );
        expect(detailErrorBanner, findsOneWidget);

        driver.simulateDisconnect('offline check');
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('bot-detail-offline-banner')),
          findsOneWidget,
        );
        expect(tester.takeException(), isNull);

        await tester.pumpWidget(const SizedBox.shrink());
        disposeContainerOnce();
      },
    );

    testWidgets(
      'syncs Review learnings, 8-digit DM Pairing, Multi-Bot Group Channels, and per-host ESTOP banners end-to-end',
      (tester) async {
        tester.view.physicalSize = const Size(430, 1200);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

        final store = InMemorySecureStore();
        final keyA = await testHostKeyPair(seedByte: 110);
        final keyB = await testHostKeyPair(seedByte: 111);
        final hostA = await keyA.fingerprintHex();
        final hostB = await keyB.fingerprintHex();

        final botA = BotSummary(
          id: 'bot_a_sync',
          hostId: hostA,
          name: 'Ops Guardian',
          slug: 'ops-guardian',
          title: '发布巡检',
          description: '主机 A 发布值守',
          avatar: const BotAvatarConfig(accentHex: '#0F766E', emoji: '🛡️'),
          defaultAgentId: 'claude',
          homeThreadId: 'th-a-home',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 0,
          activeTaskCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: fixedTestNow.toIso8601String(),
        );
        final botB = BotSummary(
          id: 'bot_b_sync',
          hostId: hostB,
          name: 'QA Watch',
          slug: 'qa-watch',
          title: '质量守护',
          description: '主机 B 回归值守',
          avatar: const BotAvatarConfig(accentHex: '#2563EB', emoji: '🧪'),
          defaultAgentId: 'claude',
          homeThreadId: 'th-b-home',
          permissionLevel: BotPermissionLevel.workspace,
          paused: false,
          needsYouCount: 0,
          activeTaskCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          updatedAt: fixedTestNow.toIso8601String(),
        );

        final pairing = BotConnectorPairingSummary(
          code: 'AB23CD45',
          connectorId: 'conn_tg_ops',
          connectorName: 'Telegram 值守群',
          botId: botA.id,
          hostId: hostA,
          kind: BotConnectorKind.telegram,
          senderId: 'tg_9001',
          senderLabel: '@oncall_lead',
          status: BotConnectorPairingStatus.pending,
          createdAt: fixedTestNow.toIso8601String(),
          expiresAt: fixedTestNow
              .add(const Duration(hours: 1))
              .toIso8601String(),
        );
        final learning = BotLearningProposal(
          id: 'lrn_ui_1',
          botId: botA.id,
          hostId: hostA,
          kind: BotLearningKind.memoryReplace,
          status: BotLearningStatus.pending,
          title: '灰度观察窗口调整',
          summary: '生产发布需要延长灰度观察至 20 分钟',
          targetDoc: 'MEMORY.md',
          oldText: '灰度观察 5 分钟后全量',
          proposedText: '灰度观察 20 分钟且错误率 < 0.1% 后再全量',
          factHash: 'hash_ui_1',
          createdAt: fixedTestNow.toIso8601String(),
          updatedAt: fixedTestNow.toIso8601String(),
        );
        final channel = BotChannelSummary(
          id: 'chan_ops_room',
          hostId: hostA,
          name: 'release-warroom',
          topic: '发版协同作战室',
          memberBotIds: <BotId>[botA.id],
          messageCount: 1,
          lastMessagePreview: '已完成预发冒烟测试',
          createdAt: fixedTestNow.toIso8601String(),
          updatedAt: fixedTestNow.toIso8601String(),
        );
        final channelMessages = <BotChannelMessage>[
          BotChannelMessage(
            id: 'cmsg_init_1',
            channelId: channel.id,
            hostId: hostA,
            authorKind: BotChannelAuthorKind.bot,
            authorBotId: botA.id,
            authorName: botA.name,
            text: '已完成预发冒烟测试',
            createdAt: '2026-11-30T11:50:00Z',
          ),
        ];

        BotConnectorPairingResolveParams? resolvedPairing;
        BotLearningDecideParams? decidedLearning;
        BotChannelSendParams? sentChannelMsg;
        BotEstopSetParams? releasedAuxEstop;
        var estopB = const BotEstopStatus(engaged: true, reason: '乙主机夜间维护急停');

        final rpcA = FakeRpcTransport();
        rpcA.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostA,
                  hostName: '甲主机',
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
            case RpcMethods.botConnectorPairingList:
              t.respondSuccess(
                req.id,
                BotConnectorPairingListResult(
                  requests: resolvedPairing == null
                      ? <BotConnectorPairingSummary>[pairing]
                      : const <BotConnectorPairingSummary>[],
                ).toJson(),
              );
            case RpcMethods.botConnectorPairingResolve:
              resolvedPairing = BotConnectorPairingResolveParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                BotConnectorPairingResolveResult(
                  request:
                      BotConnectorPairingSummary.fromJson(<String, Object?>{
                        ...pairing.toJson(),
                        'status': resolvedPairing!.approve
                            ? 'approved'
                            : 'rejected',
                      }),
                ).toJson(),
              );
            case RpcMethods.botLearningList:
              t.respondSuccess(
                req.id,
                BotLearningListResult(
                  proposals: decidedLearning == null
                      ? <BotLearningProposal>[learning]
                      : const <BotLearningProposal>[],
                  forgottenCount: 0,
                ).toJson(),
              );
            case RpcMethods.botLearningDecide:
              decidedLearning = BotLearningDecideParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                BotLearningDecideResult(
                  proposal: BotLearningProposal.fromJson(<String, Object?>{
                    ...learning.toJson(),
                    'status': decidedLearning!.approve
                        ? 'approved'
                        : 'rejected',
                  }),
                ).toJson(),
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
                BotChannelMessagesResult(messages: channelMessages).toJson(),
              );
            case RpcMethods.botChannelSend:
              sentChannelMsg = BotChannelSendParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              final userMsg = BotChannelMessage(
                id: 'cmsg_user_2',
                channelId: sentChannelMsg!.channelId,
                hostId: hostA,
                authorKind: BotChannelAuthorKind.user,
                authorName: 'You',
                text: sentChannelMsg!.text,
                mentionedBotIds: sentChannelMsg!.explicitMentionBotIds,
                createdAt: '2026-11-30T11:55:00Z',
              );
              channelMessages.add(userMsg);
              t.respondSuccess(
                req.id,
                BotChannelSendResult(
                  message: userMsg,
                  dispatchedBotIds: sentChannelMsg!.explicitMentionBotIds,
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

        final rpcB = FakeRpcTransport();
        rpcB.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostB,
                  hostName: '乙主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 0,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                BotListResult(bots: <BotSummary>[botB], estop: estopB).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            case RpcMethods.botEstopSet:
              releasedAuxEstop = BotEstopSetParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              estopB = BotEstopStatus(
                engaged: releasedAuxEstop!.engaged,
                reason: releasedAuxEstop!.reason,
              );
              t.respondSuccess(req.id, estopB.toJson());
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'Unused',
              );
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (index) =>
              FakeHostConnectionDriver(transport: index == 0 ? rpcA : rpcB),
        );
        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            clockProvider.overrideWithValue(() => fixedTestNow),
          ],
        );
        var disposed = false;
        void disposeOnce() {
          if (!disposed) {
            disposed = true;
            container.dispose();
          }
        }

        addTearDown(disposeOnce);

        for (final entry in [(hostA, keyA, '甲主机'), (hostB, keyB, '乙主机')]) {
          await container
              .read(hostProfilesProvider.notifier)
              .savePairedHost(
                hostId: entry.$1,
                hostName: entry.$3,
                hostPublicKey: entry.$2.publicKeyBase64Url,
                relayUrl: 'wss://relay.example.com/ws/v1/connect',
                relayToken: 'tok-sync-ui',
              );
        }
        await container.read(connectionProvider.notifier).connectToHost(hostA);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const AppShell(
                autoBootstrap: false,
                initialTab: AppShell.botsTab,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // 1. Bots tab badge counts 1 pending pairing + 1 pending learning = 2.
        final botsTab = find.byKey(const ValueKey<String>('nav-bots-tab'));
        expect(
          find.descendant(of: botsTab, matching: find.text('2')),
          findsOneWidget,
        );

        // 2. Auxiliary host ESTOP banner renders & releases directly on Host B!
        expect(find.text('乙主机夜间维护急停'), findsOneWidget);
        await tester.tap(
          find.byKey(const ValueKey<String>('bots-estop-release-button')),
        );
        await tester.pumpAndSettle();
        expect(releasedAuxEstop?.engaged, isFalse);
        expect(find.text('乙主机夜间维护急停'), findsNothing);

        // 3. 8-digit DM Pairing card renders code & approves into whitelist.
        expect(find.text('待批准私聊配对'), findsOneWidget);
        expect(find.text('AB23CD45'), findsOneWidget);
        final approvePairing = find.byKey(
          const ValueKey<String>('bot-pairing-approve-AB23CD45'),
        );
        await tester.ensureVisible(approvePairing);
        await tester.tap(approvePairing);
        await tester.pumpAndSettle();
        expect(resolvedPairing?.code, equals('AB23CD45'));
        expect(resolvedPairing?.approve, isTrue);
        expect(find.text('AB23CD45'), findsNothing);
        expect(
          find.descendant(of: botsTab, matching: find.text('1')),
          findsOneWidget,
        );

        // 4. Review learnings card displays oldText + proposedText and approves cleanly.
        expect(find.text('待审核学习'), findsOneWidget);
        expect(find.text('灰度观察 5 分钟后全量'), findsOneWidget);
        expect(find.text('灰度观察 20 分钟且错误率 < 0.1% 后再全量'), findsOneWidget);
        final approveLearning = find.byKey(
          const ValueKey<String>('bot-learning-approve-lrn_ui_1'),
        );
        await tester.ensureVisible(approveLearning);
        await tester.tap(approveLearning);
        await tester.pumpAndSettle();
        expect(decidedLearning?.proposalId, equals('lrn_ui_1'));
        expect(decidedLearning?.approve, isTrue);
        expect(find.text('灰度观察窗口调整'), findsNothing);

        // 5. Multi-Bot Group Channel opens BotChannelPage, inserts @mention & sends message!
        final channelRow = find.byKey(
          const ValueKey<String>('bot-channel-row-chan_ops_room'),
        );
        await tester.ensureVisible(channelRow);
        await tester.tap(channelRow);
        await tester.pumpAndSettle();
        expect(find.byType(BotChannelPage), findsOneWidget);
        expect(find.text('已完成预发冒烟测试'), findsOneWidget);

        await tester.tap(
          find.byKey(const ValueKey<String>('bot-channel-mention-bot_a_sync')),
        );
        await tester.pumpAndSettle();
        await tester.enterText(
          find.byKey(const ValueKey<String>('bot-channel-input')),
          '@ops-guardian 启动灰度发布',
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('bot-channel-send-button')),
        );
        await tester.pumpAndSettle();

        expect(sentChannelMsg?.channelId, equals('chan_ops_room'));
        expect(
          sentChannelMsg?.explicitMentionBotIds,
          equals(<BotId>['bot_a_sync']),
        );
        expect(find.text('@ops-guardian 启动灰度发布'), findsOneWidget);

        await tester.pumpWidget(const SizedBox.shrink());
        disposeOnce();
      },
    );

    testWidgets(
      'BOT-02/04/05/07: side-task dir hint + non-Git, BotDetail new topic & compact, BotChannel pagination, preview, duplicate-name chips & retry',
      (tester) async {
        tester.view.physicalSize = const Size(430, 1050);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 118);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final botA = BotSummary(
          id: 'bot_dup_a',
          hostId: hostId,
          slug: 'dup-alpha',
          name: '同名巡检员',
          defaultAgentId: 'codex',
          permissionLevel: BotPermissionLevel.workspace,
          avatar: const BotAvatarConfig(emoji: '🤖'),
          title: '主节点',
          description: '',
          homeThreadId: 'th_dup_home_1',
          activeTaskCount: 0,
          needsYouCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          paused: false,
          updatedAt: fixedTestNow.toIso8601String(),
        );
        final botB = BotSummary(
          id: 'bot_dup_b',
          hostId: hostId,
          slug: 'dup-beta',
          name: '同名巡检员',
          defaultAgentId: 'codex',
          permissionLevel: BotPermissionLevel.workspace,
          avatar: const BotAvatarConfig(emoji: '⚡'),
          title: '备节点',
          description: '',
          homeThreadId: 'th_dup_home_2',
          activeTaskCount: 0,
          needsYouCount: 0,
          mainUnread: false,
          sideUnreadDot: false,
          paused: false,
          updatedAt: fixedTestNow.toIso8601String(),
        );
        final channel = BotChannelSummary(
          id: 'chn_ui_review',
          hostId: hostId,
          name: 'qa-review',
          topic: '端到端验收',
          memberBotIds: <BotId>[botA.id, botB.id],
          defaultBotId: botA.id,
          messageCount: 2,
          createdAt: fixedTestNow.toIso8601String(),
          updatedAt: fixedTestNow.toIso8601String(),
        );
        final nonGitProj = ProjectSummary(
          id: 'proj_nongit',
          name: 'DocsOnly',
          rootPath: '/tmp/docs-only',
          isGit: false,
          createdAt: fixedTestNow.toIso8601String(),
        );

        BotTaskCreateParams? capturedTaskCreate;
        BotChannelRetryParams? capturedRetry;
        var compactCalled = false;
        var loadedOlder = false;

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
                ProjectListResult(
                  projects: <ProjectSummary>[nonGitProj],
                ).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                const ThreadListResult(threads: <ThreadSummary>[]).toJson(),
              );
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                BotListResult(
                  bots: <BotSummary>[botA, botB],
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
                const BotTaskListResult(tasks: <BotTaskSummary>[]).toJson(),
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
                  channels: <BotChannelSummary>[channel],
                ).toJson(),
              );
            case RpcMethods.botTaskCreate:
              capturedTaskCreate = BotTaskCreateParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                BotTaskCreateResult(
                  task: BotTaskSummary(
                    threadId: 'th_side_created',
                    botId: botA.id,
                    hostId: hostId,
                    title: capturedTaskCreate!.title,
                    state: BotTaskState.running,
                    unread: false,
                    updatedAt: fixedTestNow.toIso8601String(),
                  ),
                ).toJson(),
              );
            case RpcMethods.threadCompact:
              compactCalled = true;
              t.respondSuccess(
                req.id,
                const ThreadCompactResult(
                  compacted: false,
                  mode: 'noop',
                  message: '当前上下文暂无可压缩内容',
                ).toJson(),
              );
            case RpcMethods.botChannelMessages:
              final p = BotChannelMessagesParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              if (p.beforeMessageId != null) {
                loadedOlder = true;
                t.respondSuccess(
                  req.id,
                  BotChannelMessagesResult(
                    hasMore: false,
                    messages: <BotChannelMessage>[
                      BotChannelMessage(
                        id: 'cmsg_old_1',
                        channelId: channel.id,
                        hostId: hostId,
                        authorKind: BotChannelAuthorKind.user,
                        authorName: '你',
                        text: '更早的一条历史消息',
                        createdAt: fixedTestNow
                            .subtract(const Duration(minutes: 10))
                            .toIso8601String(),
                      ),
                    ],
                  ).toJson(),
                );
              } else {
                t.respondSuccess(
                  req.id,
                  BotChannelMessagesResult(
                    hasMore: true,
                    nextBeforeMessageId: 'cmsg_latest_1',
                    messages: <BotChannelMessage>[
                      BotChannelMessage(
                        id: 'cmsg_latest_1',
                        channelId: channel.id,
                        hostId: hostId,
                        authorKind: BotChannelAuthorKind.user,
                        authorName: '你',
                        text: '@dup-beta 排查日志',
                        dispatches: <BotChannelDispatch>[
                          BotChannelDispatch(
                            id: 'disp_ui_fail',
                            hostId: hostId,
                            channelId: channel.id,
                            sourceMessageId: 'cmsg_latest_1',
                            botId: botB.id,
                            botName: botB.name,
                            status: BotChannelDispatchStatus.failed,
                            reason: '网络超时',
                            createdAt: fixedTestNow.toIso8601String(),
                            updatedAt: fixedTestNow.toIso8601String(),
                          ),
                        ],
                        createdAt: fixedTestNow.toIso8601String(),
                      ),
                    ],
                  ).toJson(),
                );
              }
            case RpcMethods.botChannelRetry:
              capturedRetry = BotChannelRetryParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                BotChannelRetryResult(
                  dispatches: <BotChannelDispatch>[
                    BotChannelDispatch(
                      id: 'disp_ui_fail',
                      hostId: hostId,
                      channelId: channel.id,
                      sourceMessageId: 'cmsg_latest_1',
                      botId: botB.id,
                      botName: botB.name,
                      status: BotChannelDispatchStatus.running,
                      createdAt: fixedTestNow.toIso8601String(),
                      updatedAt: fixedTestNow
                          .add(const Duration(seconds: 5))
                          .toIso8601String(),
                    ),
                  ],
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
              relayToken: 'tok',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await container.read(sidebarProvider.notifier).refresh();
        await container.read(botsProvider.notifier).refresh();
        await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 40)),
        );

        // 1. Verify BotDetailPage: BOT-04 buttons + BOT-02 BotHome default dir hint & `useWorktree == null`.
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: BotDetailPage(botId: botA.id, hostId: hostId),
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(ValueKey<String>('bot-detail-new-topic-${botA.id}')),
          findsOneWidget,
        );
        expect(
          find.byKey(ValueKey<String>('bot-detail-compact-home-${botA.id}')),
          findsOneWidget,
        );
        await tester.tap(
          find.byKey(ValueKey<String>('bot-detail-compact-home-${botA.id}')),
        );
        await tester.pumpAndSettle();
        expect(compactCalled, isTrue);
        expect(find.text('当前上下文暂无可压缩内容'), findsOneWidget);

        await tester.tap(
          find.byKey(ValueKey<String>('bot-detail-new-task-${botA.id}')),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('create-side-task-dir-hint')),
          findsOneWidget,
        );
        expect(find.textContaining('BotHome'), findsOneWidget);
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-title-input')),
          'BotHome 巡检',
        );
        await tester.enterText(
          find.byKey(const ValueKey<String>('create-side-task-prompt-input')),
          '汇总待办事项',
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('create-side-task-submit-button')),
        );
        await tester.pumpAndSettle();
        expect(capturedTaskCreate?.projectId, isNull);
        expect(capturedTaskCreate?.useWorktree, isNull);

        // 2. Verify BotChannelPage: duplicate-name `@name (@slug)` chips, recipient preview, load-older & dispatch retry!
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              key: const ValueKey<String>('bot-channel-app'),
              theme: PigcodeTheme.light(),
              home: BotChannelPage(hostId: hostId, channelId: channel.id),
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(find.text('@同名巡检员 (@dup-alpha)'), findsOneWidget);
        expect(find.text('@同名巡检员 (@dup-beta)'), findsOneWidget);
        expect(
          find.byKey(const ValueKey<String>('bot-channel-recipient-preview')),
          findsOneWidget,
        );
        expect(find.textContaining('默认由协调者处理'), findsOneWidget);
        expect(find.textContaining('网络超时'), findsOneWidget);

        // Tap top "加载更早消息" button -> loads older message without crash.
        await tester.tap(
          find.byKey(const ValueKey<String>('bot-channel-load-older-button')),
        );
        await tester.pumpAndSettle();
        expect(loadedOlder, isTrue);
        expect(find.text('更早的一条历史消息'), findsOneWidget);

        // Tap per-Bot retry button -> emits `bot.channel.retry` and surfaces live working strip!
        final retryBtn = find.byKey(
          ValueKey<String>('bot-channel-retry-cmsg_latest_1-${botB.id}'),
        );
        await tester.ensureVisible(retryBtn);
        await tester.tap(retryBtn);
        // Active working strip renders a spinning CircularProgressIndicator, so pump a bounded frame.
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 50));
        expect(capturedRetry?.messageId, equals('cmsg_latest_1'));
        expect(capturedRetry?.botId, equals(botB.id));
        expect(
          find.byKey(const ValueKey<String>('bot-channel-working-strip')),
          findsOneWidget,
        );
      },
    );
  });
}
