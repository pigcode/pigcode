import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

BotSummary _buildBot({
  required String id,
  required String hostId,
  required String name,
  String? slug,
  String? homeThreadId,
  int needsYouCount = 0,
  int activeTaskCount = 0,
  bool paused = false,
  bool sideUnreadDot = false,
  String? updatedAt,
}) {
  return BotSummary(
    id: id,
    hostId: hostId,
    name: name,
    slug: slug ?? name.toLowerCase(),
    title: '值守助手',
    description: '自动化巡检与决策助手',
    avatar: const BotAvatarConfig(accentHex: '#2563EB', emoji: '🤖'),
    defaultAgentId: 'claude',
    homeThreadId: homeThreadId ?? 'th-home-$id',
    permissionLevel: BotPermissionLevel.workspace,
    paused: paused,
    needsYouCount: needsYouCount,
    activeTaskCount: activeTaskCount,
    mainUnread: false,
    sideUnreadDot: sideUnreadDot,
    updatedAt: updatedAt ?? fixedTestNow.toIso8601String(),
  );
}

BotItemSummary _buildItem({
  required String id,
  required String botId,
  required String hostId,
  required int number,
  required String title,
  BotItemStatus status = BotItemStatus.needsYou,
  int version = 1,
  String? snoozedUntil,
  String? threadId,
  BotItemQuestion? question,
  String? updatedAt,
}) {
  return BotItemSummary(
    id: id,
    botId: botId,
    hostId: hostId,
    number: number,
    title: title,
    description: '需要主人决策：$title',
    status: status,
    source: 'routine',
    version: version,
    snoozedUntil: snoozedUntil,
    threadId: threadId ?? 'th-home-$botId',
    question:
        question ??
        const BotItemQuestion(
          prompt: '是否批准执行发布前检查？',
          options: <String>['批准执行', '暂缓发布'],
          recommendedIndex: 0,
          allowFreeText: true,
        ),
    createdAt: fixedTestNow.toIso8601String(),
    updatedAt: updatedAt ?? fixedTestNow.toIso8601String(),
  );
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  group('BotsNotifier', () {
    test(
      'hydrates bots & items, enforces version guard, filters snoozed items via clockProvider, and dispatches Mobile RPCs',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 91);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        var currentNow = fixedTestNow;

        final bot1 = _buildBot(
          id: 'bot_1',
          hostId: hostId,
          name: 'Release Watch',
          needsYouCount: 2,
        );
        final activeItem = _buildItem(
          id: 'item_active',
          botId: 'bot_1',
          hostId: hostId,
          number: 7,
          title: '确认升级依赖版本',
          version: 2,
          updatedAt: '2026-11-30T11:55:00Z',
        );
        final snoozedItem = _buildItem(
          id: 'item_snoozed',
          botId: 'bot_1',
          hostId: hostId,
          number: 8,
          title: '稍后处理的告警',
          version: 1,
          // Snoozed until 30 minutes after fixedTestNow.
          snoozedUntil: fixedTestNow
              .add(const Duration(minutes: 30))
              .toIso8601String(),
          updatedAt: '2026-11-30T11:58:00Z',
        );
        final routine1 = BotRoutineSummary(
          id: 'rtn_1',
          botId: 'bot_1',
          hostId: hostId,
          name: '每日构建巡检',
          enabled: true,
          triggerKind: BotRoutineTriggerKind.cron,
          scheduleSpec: '0 9 * * *',
          timezone: 'Asia/Shanghai',
          prompt: '检查构建状态',
          sessionMode: BotRoutineSessionMode.isolated,
          missedRunPolicy: BotRoutineMissedPolicy.skip,
          consecutiveFailures: 0,
          updatedAt: fixedTestNow.toIso8601String(),
        );

        BotItemAnswerParams? capturedAnswer;
        BotItemSnoozeParams? capturedSnooze;
        BotRoutineToggleParams? capturedToggle;
        BotEstopSetParams? capturedEstop;
        BotTaskCreateParams? capturedTaskCreate;
        BotTaskArchiveParams? capturedTaskArchive;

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
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                BotListResult(
                  bots: <BotSummary>[bot1],
                  estop: const BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                BotItemListResult(
                  items: <BotItemSummary>[activeItem, snoozedItem],
                ).toJson(),
              );
            case RpcMethods.botTaskList:
              t.respondSuccess(
                req.id,
                const BotTaskListResult(tasks: <BotTaskSummary>[]).toJson(),
              );
            case RpcMethods.botRoutineList:
              t.respondSuccess(
                req.id,
                BotRoutineListResult(
                  routines: <BotRoutineSummary>[routine1],
                  recentRuns: const <BotRoutineRunSummary>[],
                ).toJson(),
              );
            case RpcMethods.botItemAnswer:
              capturedAnswer = BotItemAnswerParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                BotItemAnswerResult(
                  item: _buildItem(
                    id: capturedAnswer!.itemId,
                    botId: 'bot_1',
                    hostId: hostId,
                    number: 7,
                    title: '确认升级依赖版本',
                    status: BotItemStatus.working,
                    version: 3,
                  ),
                ).toJson(),
              );
            case RpcMethods.botItemSnooze:
              capturedSnooze = BotItemSnoozeParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                BotItemSnoozeResult(
                  item: _buildItem(
                    id: capturedSnooze!.itemId,
                    botId: 'bot_1',
                    hostId: hostId,
                    number: 8,
                    title: '稍后处理的告警',
                    status: BotItemStatus.needsYou,
                    version: 2,
                    snoozedUntil: currentNow
                        .add(Duration(minutes: capturedSnooze!.snoozeMinutes))
                        .toIso8601String(),
                  ),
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
                    botId: capturedTaskCreate!.botId,
                    hostId: hostId,
                    threadId: 'th-side-1',
                    title: capturedTaskCreate!.title,
                    state: BotTaskState.running,
                    unread: false,
                    worktreeId: 'wt-1',
                    updatedAt: currentNow.toIso8601String(),
                  ),
                ).toJson(),
              );
            case RpcMethods.botTaskArchive:
              capturedTaskArchive = BotTaskArchiveParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                BotTaskArchiveResult(
                  task: BotTaskSummary(
                    botId: capturedTaskArchive!.botId,
                    hostId: hostId,
                    threadId: capturedTaskArchive!.threadId,
                    title: '排查失败测试',
                    state: capturedTaskArchive!.archived
                        ? BotTaskState.archived
                        : BotTaskState.idle,
                    unread: false,
                    worktreeId: 'wt-1',
                    updatedAt: currentNow.toIso8601String(),
                  ),
                ).toJson(),
              );
            case RpcMethods.botRoutineToggle:
              capturedToggle = BotRoutineToggleParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                BotRoutineToggleResult(
                  routine: BotRoutineSummary(
                    id: routine1.id,
                    botId: routine1.botId,
                    hostId: routine1.hostId,
                    name: routine1.name,
                    enabled: capturedToggle!.enabled,
                    triggerKind: routine1.triggerKind,
                    scheduleSpec: routine1.scheduleSpec,
                    timezone: routine1.timezone,
                    prompt: routine1.prompt,
                    sessionMode: routine1.sessionMode,
                    missedRunPolicy: routine1.missedRunPolicy,
                    consecutiveFailures: 0,
                    updatedAt: currentNow.toIso8601String(),
                  ),
                ).toJson(),
              );
            case RpcMethods.botRoutineRunNow:
              final params = BotRoutineIdParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                BotRoutineRunNowResult(
                  run: BotRoutineRunSummary(
                    id: 'rrun_manual_1',
                    routineId: params.routineId,
                    scheduledInstant: currentNow.toIso8601String(),
                    startedAt: currentNow.toIso8601String(),
                    status: BotRoutineRunStatus.quietOk,
                  ),
                ).toJson(),
              );
            case RpcMethods.botEstopSet:
              capturedEstop = BotEstopSetParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                BotEstopStatus(
                  engaged: capturedEstop!.engaged,
                  reason: capturedEstop!.reason,
                  updatedAt: currentNow.toIso8601String(),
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
            clockProvider.overrideWithValue(() => currentNow),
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
              relayToken: 'tok-bots',
            );

        container.read(botsProvider);
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 20));

        // 1. Hydration excludes currently snoozed item from NeedsYou count.
        var state = container.read(botsProvider);
        expect(state.bots, hasLength(1));
        expect(state.needsYouCount(currentNow), equals(1));
        expect(state.botNeedsYouCount('bot_1', currentNow), equals(1));
        expect(
          state.activeNeedsYouItems(currentNow).map((i) => i.id),
          equals(<String>['item_active']),
        );

        // Advancing clock past snoozedUntil resurfaces the snoozed item.
        final afterSnooze = fixedTestNow.add(const Duration(minutes: 45));
        expect(state.needsYouCount(afterSnooze), equals(2));

        // 2. Answer active item -> status moves NeedsYou -> Working (version 3).
        final answered = await container
            .read(botsProvider.notifier)
            .answerItem(
              itemId: 'item_active',
              selectedOptionIndex: 0,
              expectedVersion: 2,
            );
        expect(answered?.status, equals(BotItemStatus.working));
        expect(capturedAnswer?.expectedVersion, equals(2));
        expect(capturedAnswer?.selectedOptionIndex, equals(0));
        expect(
          container.read(botsProvider).needsYouCount(currentNow),
          equals(0),
        );

        // 3. Stale out-of-order BotItemChanged (version 2 < 3) MUST be ignored!
        transport.deliverNotification(
          RpcNotifications.botItemChanged,
          BotItemChangedParams(item: activeItem).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(
          container.read(botsProvider).findItem('item_active')?.version,
          equals(3),
        );
        expect(
          container.read(botsProvider).needsYouCount(currentNow),
          equals(0),
        );

        // 4. Snooze item when clock advances -> snoozes again cleanly.
        currentNow = afterSnooze;
        expect(
          container.read(botsProvider).needsYouCount(currentNow),
          equals(1),
        );
        await container
            .read(botsProvider.notifier)
            .snoozeItem(itemId: 'item_snoozed', snoozeMinutes: 60);
        expect(capturedSnooze?.snoozeMinutes, equals(60));
        expect(
          container.read(botsProvider).needsYouCount(currentNow),
          equals(0),
        );

        // 5. Load bot details, toggle routine, trigger manual quiet run -> ZERO badge inflation!
        await container.read(botsProvider.notifier).loadBotDetails('bot_1');
        expect(
          container.read(botsProvider).routinesForBot('bot_1')?.routines,
          hasLength(1),
        );
        await container
            .read(botsProvider.notifier)
            .toggleRoutine(routineId: 'rtn_1', enabled: false);
        expect(capturedToggle?.enabled, isFalse);
        expect(
          container
              .read(botsProvider)
              .routinesForBot('bot_1')
              ?.routines
              .single
              .enabled,
          isFalse,
        );

        await container
            .read(botsProvider.notifier)
            .runRoutineNow(routineId: 'rtn_1');
        transport.deliverNotification(
          RpcNotifications.botRoutineRunChanged,
          BotRoutineRunChangedParams(
            botId: 'bot_1',
            run: BotRoutineRunSummary(
              id: 'rrun_silent_2',
              routineId: 'rtn_1',
              scheduledInstant: currentNow.toIso8601String(),
              startedAt: currentNow.toIso8601String(),
              status: BotRoutineRunStatus.skippedPrecheck,
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(
          container.read(botsProvider).routinesForBot('bot_1')?.recentRuns,
          hasLength(2),
        );
        expect(
          container.read(botsProvider).needsYouCount(currentNow),
          equals(0),
        );

        // 6. Create & archive side task + live bot.task.changed notification.
        final createdTask = await container
            .read(botsProvider.notifier)
            .createSideTask(
              botId: 'bot_1',
              title: '排查失败测试',
              prompt: '定位并修复 CI 失败',
              useWorktree: true,
            );
        expect(createdTask?.threadId, equals('th-side-1'));
        expect(container.read(botsProvider).tasksForBot('bot_1'), hasLength(1));

        await container
            .read(botsProvider.notifier)
            .archiveSideTask(
              botId: 'bot_1',
              threadId: 'th-side-1',
              archived: true,
            );
        expect(
          container.read(botsProvider).tasksForBot('bot_1').single.state,
          equals(BotTaskState.archived),
        );

        transport.deliverNotification(
          RpcNotifications.botTaskChanged,
          BotTaskChangedParams(
            task: BotTaskSummary(
              botId: 'bot_1',
              hostId: hostId,
              threadId: 'th-side-2',
              title: '远端推送侧线程',
              state: BotTaskState.running,
              unread: true,
              updatedAt: currentNow.toIso8601String(),
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(container.read(botsProvider).tasksForBot('bot_1'), hasLength(2));

        // 7. Global ESTOP RPC + live bot.estop.changed notification.
        await container
            .read(botsProvider.notifier)
            .setEstop(engaged: true, reason: 'night pause');
        expect(capturedEstop?.engaged, isTrue);
        expect(capturedEstop?.reason, equals('night pause'));
        expect(container.read(botsProvider).estop.engaged, isTrue);

        transport.deliverNotification(
          RpcNotifications.botEstopChanged,
          const BotEstopChangedParams(
            estop: BotEstopStatus(engaged: false),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(container.read(botsProvider).estop.engaged, isFalse);

        // 8. Live bot.changed(removed: true) cascades cleanup of bot, items, tasks, routines.
        container.read(botsProvider.notifier).focusItem('item_snoozed');
        transport.deliverNotification(
          RpcNotifications.botChanged,
          BotChangedParams(bot: bot1, removed: true).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        state = container.read(botsProvider);
        expect(state.bots, isEmpty);
        expect(state.items, isEmpty);
        expect(state.tasksByBot, isEmpty);
        expect(state.routinesByBot, isEmpty);
        expect(state.focusedItemId, isNull);
      },
    );

    test(
      'eagerly hydrates active side tasks during refresh and partitions Bot vs thread approvals cleanly',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 92);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();

        final botWithTasks = _buildBot(
          id: 'bot_active',
          hostId: hostId,
          name: 'Build Guard',
          activeTaskCount: 1,
        );
        final itemOnSpecialThread = _buildItem(
          id: 'item_special',
          botId: botWithTasks.id,
          hostId: hostId,
          number: 2,
          title: '处理构建告警',
          threadId: 'th-item-thread-1',
        );

        var botTaskListCalls = 0;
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
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                BotListResult(
                  bots: <BotSummary>[botWithTasks],
                  estop: const BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                BotItemListResult(
                  items: <BotItemSummary>[itemOnSpecialThread],
                ).toJson(),
              );
            case RpcMethods.botTaskList:
              botTaskListCalls += 1;
              t.respondSuccess(
                req.id,
                BotTaskListResult(
                  tasks: <BotTaskSummary>[
                    BotTaskSummary(
                      botId: botWithTasks.id,
                      hostId: hostId,
                      threadId: 'th-side-hydrated',
                      title: '侧线程排查',
                      state: BotTaskState.running,
                      unread: false,
                      updatedAt: fixedTestNow.toIso8601String(),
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
              relayToken: 'tok-hydrate',
            );

        container.read(botsProvider);
        container.read(approvalProvider);
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 25));

        final botsState = container.read(botsProvider);
        expect(botTaskListCalls, equals(1));
        expect(botsState.isBotThread(botWithTasks.homeThreadId!), isTrue);
        expect(botsState.isBotThread('th-side-hydrated'), isTrue);
        expect(botsState.isBotThread('th-item-thread-1'), isTrue);
        expect(botsState.isBotThread('th-regular-user'), isFalse);
        expect(
          botsState.findBotByThreadId('th-side-hydrated')?.id,
          equals(botWithTasks.id),
        );

        // Deliver one pending approval on Bot side thread + one on user thread.
        transport.deliverNotification(
          RpcNotifications.requestPending,
          RequestPendingParams(
            request: PendingRequestView(
              id: 'req-bot-side',
              threadId: 'th-side-hydrated',
              runId: 'run-1',
              kind: PendingRequestKind.approval,
              createdAt: fixedTestNow.toIso8601String(),
              approval: const ApprovalPayload(toolName: 'bash'),
            ),
          ).toJson(),
        );
        transport.deliverNotification(
          RpcNotifications.requestPending,
          RequestPendingParams(
            request: PendingRequestView(
              id: 'req-user-1',
              threadId: 'th-regular-user',
              runId: 'run-2',
              kind: PendingRequestKind.approval,
              createdAt: fixedTestNow.toIso8601String(),
              approval: const ApprovalPayload(toolName: 'edit'),
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));

        final approval = container.read(approvalProvider);
        final botPendingCount = approval.allPending
            .where((req) => botsState.isBotThread(req.threadId))
            .length;
        final threadPendingCount = approval.pendingCount - botPendingCount;
        expect(approval.pendingCount, equals(2));
        expect(botPendingCount, equals(1));
        expect(threadPendingCount, equals(1));
      },
    );

    test(
      'isolates ABA reconnect sessions, clears locks on disconnect, clears focusedItemId on host switch, and prunes removed host cache',
      () async {
        final store = InMemorySecureStore();
        final hostKeyA = await testHostKeyPair(seedByte: 93);
        final hostIdA = await hostKeyA.fingerprintHex();
        final hostKeyB = await testHostKeyPair(seedByte: 94);
        final hostIdB = await hostKeyB.fingerprintHex();

        final transportA1 = FakeRpcTransport();
        final transportA2 = FakeRpcTransport();
        final transportB = FakeRpcTransport();
        final driverA1 = FakeHostConnectionDriver(transport: transportA1);
        final driverA2 = FakeHostConnectionDriver(transport: transportA2);
        final driverB = FakeHostConnectionDriver(transport: transportB);

        final drivers = <FakeHostConnectionDriver>[driverA1, driverA2, driverB];
        final botA = _buildBot(id: 'bot_a', hostId: hostIdA, name: 'Bot A');
        final itemA = _buildItem(
          id: 'item_a',
          botId: 'bot_a',
          hostId: hostIdA,
          number: 1,
          title: 'Host A 决策',
        );
        final botB = _buildBot(id: 'bot_b', hostId: hostIdB, name: 'Bot B');

        String? deferredAnswerIdA1;
        String? deferredCreateTaskIdA1;
        String? deferredEstopIdA1;
        String? deferredAnswerIdA2;

        void wireCommon(
          FakeRpcTransport t, {
          required String hostId,
          required List<BotSummary> bots,
          required List<BotItemSummary> items,
          required void Function(RpcRequest req, FakeRpcTransport tr) onCustom,
        }) {
          t.onRequest = (req, tr) {
            switch (req.method) {
              case RpcMethods.hostStatus:
                tr.respondSuccess(
                  req.id,
                  HostStatusResult(
                    hostId: hostId,
                    hostName: 'Host',
                    protocolVersion: 1,
                    runtime: 'pigcode-host',
                    activeRuns: 0,
                    pendingRequests: 0,
                  ).toJson(),
                );
              case RpcMethods.botList:
                tr.respondSuccess(
                  req.id,
                  BotListResult(
                    bots: bots,
                    estop: const BotEstopStatus(engaged: false),
                  ).toJson(),
                );
              case RpcMethods.botItemList:
                tr.respondSuccess(
                  req.id,
                  BotItemListResult(items: items).toJson(),
                );
              default:
                onCustom(req, tr);
            }
          };
        }

        wireCommon(
          transportA1,
          hostId: hostIdA,
          bots: <BotSummary>[botA],
          items: <BotItemSummary>[itemA],
          onCustom: (req, tr) {
            if (req.method == RpcMethods.botItemAnswer) {
              deferredAnswerIdA1 = req.id;
            } else if (req.method == RpcMethods.botTaskCreate) {
              deferredCreateTaskIdA1 = req.id;
            } else if (req.method == RpcMethods.botEstopSet) {
              deferredEstopIdA1 = req.id;
            }
          },
        );
        wireCommon(
          transportA2,
          hostId: hostIdA,
          bots: <BotSummary>[botA],
          items: <BotItemSummary>[itemA],
          onCustom: (req, tr) {
            if (req.method == RpcMethods.botItemAnswer) {
              deferredAnswerIdA2 = req.id;
            }
          },
        );
        wireCommon(
          transportB,
          hostId: hostIdB,
          bots: <BotSummary>[botB],
          items: const <BotItemSummary>[],
          onCustom: (_, _) {},
        );

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (index) => drivers[index],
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
              hostId: hostIdA,
              hostName: 'Host A',
              hostPublicKey: hostKeyA.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-a',
            );
        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostIdB,
              hostName: 'Host B',
              hostPublicKey: hostKeyB.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-b',
            );

        container.read(botsProvider);
        await container
            .read(connectionProvider.notifier)
            .connectToHost(hostIdA);
        await Future<void>.delayed(const Duration(milliseconds: 20));
        container.read(botsProvider.notifier).focusItem('item_a');

        // Start 3 in-flight mutations in Session 1.
        final answerFuture1 = container
            .read(botsProvider.notifier)
            .answerItem(itemId: 'item_a', selectedOptionIndex: 0);
        final createFuture1 = container
            .read(botsProvider.notifier)
            .createSideTask(botId: 'bot_a', title: 'S1 task', prompt: 'run');
        final estopFuture1 = container
            .read(botsProvider.notifier)
            .setEstop(engaged: true, reason: 'stale');
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(deferredAnswerIdA1, isNotNull);
        expect(deferredCreateTaskIdA1, isNotNull);
        expect(deferredEstopIdA1, isNotNull);
        expect(container.read(botsProvider).isSubmittingItem('item_a'), isTrue);
        expect(container.read(botsProvider).isCreatingTask('bot_a'), isTrue);
        expect(container.read(botsProvider).isSubmittingEstop, isTrue);

        // Disconnect Session 1 -> all locks MUST clear immediately.
        driverA1.simulateDisconnect('network drop');
        await Future<void>.delayed(const Duration(milliseconds: 10));
        final afterDisconnect = container.read(botsProvider);
        expect(afterDisconnect.submittingItemIds, isEmpty);
        expect(afterDisconnect.creatingTaskBotIds, isEmpty);
        expect(afterDisconnect.isSubmittingEstop, isFalse);
        expect(afterDisconnect.errorMessage, isNull);

        // Reconnect SAME host A (Session 2) and start a new answerItem in Session 2.
        await container
            .read(connectionProvider.notifier)
            .connectToHost(hostIdA);
        await Future<void>.delayed(const Duration(milliseconds: 20));
        final answerFuture2 = container
            .read(botsProvider.notifier)
            .answerItem(itemId: 'item_a', selectedOptionIndex: 1);
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(deferredAnswerIdA2, isNotNull);
        expect(container.read(botsProvider).isSubmittingItem('item_a'), isTrue);

        // Now resolve Session 1's stale futures (which were already closed or could resolve).
        expect(await answerFuture1, isNull);
        expect(await createFuture1, isNull);
        expect(await estopFuture1, isNull);

        // Session 2's active lock and clean state MUST remain untouched!
        expect(container.read(botsProvider).isSubmittingItem('item_a'), isTrue);
        expect(container.read(botsProvider).estop.engaged, isFalse);
        expect(container.read(botsProvider).errorMessage, isNull);

        // Complete Session 2's answer cleanly.
        transportA2.respondSuccess(
          deferredAnswerIdA2!,
          BotItemAnswerResult(
            item: _buildItem(
              id: 'item_a',
              botId: 'bot_a',
              hostId: hostIdA,
              number: 1,
              title: 'Host A 决策',
              status: BotItemStatus.working,
              version: 2,
            ),
          ).toJson(),
        );
        expect((await answerFuture2)?.status, equals(BotItemStatus.working));
        expect(
          container.read(botsProvider).isSubmittingItem('item_a'),
          isFalse,
        );

        // Switch to Host B -> focusedItemId MUST be cleared (no cross-host leak).
        container.read(botsProvider.notifier).focusItem('item_a');
        expect(container.read(botsProvider).focusedItemId, equals('item_a'));
        await container
            .read(connectionProvider.notifier)
            .connectToHost(hostIdB);
        await Future<void>.delayed(const Duration(milliseconds: 20));
        expect(container.read(botsProvider).hostId, equals(hostIdB));
        expect(container.read(botsProvider).focusedItemId, isNull);
        expect(
          container.read(botsProvider).cachedByHost.containsKey(hostIdA),
          isTrue,
        );

        // Removing Host A from hostProfilesProvider prunes cachedByHost[hostIdA].
        await container.read(hostProfilesProvider.notifier).removeHost(hostIdA);
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(
          container.read(botsProvider).cachedByHost.containsKey(hostIdA),
          isFalse,
        );
      },
    );

    test(
      'guards post-dispose _handleRpcFailure against deviceRevoked without throwing',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 96);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        String? pendingAnswerId;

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
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                BotListResult(
                  bots: <BotSummary>[
                    _buildBot(id: 'bot_1', hostId: hostId, name: 'Guard'),
                  ],
                  estop: const BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            case RpcMethods.botItemAnswer:
              pendingAnswerId = req.id;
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

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '测试主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-dispose',
            );
        container.read(botsProvider);
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 20));

        final future = container
            .read(botsProvider.notifier)
            .answerItem(itemId: 'item_x', selectedOptionIndex: 0);
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(pendingAnswerId, isNotNull);

        // Dispose container BEFORE deviceRevoked failure arrives.
        container.dispose();
        transport.respondFailure(
          pendingAnswerId!,
          code: ErrorCode.deviceRevoked,
          message: 'Device revoked',
        );
        expect(await future, isNull);
      },
    );

    test(
      'ignores stale loadBotDetails generation and never resurrects deleted Bot details',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 98);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final bot = _buildBot(id: 'bot_race', hostId: hostId, name: 'Race Bot');

        final taskReqIds = <String>[];
        final routineReqIds = <String>[];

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
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            case RpcMethods.botTaskList:
              taskReqIds.add(req.id);
            case RpcMethods.botRoutineList:
              routineReqIds.add(req.id);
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
              relayToken: 'tok-race',
            );
        container.read(botsProvider);
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 20));

        // Fire two overlapping loadBotDetails calls.
        final load1 = container
            .read(botsProvider.notifier)
            .loadBotDetails(bot.id);
        final load2 = container
            .read(botsProvider.notifier)
            .loadBotDetails(bot.id);
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(taskReqIds, hasLength(2));
        expect(routineReqIds, hasLength(2));
        expect(container.read(botsProvider).isLoadingBot(bot.id), isTrue);

        // Resolve call #2 FIRST with newer data.
        transport.respondSuccess(
          taskReqIds[1],
          BotTaskListResult(
            tasks: <BotTaskSummary>[
              BotTaskSummary(
                botId: bot.id,
                hostId: hostId,
                threadId: 'th-newer',
                title: '最新任务',
                state: BotTaskState.running,
                unread: false,
                updatedAt: fixedTestNow.toIso8601String(),
              ),
            ],
          ).toJson(),
        );
        transport.respondSuccess(
          routineReqIds[1],
          const BotRoutineListResult(
            routines: <BotRoutineSummary>[],
            recentRuns: <BotRoutineRunSummary>[],
          ).toJson(),
        );
        await load2;
        expect(
          container.read(botsProvider).tasksForBot(bot.id).single.threadId,
          equals('th-newer'),
        );
        expect(container.read(botsProvider).isLoadingBot(bot.id), isFalse);

        // Now resolve stale call #1 with older data -> MUST be ignored!
        transport.respondSuccess(
          taskReqIds[0],
          BotTaskListResult(
            tasks: <BotTaskSummary>[
              BotTaskSummary(
                botId: bot.id,
                hostId: hostId,
                threadId: 'th-stale',
                title: '过期任务',
                state: BotTaskState.idle,
                unread: false,
                updatedAt: fixedTestNow.toIso8601String(),
              ),
            ],
          ).toJson(),
        );
        transport.respondSuccess(
          routineReqIds[0],
          const BotRoutineListResult(
            routines: <BotRoutineSummary>[],
            recentRuns: <BotRoutineRunSummary>[],
          ).toJson(),
        );
        await load1;
        expect(
          container.read(botsProvider).tasksForBot(bot.id).single.threadId,
          equals('th-newer'),
        );

        // Fire load #3, delete the Bot mid-flight, then resolve load #3 -> MUST NOT resurrect!
        final load3 = container
            .read(botsProvider.notifier)
            .loadBotDetails(bot.id);
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(container.read(botsProvider).isLoadingBot(bot.id), isTrue);

        transport.deliverNotification(
          RpcNotifications.botChanged,
          BotChangedParams(bot: bot, removed: true).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(container.read(botsProvider).findBot(bot.id), isNull);
        expect(container.read(botsProvider).isLoadingBot(bot.id), isFalse);

        transport.respondSuccess(
          taskReqIds[2],
          BotTaskListResult(
            tasks: <BotTaskSummary>[
              BotTaskSummary(
                botId: bot.id,
                hostId: hostId,
                threadId: 'th-ghost',
                title: '幽灵任务',
                state: BotTaskState.running,
                unread: false,
                updatedAt: fixedTestNow.toIso8601String(),
              ),
            ],
          ).toJson(),
        );
        transport.respondSuccess(
          routineReqIds[2],
          const BotRoutineListResult(
            routines: <BotRoutineSummary>[],
            recentRuns: <BotRoutineRunSummary>[],
          ).toJson(),
        );
        await load3;
        expect(
          container.read(botsProvider).tasksByBot.containsKey(bot.id),
          isFalse,
        );
        expect(
          container.read(botsProvider).routinesByBot.containsKey(bot.id),
          isFalse,
        );
      },
    );

    testWidgets(
      'auto-resurfaces snoozed NeedsYou items on snooze expiry via cancellable timer',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 99);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final bot = _buildBot(
          id: 'bot_snooze',
          hostId: hostId,
          name: 'Timer Bot',
        );
        DateTime now() => tester.binding.clock.now().toUtc();
        late BotItemSummary snoozedItem;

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
                  items: <BotItemSummary>[snoozedItem],
                ).toJson(),
              );
            case RpcMethods.botConnectorPairingList:
              t.respondSuccess(
                req.id,
                const BotConnectorPairingListResult(requests: []).toJson(),
              );
            case RpcMethods.botChannelList:
              t.respondSuccess(
                req.id,
                const BotChannelListResult(channels: []).toJson(),
              );
            case RpcMethods.botLearningList:
              t.respondSuccess(
                req.id,
                const BotLearningListResult(
                  forgottenCount: 0,
                  proposals: [],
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
            clockProvider.overrideWithValue(now),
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
              relayToken: 'tok-timer',
            );

        final snoozeDeadline = now().add(const Duration(milliseconds: 120));
        snoozedItem = _buildItem(
          id: 'item_timer_1',
          botId: bot.id,
          hostId: hostId,
          number: 42,
          title: '即将到期的延后卡片',
          snoozedUntil: snoozeDeadline.toIso8601String(),
        );

        final ticks = <int>[];
        container.listen<int>(
          botsProvider.select((s) => s.snoozeTick),
          (prev, next) => ticks.add(next),
        );

        final connecting = container
            .read(connectionProvider.notifier)
            .connectToHost(hostId);
        await tester.pump();
        await connecting;
        await tester.pump();
        expect(container.read(botsProvider).items.single.id, 'item_timer_1');

        // The deadline starts before connecting. Advance the scheduler and
        // the injected clock together so a loaded runner cannot skip the timer.
        await tester.pump(const Duration(milliseconds: 119));
        expect(ticks, isEmpty);
        expect(container.read(botsProvider).needsYouCount(now()), 0);
        await tester.pump(const Duration(milliseconds: 1));
        final afterNow = now();
        expect(ticks, [1]);
        expect(container.read(botsProvider).snoozeTick, 1);
        expect(container.read(botsProvider).needsYouCount(afterNow), equals(1));
        expect(
          container.read(botsProvider).activeNeedsYouItems(afterNow).single.id,
          equals('item_timer_1'),
        );
      },
    );

    test(
      'fails closed on malformed snoozedUntil and avoids zeroing counts before bot.item.list hydrates',
      () {
        final malformed = _buildItem(
          id: 'item_bad_ts',
          botId: 'bot_1',
          hostId: 'host_1',
          number: 1,
          title: 'Bad ts',
          snoozedUntil: 'not-a-valid-iso-timestamp',
        );
        expect(isBotItemSnoozed(malformed, fixedTestNow), isTrue);

        final past = _buildItem(
          id: 'item_past',
          botId: 'bot_1',
          hostId: 'host_1',
          number: 2,
          title: 'Past',
          snoozedUntil: fixedTestNow
              .subtract(const Duration(minutes: 1))
              .toIso8601String(),
        );
        expect(isBotItemSnoozed(past, fixedTestNow), isFalse);

        // Partial item notification for bot_1 before bot.item.list finishes
        // must still preserve bot_2's summary needsYouCount.
        final partialState = BotsState(
          hostId: 'host_1',
          bots: <BotSummary>[
            _buildBot(
              id: 'bot_1',
              hostId: 'host_1',
              name: 'Bot 1',
              needsYouCount: 1,
            ),
            _buildBot(
              id: 'bot_2',
              hostId: 'host_1',
              name: 'Bot 2',
              needsYouCount: 3,
            ),
          ],
          items: <BotItemSummary>[
            _buildItem(
              id: 'item_only_bot1',
              botId: 'bot_1',
              hostId: 'host_1',
              number: 1,
              title: 'Bot 1 item',
            ),
          ],
          hasLoadedItems: false,
        );
        expect(partialState.needsYouCount(fixedTestNow), equals(4));
        expect(partialState.botNeedsYouCount('bot_1', fixedTestNow), equals(1));
        expect(partialState.botNeedsYouCount('bot_2', fixedTestNow), equals(3));
      },
    );

    test(
      'hydrates and mutates learnings, 8-digit DM pairings, and multi-Bot group channels with live notifications',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 106);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final bot1 = _buildBot(
          id: 'bot_sync',
          hostId: hostId,
          name: 'Sync Bot',
        );

        final pendingProposal = BotLearningProposal(
          id: 'lrn_1',
          botId: bot1.id,
          hostId: hostId,
          kind: BotLearningKind.memoryReplace,
          status: BotLearningStatus.pending,
          title: '更新部署规范',
          summary: '改为强制先灰度再全量',
          targetDoc: 'MEMORY.md',
          oldText: '直接全量发布',
          proposedText: '先发布 10% 灰度观察 15 分钟再全量',
          factHash: 'hash_lrn_1',
          createdAt: fixedTestNow.toIso8601String(),
          updatedAt: fixedTestNow.toIso8601String(),
        );
        final pendingPairing = BotConnectorPairingSummary(
          code: 'AB23CD45',
          connectorId: 'conn_tg_1',
          connectorName: 'Telegram Ops',
          botId: bot1.id,
          hostId: hostId,
          kind: BotConnectorKind.telegram,
          senderId: 'tg_u_9',
          senderLabel: '@alice',
          status: BotConnectorPairingStatus.pending,
          createdAt: fixedTestNow.toIso8601String(),
          expiresAt: fixedTestNow
              .add(const Duration(hours: 1))
              .toIso8601String(),
        );
        final channel1 = BotChannelSummary(
          id: 'chan_warroom',
          hostId: hostId,
          name: 'release-warroom',
          topic: '发版协同频道',
          memberBotIds: <BotId>[bot1.id],
          messageCount: 1,
          lastMessagePreview: '准备开始发布检查',
          createdAt: fixedTestNow.toIso8601String(),
          updatedAt: fixedTestNow.toIso8601String(),
        );
        final initialMsg = BotChannelMessage(
          id: 'cmsg_1',
          channelId: channel1.id,
          hostId: hostId,
          authorKind: BotChannelAuthorKind.bot,
          authorBotId: bot1.id,
          authorName: bot1.name,
          text: '准备开始发布检查',
          createdAt: '2026-11-30T11:50:00Z',
        );

        BotLearningDecideParams? capturedLearningDecide;
        BotConnectorPairingResolveParams? capturedPairingResolve;
        BotChannelSendParams? capturedChannelSend;

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '同步主机',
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
                  bots: <BotSummary>[bot1],
                  estop: const BotEstopStatus(engaged: false),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            case RpcMethods.botLearningList:
              t.respondSuccess(
                req.id,
                BotLearningListResult(
                  proposals: <BotLearningProposal>[pendingProposal],
                  forgottenCount: 0,
                ).toJson(),
              );
            case RpcMethods.botConnectorPairingList:
              t.respondSuccess(
                req.id,
                BotConnectorPairingListResult(
                  requests: <BotConnectorPairingSummary>[pendingPairing],
                ).toJson(),
              );
            case RpcMethods.botChannelList:
              t.respondSuccess(
                req.id,
                BotChannelListResult(
                  channels: <BotChannelSummary>[channel1],
                ).toJson(),
              );
            case RpcMethods.botLearningDecide:
              capturedLearningDecide = BotLearningDecideParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                BotLearningDecideResult(
                  proposal: BotLearningProposal.fromJson(<String, Object?>{
                    ...pendingProposal.toJson(),
                    'status': capturedLearningDecide!.approve
                        ? 'approved'
                        : 'rejected',
                  }),
                ).toJson(),
              );
            case RpcMethods.botConnectorPairingResolve:
              capturedPairingResolve =
                  BotConnectorPairingResolveParams.fromJson(
                    req.params! as Map<String, Object?>,
                  );
              t.respondSuccess(
                req.id,
                BotConnectorPairingResolveResult(
                  request:
                      BotConnectorPairingSummary.fromJson(<String, Object?>{
                        ...pendingPairing.toJson(),
                        'status': capturedPairingResolve!.approve
                            ? 'approved'
                            : 'rejected',
                      }),
                ).toJson(),
              );
            case RpcMethods.botChannelMessages:
              t.respondSuccess(
                req.id,
                BotChannelMessagesResult(
                  messages: <BotChannelMessage>[initialMsg],
                ).toJson(),
              );
            case RpcMethods.botChannelSend:
              capturedChannelSend = BotChannelSendParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                BotChannelSendResult(
                  message: BotChannelMessage(
                    id: 'cmsg_2',
                    channelId: capturedChannelSend!.channelId,
                    hostId: hostId,
                    authorKind: BotChannelAuthorKind.user,
                    authorName: 'You',
                    text: capturedChannelSend!.text,
                    mentionedBotIds: capturedChannelSend!.explicitMentionBotIds,
                    createdAt: '2026-11-30T11:55:00Z',
                  ),
                  dispatchedBotIds: capturedChannelSend!.explicitMentionBotIds,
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
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '同步主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-sync',
            );
        container.read(botsProvider);
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 30));

        // 1. Initial hydration populates learnings, pairings, and channels.
        final state = container.read(botsProvider);
        expect(state.pendingLearningCount, equals(1));
        expect(state.pendingPairingCount, equals(1));
        expect(state.channels, hasLength(1));

        // 2. Approve learning proposal -> removes from pending list.
        final decided = await container
            .read(botsProvider.notifier)
            .decideLearning(
              botId: bot1.id,
              proposalId: pendingProposal.id,
              approve: true,
            );
        expect(decided?.status, equals(BotLearningStatus.approved));
        expect(capturedLearningDecide?.approve, isTrue);
        expect(container.read(botsProvider).pendingLearningCount, equals(0));

        // 3. Approve 8-digit pairing code -> removes from pending list.
        final resolved = await container
            .read(botsProvider.notifier)
            .resolvePairing(code: 'AB23CD45', approve: true);
        expect(resolved?.status, equals(BotConnectorPairingStatus.approved));
        expect(capturedPairingResolve?.code, equals('AB23CD45'));
        expect(container.read(botsProvider).pendingPairingCount, equals(0));

        // 4. Load channel messages, send a message, and receive live Bot reply.
        await container
            .read(botsProvider.notifier)
            .loadChannelMessages(channel1.id);
        expect(
          container.read(botsProvider).channelMessages(channel1.id),
          hasLength(1),
        );
        await container
            .read(botsProvider.notifier)
            .sendChannelMessage(
              channelId: channel1.id,
              text: '@sync-bot 检查健康',
              explicitMentionBotIds: <BotId>[bot1.id],
            );
        expect(
          capturedChannelSend?.explicitMentionBotIds,
          equals(<BotId>[bot1.id]),
        );
        expect(
          container.read(botsProvider).channelMessages(channel1.id),
          hasLength(2),
        );

        transport.deliverNotification(
          RpcNotifications.botChannelMessageAppended,
          BotChannelMessageAppendedParams(
            message: BotChannelMessage(
              id: 'cmsg_3',
              channelId: channel1.id,
              hostId: hostId,
              authorKind: BotChannelAuthorKind.bot,
              authorBotId: bot1.id,
              authorName: bot1.name,
              handoffDepth: 1,
              text: '所有服务健康',
              createdAt: '2026-11-30T11:56:00Z',
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(
          container.read(botsProvider).channelMessages(channel1.id),
          hasLength(3),
        );

        // 5. Live bot.channel.changed(removed: true) removes channel & messages.
        transport.deliverNotification(
          RpcNotifications.botChannelChanged,
          BotChannelChangedParams(channel: channel1, removed: true).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(container.read(botsProvider).channels, isEmpty);
        expect(
          container.read(botsProvider).channelMessages(channel1.id),
          isEmpty,
        );
      },
    );

    test(
      'BotInboxConnections stops reconnect storm on legacy methodNotFound host and hydrates auxiliary host pending requests',
      () async {
        final store = InMemorySecureStore();
        final keyA = await testHostKeyPair(seedByte: 107);
        final keyLegacy = await testHostKeyPair(seedByte: 108);
        final keyAux = await testHostKeyPair(seedByte: 109);
        final hostA = await keyA.fingerprintHex();
        final hostLegacy = await keyLegacy.fingerprintHex();
        final hostAux = await keyAux.fingerprintHex();

        final botAux = _buildBot(
          id: 'bot_aux',
          hostId: hostAux,
          name: 'Aux Bot',
          homeThreadId: 'th-aux-home',
        );

        final rpcA = FakeRpcTransport();
        rpcA.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostA,
                  hostName: '主主机',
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
            default:
              t.respondFailure(
                req.id,
                code: ErrorCode.methodNotFound,
                message: 'Unused',
              );
          }
        };

        var legacyConnectCount = 0;
        FakeRpcTransport buildLegacyRpc() {
          legacyConnectCount += 1;
          final rpc = FakeRpcTransport();
          rpc.onRequest = (req, t) {
            t.respondFailure(
              req.id,
              code: ErrorCode.methodNotFound,
              message: 'Bots unsupported on legacy host',
            );
          };
          return rpc;
        }

        final rpcAux = FakeRpcTransport();
        rpcAux.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostAux,
                  hostName: '辅助主机',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 1,
                  pendingRequests: 1,
                ).toJson(),
              );
            case RpcMethods.botList:
              t.respondSuccess(
                req.id,
                BotListResult(
                  bots: <BotSummary>[botAux],
                  estop: const BotEstopStatus(engaged: true, reason: '辅机急停'),
                ).toJson(),
              );
            case RpcMethods.botItemList:
              t.respondSuccess(
                req.id,
                const BotItemListResult(items: <BotItemSummary>[]).toJson(),
              );
            case RpcMethods.threadEvents:
              t.respondSuccess(
                req.id,
                ThreadEventsResult(
                  events: <ThreadEvent>[
                    ThreadEvent(
                      seq: 1,
                      threadId: 'th-aux-home',
                      runId: 'run-aux-1',
                      createdAt: fixedTestNow.toIso8601String(),
                      payload: const ThreadEventPayloadApprovalRequested(
                        requestId: 'req-aux-1',
                        approval: ApprovalPayload(toolName: 'bash'),
                      ),
                    ),
                  ],
                  hasMore: false,
                  latestSeq: 1,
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

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (index) {
            if (index == 0) {
              return FakeHostConnectionDriver(transport: rpcA);
            }
            if (index == 1) {
              return FakeHostConnectionDriver(transport: buildLegacyRpc());
            }
            if (index == 2) {
              return FakeHostConnectionDriver(transport: rpcAux);
            }
            return FakeHostConnectionDriver(transport: buildLegacyRpc());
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
              hostName: '主主机',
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
        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostLegacy,
              hostName: '旧主机',
              hostPublicKey: keyLegacy.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-legacy',
            );

        // Save order puts most recently paired host first: [hostLegacy, hostAux, hostA].
        final orderedAuxIds = container
            .read(hostProfilesProvider)
            .hosts
            .map((h) => h.hostId)
            .where((id) => id != hostA)
            .toList(growable: false);
        expect(orderedAuxIds, equals(<HostId>[hostLegacy, hostAux]));

        await container.read(connectionProvider.notifier).connectToHost(hostA);
        final sub = container.listen(botsInboxProvider, (_, _) {});
        addTearDown(sub.close);
        await Future<void>.delayed(const Duration(milliseconds: 60));

        final inbox = container.read(botsInboxProvider);
        final legacyEntry = inbox.firstWhere(
          (h) => h.profile.hostId == hostLegacy,
        );
        expect(legacyConnectCount, equals(1));
        expect(legacyEntry.badge, equals(ConnectionBadge.offline));
        expect(legacyEntry.bots.errorMessage, contains('暂不支持 Bots'));

        final auxEntry = inbox.firstWhere((h) => h.profile.hostId == hostAux);
        expect(auxEntry.bots.estop.engaged, isTrue);
        expect(auxEntry.botRequests, hasLength(1));
        expect(auxEntry.botRequests.single.id, equals('req-aux-1'));
      },
    );

    test(
      'ApprovalNotifier evicts expired/interrupted/failed approvals on hydration and live terminal run events',
      () {
        final container = ProviderContainer();
        addTearDown(container.dispose);

        final notifier = container.read(approvalProvider.notifier);
        // 1. Historical hydration must not resurrect an approval whose run ended with RunInterrupted
        //    or RunFailed without a trailing ApprovalResolved event.
        notifier.hydrateFromThreadEvents('th-bot-1', const <ThreadEvent>[
          ThreadEvent(
            seq: 1,
            threadId: 'th-bot-1',
            runId: 'run-dead-1',
            createdAt: '2026-12-10T10:00:00Z',
            payload: ThreadEventPayloadApprovalRequested(
              requestId: 'req-dead-1',
              approval: ApprovalPayload(
                toolName: 'Bash',
                summary: 'stale interrupted approval',
                allowsSessionGrant: false,
              ),
            ),
          ),
          ThreadEvent(
            seq: 2,
            threadId: 'th-bot-1',
            runId: 'run-dead-1',
            createdAt: '2026-12-10T10:00:05Z',
            payload: ThreadEventPayloadRunInterrupted(reason: 'ESTOP'),
          ),
          ThreadEvent(
            seq: 3,
            threadId: 'th-bot-1',
            runId: 'run-live-2',
            createdAt: '2026-12-10T10:01:00Z',
            payload: ThreadEventPayloadApprovalRequested(
              requestId: 'req-live-2',
              approval: ApprovalPayload(
                toolName: 'Bash',
                summary: 'active approval',
                allowsSessionGrant: false,
              ),
            ),
          ),
        ]);

        final afterHydrate = container.read(approvalProvider);
        expect(
          afterHydrate.pendingById.containsKey('req-dead-1'),
          isFalse,
          reason:
              'interrupted run approval must not be resurrected as phantom pending card',
        );
        expect(afterHydrate.pendingById.containsKey('req-live-2'), isTrue);

        // 2. Subsequent hydration with RunFailed evicts req-live-2 as well.
        notifier.hydrateFromThreadEvents('th-bot-1', const <ThreadEvent>[
          ThreadEvent(
            seq: 3,
            threadId: 'th-bot-1',
            runId: 'run-live-2',
            createdAt: '2026-12-10T10:01:00Z',
            payload: ThreadEventPayloadApprovalRequested(
              requestId: 'req-live-2',
              approval: ApprovalPayload(
                toolName: 'Bash',
                summary: 'active approval',
                allowsSessionGrant: false,
              ),
            ),
          ),
          ThreadEvent(
            seq: 4,
            threadId: 'th-bot-1',
            runId: 'run-live-2',
            createdAt: '2026-12-10T10:01:10Z',
            payload: ThreadEventPayloadRunFailed(
              errorCode: ErrorCode.internalError,
              message: 'crashed',
            ),
          ),
        ]);

        expect(
          container
              .read(approvalProvider)
              .pendingById
              .containsKey('req-live-2'),
          isFalse,
          reason: 'failed run must clear pending approval on re-hydration',
        );
      },
    );

    test(
      'BOT-04/05/07: startNewTopic, compactThread, dispatch lifecycle + retry, and 315-message backward pagination',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 112);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final botA = _buildBot(
          id: 'bot_a',
          hostId: hostId,
          name: '值班助手',
          homeThreadId: 'th_home_v1',
        );
        final botB = _buildBot(
          id: 'bot_b',
          hostId: hostId,
          name: '值班助手',
          homeThreadId: 'th_home_b1',
        );
        final channel = BotChannelSummary(
          id: 'chn_paginated',
          hostId: hostId,
          name: 'review-room',
          topic: '分页与派发状态回归',
          memberBotIds: <BotId>[botA.id, botB.id],
          messageCount: 315,
          createdAt: fixedTestNow.toIso8601String(),
          updatedAt: fixedTestNow.toIso8601String(),
        );
        final allMessages = <BotChannelMessage>[
          for (var i = 1; i <= 315; i++)
            BotChannelMessage(
              id: 'cmsg_${i.toString().padLeft(4, '0')}',
              channelId: channel.id,
              hostId: hostId,
              authorKind: BotChannelAuthorKind.user,
              authorName: '你',
              text: '历史消息 #$i',
              createdAt: fixedTestNow
                  .add(Duration(seconds: i))
                  .toIso8601String(),
            ),
        ];

        BotTaskCreateParams? capturedTopicNew;
        ThreadCompactParams? capturedCompact;
        BotChannelRetryParams? capturedRetry;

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
              capturedTopicNew = BotTaskCreateParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                BotTaskCreateResult(
                  task: BotTaskSummary(
                    botId: botA.id,
                    hostId: hostId,
                    threadId: 'th_side_draft',
                    title: '新话题',
                    state: BotTaskState.idle,
                    hasConversation: false,
                    unread: false,
                    updatedAt: fixedTestNow.toIso8601String(),
                  ),
                ).toJson(),
              );
            case RpcMethods.threadCompact:
              capturedCompact = ThreadCompactParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                const ThreadCompactResult(
                  compacted: false,
                  mode: 'noop',
                  message: '上下文较短，无需压缩',
                ).toJson(),
              );
            case RpcMethods.botChannelMessages:
              final p = BotChannelMessagesParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              final limit = p.limit ?? 100;
              var endExclusive = allMessages.length;
              if (p.beforeMessageId != null) {
                final idx = allMessages.indexWhere(
                  (m) => m.id == p.beforeMessageId,
                );
                if (idx >= 0) {
                  endExclusive = idx;
                }
              }
              final start = (endExclusive - limit).clamp(0, endExclusive);
              final page = allMessages.sublist(start, endExclusive);
              t.respondSuccess(
                req.id,
                BotChannelMessagesResult(
                  messages: page,
                  hasMore: start > 0,
                  nextBeforeMessageId: start > 0 && page.isNotEmpty
                      ? page.first.id
                      : null,
                ).toJson(),
              );
            case RpcMethods.botChannelRetry:
              capturedRetry = BotChannelRetryParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              t.respondSuccess(
                req.id,
                BotChannelRetryResult(
                  dispatches: <BotChannelDispatch>[
                    BotChannelDispatch(
                      id: 'disp_retry_b',
                      hostId: hostId,
                      channelId: channel.id,
                      sourceMessageId: 'cmsg_0315',
                      botId: botB.id,
                      botName: botB.name,
                      status: BotChannelDispatchStatus.queued,
                      attempt: 2,
                      createdAt: fixedTestNow.toIso8601String(),
                      updatedAt: fixedTestNow
                          .add(const Duration(seconds: 10))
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
        await container.read(botsProvider.notifier).refresh();
        await Future<void>.delayed(const Duration(milliseconds: 20));

        // 1. BOT-04: startNewTopic keeps the main thread permanent; compactThread reports noop honestly.
        final topicRes = await container
            .read(botsProvider.notifier)
            .startNewTopic(botA.id);
        expect(capturedTopicNew?.botId, equals(botA.id));
        expect(topicRes?.threadId, equals('th_side_draft'));
        expect(capturedTopicNew?.prompt, isEmpty);
        expect(
          container.read(botsProvider).findBot(botA.id)?.homeThreadId,
          equals('th_home_v1'),
        );
        expect(
          container
              .read(botsProvider)
              .tasksForBot(botA.id)
              .any((t) => t.threadId == 'th_home_v1'),
          isFalse,
        );
        final compactRes = await container
            .read(botsProvider.notifier)
            .compactThread('th_home_v1');
        expect(capturedCompact?.threadId, equals('th_home_v1'));
        expect(compactRes?.compacted, isFalse);
        expect(compactRes?.message, equals('上下文较短，无需压缩'));

        // 2. BOT-07: Load all 315 messages via backward cursor pagination without truncation or duplicates.
        transport.deliverNotification(
          RpcNotifications.botChannelDispatchChanged,
          BotChannelDispatchChangedParams(
            dispatch: BotChannelDispatch(
              id: 'early-dispatch',
              hostId: hostId,
              channelId: channel.id,
              sourceMessageId: allMessages.first.id,
              botId: botA.id,
              botName: botA.name,
              status: BotChannelDispatchStatus.completed,
              attempt: 2,
              createdAt: fixedTestNow.toIso8601String(),
              updatedAt: fixedTestNow.toIso8601String(),
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        await container
            .read(botsProvider.notifier)
            .loadChannelMessages(channel.id, limit: 100);
        expect(
          container.read(botsProvider).channelMessages(channel.id),
          hasLength(100),
        );
        expect(container.read(botsProvider).channelHasMore(channel.id), isTrue);
        while (container.read(botsProvider).channelHasMore(channel.id)) {
          final ok = await container
              .read(botsProvider.notifier)
              .loadOlderChannelMessages(channel.id, limit: 100);
          expect(ok, isTrue);
        }
        final loaded = container.read(botsProvider).channelMessages(channel.id);
        expect(loaded, hasLength(315));
        expect(loaded.first.id, equals('cmsg_0001'));
        expect(loaded.first.dispatches.single.attempt, 2);
        expect(loaded.last.id, equals('cmsg_0315'));

        // 3. BOT-05: Live BotChannelDispatchChanged updates message dispatches, ignores stale regressions, and supports retry!
        transport.deliverNotification(
          RpcNotifications.botChannelDispatchChanged,
          BotChannelDispatchChangedParams(
            dispatch: BotChannelDispatch(
              id: 'disp_b_fail',
              hostId: hostId,
              channelId: channel.id,
              sourceMessageId: 'cmsg_0315',
              botId: botB.id,
              botName: botB.name,
              status: BotChannelDispatchStatus.failed,
              attempt: 1,
              reason: '模型超时',
              createdAt: fixedTestNow.toIso8601String(),
              updatedAt: fixedTestNow
                  .add(const Duration(seconds: 10))
                  .toIso8601String(),
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        final failedMsg = container
            .read(botsProvider)
            .channelMessages(channel.id)
            .last;
        expect(failedMsg.dispatches, hasLength(1));
        expect(
          failedMsg.dispatches.first.status,
          equals(BotChannelDispatchStatus.failed),
        );

        // Stale older running notification must NOT overwrite failed!
        transport.deliverNotification(
          RpcNotifications.botChannelDispatchChanged,
          BotChannelDispatchChangedParams(
            dispatch: BotChannelDispatch(
              id: 'disp_b_stale',
              hostId: hostId,
              channelId: channel.id,
              sourceMessageId: 'cmsg_0315',
              botId: botB.id,
              botName: botB.name,
              status: BotChannelDispatchStatus.running,
              createdAt: fixedTestNow.toIso8601String(),
              updatedAt: fixedTestNow
                  .add(const Duration(seconds: 5))
                  .toIso8601String(),
            ),
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(
          container
              .read(botsProvider)
              .channelMessages(channel.id)
              .last
              .dispatches
              .first
              .status,
          equals(BotChannelDispatchStatus.failed),
        );

        // The retry is a new attempt even when the timestamps are equal.
        await container
            .read(botsProvider.notifier)
            .retryChannelDispatch(
              channelId: channel.id,
              messageId: 'cmsg_0315',
              botId: botB.id,
            );
        expect(capturedRetry?.messageId, equals('cmsg_0315'));
        expect(capturedRetry?.botId, equals(botB.id));
        transport.deliverNotification(
          RpcNotifications.botChannelDispatchChanged,
          BotChannelDispatchChangedParams(
            dispatch: failedMsg.dispatches.single,
          ).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(
          container.read(botsProvider).activeChannelDispatches(channel.id),
          hasLength(1),
        );
        expect(
          container
              .read(botsProvider)
              .activeChannelDispatches(channel.id)
              .single
              .attempt,
          2,
        );
      },
    );

    test(
      'P2-2: reconnect with early live event before latest page keeps 1..200 reachable and enforces strict total order',
      () async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 109);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final channel = BotChannelSummary(
          id: 'chn_p2_2_live_first',
          hostId: hostId,
          name: '重连连续性测试',
          topic: 'P2-2',
          memberBotIds: const <BotId>['bot_a'],
          defaultBotId: 'bot_a',
          messageCount: 200,
          createdAt: fixedTestNow.toIso8601String(),
          updatedAt: fixedTestNow.toIso8601String(),
        );
        final all200 = <BotChannelMessage>[
          for (var i = 1; i <= 200; i++)
            BotChannelMessage(
              id: 'cmsg_${i.toString().padLeft(4, '0')}',
              channelId: channel.id,
              hostId: hostId,
              authorKind: BotChannelAuthorKind.user,
              authorName: '你',
              text: '消息 #$i',
              // Global rowids are interleaved with messages in another channel.
              seq: i * 2,
              createdAt: fixedTestNow.toIso8601String(),
            ),
        ];
        var online200 = false;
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
                  channels: <BotChannelSummary>[channel],
                ).toJson(),
              );
            case RpcMethods.botChannelMessages:
              final p = BotChannelMessagesParams.fromJson(
                req.params as Map<String, Object?>,
              );
              final source = online200 ? all200 : all200.sublist(0, 50);
              var end = source.length;
              if (p.beforeMessageId != null) {
                final idx = source.indexWhere((m) => m.id == p.beforeMessageId);
                end = idx < 0 ? 0 : idx;
              }
              final limit = p.limit ?? 100;
              final start = end > limit ? end - limit : 0;
              final page = source.sublist(start, end);
              t.respondSuccess(
                req.id,
                BotChannelMessagesResult(
                  messages: page,
                  hasMore: start > 0,
                  nextBeforeMessageId: start > 0 ? page.first.id : null,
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
              relayToken: 'tok-p2-2',
            );
        container.read(botsProvider);
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await Future<void>.delayed(const Duration(milliseconds: 20));

        // 1. Initial cache holds 1..=50 (`hasMore = false`).
        await container
            .read(botsProvider.notifier)
            .loadChannelMessages(channel.id, limit: 100);
        expect(
          container.read(botsProvider).channelMessages(channel.id),
          hasLength(50),
        );
        expect(
          container.read(botsProvider).channelHasMore(channel.id),
          isFalse,
        );

        // 2. While offline, 51..=200 are added on Host. On reconnect, live event #200 arrives
        //    BEFORE `bot.channel.messages` returns 101..=200!
        online200 = true;
        transport.deliverNotification(
          RpcNotifications.botChannelMessageAppended,
          BotChannelMessageAppendedParams(message: all200[199]).toJson(),
        );
        transport.deliverNotification(
          RpcNotifications.botChannelMessageAppended,
          BotChannelMessageAppendedParams(message: all200[100]).toJson(),
        );
        await Future<void>.delayed(const Duration(milliseconds: 10));
        expect(
          container.read(botsProvider).channelMessages(channel.id),
          hasLength(52),
        );

        await container
            .read(botsProvider.notifier)
            .loadChannelMessages(channel.id, limit: 100);
        expect(
          container.read(botsProvider).channelMessages(channel.id),
          hasLength(100),
          reason:
              'disconnected 1..=50 island must be dropped despite #200 live overlap',
        );
        expect(
          container.read(botsProvider).channelHasMore(channel.id),
          isTrue,
          reason: 'hasMore must be true so 51..=100 remain reachable',
        );

        // 3. Loading older page recovers ALL 200 contiguous messages (1..=200)!
        final ok = await container
            .read(botsProvider.notifier)
            .loadOlderChannelMessages(channel.id, limit: 100);
        expect(ok, isTrue);
        final recovered = container
            .read(botsProvider)
            .channelMessages(channel.id);
        expect(recovered, hasLength(200));
        for (var i = 0; i < 200; i++) {
          expect(recovered[i].seq, equals((i + 1) * 2));
        }

        // A refresh that overlaps the fetched history must keep the older page even when rowids
        // are sparse. The server still advertises older data relative to the new latest page.
        await container
            .read(botsProvider.notifier)
            .loadChannelMessages(channel.id, limit: 100);
        expect(
          container.read(botsProvider).channelMessages(channel.id),
          hasLength(200),
        );
        expect(
          container.read(botsProvider).channelHasMore(channel.id),
          isFalse,
        );

        // 4. Mixed legacy (seq == null) + sequenced (seq != null) same-ms strict total order!
        final sameTs = fixedTestNow.toIso8601String();
        final mixed = <BotChannelMessage>[
          BotChannelMessage(
            id: 'a_id',
            channelId: channel.id,
            hostId: hostId,
            authorKind: BotChannelAuthorKind.user,
            authorName: '你',
            text: 'seq 10',
            seq: 10,
            createdAt: sameTs,
          ),
          BotChannelMessage(
            id: 'b_id',
            channelId: channel.id,
            hostId: hostId,
            authorKind: BotChannelAuthorKind.user,
            authorName: '你',
            text: 'legacy null',
            createdAt: sameTs,
          ),
          BotChannelMessage(
            id: 'c_id',
            channelId: channel.id,
            hostId: hostId,
            authorKind: BotChannelAuthorKind.user,
            authorName: '你',
            text: 'seq 5',
            seq: 5,
            createdAt: sameTs,
          ),
          BotChannelMessage(
            id: 'a_legacy',
            channelId: channel.id,
            hostId: hostId,
            authorKind: BotChannelAuthorKind.user,
            authorName: '你',
            text: 'legacy null 2',
            createdAt: sameTs,
          ),
        ];
        for (final a in mixed) {
          expect(BotsNotifier.compareChannelMessages(a, a), equals(0));
          for (final b in mixed) {
            expect(
              BotsNotifier.compareChannelMessages(a, b).sign,
              equals(-BotsNotifier.compareChannelMessages(b, a).sign),
            );
            for (final c in mixed) {
              final ab = BotsNotifier.compareChannelMessages(a, b);
              final bc = BotsNotifier.compareChannelMessages(b, c);
              final ac = BotsNotifier.compareChannelMessages(a, c);
              if (ab <= 0 && bc <= 0) {
                expect(ac, lessThanOrEqualTo(0));
              }
            }
          }
        }
      },
    );
  });
}
