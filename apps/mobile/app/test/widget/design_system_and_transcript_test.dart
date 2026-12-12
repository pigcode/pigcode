import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:gpt_markdown/gpt_markdown.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/sidebar/sidebar_page.dart';
import 'package:pigcode_mobile/features/thread/thread_page.dart';
import 'package:pigcode_mobile/features/thread/timeline_items.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

List<ThreadEvent> _buildMultiWaveEvents({
  required String threadId,
  required String runId,
  required bool intermediateBeforeFirstBashWave,
}) {
  final t0 = DateTime.utc(2026, 12, 1, 10, 0, 0);
  var seq = 0;
  ThreadEvent ev(
    ThreadEventPayload payload, {
    String? overrideRunId,
    bool omitRunId = false,
    int offsetSec = 0,
  }) {
    seq += 1;
    return ThreadEvent(
      seq: seq,
      threadId: threadId,
      runId: omitRunId ? null : (overrideRunId ?? runId),
      createdAt: t0.add(Duration(seconds: offsetSec)).toIso8601String(),
      payload: payload,
    );
  }

  final events = <ThreadEvent>[
    // Intentionally omit runId on MessageUser to verify pairing with RunStarted.
    ev(
      const ThreadEventPayloadMessageUser(text: '检查工作区并依次运行全部检查命令'),
      omitRunId: true,
      offsetSec: 0,
    ),
    ev(
      const ThreadEventPayloadCheckpointCreated(
        checkpointId: 'cp-base',
        phase: CheckpointPhase.baseline,
        label: 'baseline',
      ),
      offsetSec: 1,
    ),
    ev(
      const ThreadEventPayloadRunStarted(modelId: 'claude-sonnet-4-5'),
      offsetSec: 2,
    ),
    ev(
      const ThreadEventPayloadReasoning(text: '先梳理目录结构与现有测试脚本。'),
      offsetSec: 3,
    ),
  ];

  void addBashWave(String prefix, int count, int startSec) {
    for (var i = 1; i <= count; i++) {
      final toolId = '$prefix-$i';
      final cmd = 'echo $prefix-step-$i';
      events.add(
        ev(
          ThreadEventPayloadToolStarted(
            toolId: toolId,
            toolName: 'Bash',
            summary: cmd,
            input: <String, Object?>{'command': cmd},
          ),
          offsetSec: startSec + i,
        ),
      );
      events.add(
        ev(
          ThreadEventPayloadToolCompleted(
            toolId: toolId,
            toolName: 'Bash',
            output: '$prefix-step-$i ok',
            isError: false,
          ),
          offsetSec: startSec + i,
        ),
      );
    }
  }

  if (intermediateBeforeFirstBashWave) {
    events.add(
      ev(
        const ThreadEventPayloadMessageAssistant(text: '我来先检查环境并分批执行验证命令。'),
        offsetSec: 4,
      ),
    );
    addBashWave('wave1', 3, 5);
  } else {
    addBashWave('wave1', 3, 4);
    events.add(
      ev(
        const ThreadEventPayloadMessageAssistant(text: '第一批基础检查完成，继续执行回归测试。'),
        offsetSec: 8,
      ),
    );
  }

  // Wave 2: reasoning + 3 bash
  events.add(
    ev(
      const ThreadEventPayloadReasoning(text: '第一阶段正常，接下来运行协议与传输层测试。'),
      offsetSec: 10,
    ),
  );
  addBashWave('wave2', 3, 11);

  // Wave 3: reasoning + 2 bash
  events.add(
    ev(
      const ThreadEventPayloadReasoning(text: '最后补跑格式检查与静态分析。'),
      offsetSec: 15,
    ),
  );
  addBashWave('wave3', 2, 16);

  // Notice rendered outside turn.work even when folded.
  events.add(
    ev(
      const ThreadEventPayloadNotice(
        level: NoticeLevel.info,
        message: '已自动复用本地缓存依赖',
      ),
      offsetSec: 19,
    ),
  );

  // Final answer + final checkpoint + run-completed (18s after RunStarted).
  events.add(
    ev(
      const ThreadEventPayloadMessageAssistant(text: '全部检查命令均已通过，未发现回归问题。'),
      offsetSec: 19,
    ),
  );
  events.add(
    ev(
      const ThreadEventPayloadCheckpointCreated(
        checkpointId: 'cp-final',
        phase: CheckpointPhase.finalValue,
        label: 'final',
      ),
      offsetSec: 20,
    ),
  );
  events.add(ev(const ThreadEventPayloadRunCompleted(), offsetSec: 20));

  return events;
}

void main() {
  group('Pigcode Mobile Design System & Two-Layer Timeline', () {
    test('浅深色主题的状态说明和输入提示在常用背景上保持清晰', () {
      double contrast(Color ink, Color background) {
        final a = ink.computeLuminance() + 0.05;
        final b = background.computeLuminance() + 0.05;
        return a > b ? a / b : b / a;
      }

      for (final colors in [PigcodeColors.light, PigcodeColors.dark]) {
        for (final surface in [
          colors.canvas,
          colors.field,
          colors.elevated,
          Color.alphaBlend(colors.selected, colors.field),
        ]) {
          final muted = contrast(colors.textMuted, surface);
          final secondary = contrast(colors.textSecondary, surface);
          expect(muted, greaterThanOrEqualTo(4.5), reason: '$surface');
          expect(secondary, greaterThan(muted));
          expect(contrast(colors.textBody, surface), greaterThan(secondary));
        }
      }
    });

    test('light and dark themes enforce exact Graphite Monochrome tokens', () {
      final light = PigcodeTheme.light();
      final dark = PigcodeTheme.dark();

      final lightColors = light.extension<PigcodeColors>()!;
      final darkColors = dark.extension<PigcodeColors>()!;

      expect(lightColors.canvas, equals(const Color(0xFFFFFFFF)));
      expect(lightColors.field, equals(const Color(0xFFF4F4F5)));
      expect(lightColors.codeInset, equals(const Color(0xFFF6F6F7)));
      expect(lightColors.primaryBg, equals(const Color(0xFF262626)));
      expect(light.scaffoldBackgroundColor, equals(const Color(0xFFFFFFFF)));
      expect(light.colorScheme.primary, equals(const Color(0xFF262626)));
      expect(light.colorScheme.primary, isNot(equals(const Color(0xFF1E40AF))));

      expect(darkColors.canvas, equals(const Color(0xFF1D1D1D)));
      expect(darkColors.field, equals(const Color(0xFF242427)));
      expect(darkColors.codeInset, equals(const Color(0xFF161618)));
      expect(darkColors.primaryBg, equals(const Color(0xFFEDEDED)));
      expect(dark.scaffoldBackgroundColor, equals(const Color(0xFF1D1D1D)));
      expect(dark.colorScheme.primary, equals(const Color(0xFFEDEDED)));
    });

    test(
      'buildTimelineTurns pairs runId-less MessageUser, excludes baseline/final checkpoints, and merges reasoning+bash waves into SummaryGroup',
      () {
        // Shape 1: wave1 (reasoning + 3 bash) -> intermediate msg -> wave2 (reasoning + 3 bash) -> wave3 (reasoning + 2 bash)
        final events5 = _buildMultiWaveEvents(
          threadId: 'th-wave',
          runId: 'run-wave-5',
          intermediateBeforeFirstBashWave: false,
        );
        final turns5 = buildTimelineTurns(events5);
        expect(turns5, hasLength(1));

        final turn5 = turns5.first;
        expect(turn5.runId, equals('run-wave-5'));
        expect(turn5.userText, equals('检查工作区并依次运行全部检查命令'));
        expect(turn5.status, equals(TimelineTurnStatus.completed));
        expect(turn5.defaultFolded, isTrue);
        expect(turn5.answer, equals('全部检查命令均已通过，未发现回归问题。'));
        expect(timelineWorkHeaderLabel(turn5), equals('用时 18 秒'));
        expect(turn5.notices, hasLength(1));
        expect(turn5.manualCheckpoints, isEmpty);

        final workEntries5 = groupTurnWork(turn5.work, turnEnded: true);
        // 3 entries: [SummaryGroup(wave1: 3 cmd), Single(intermediate msg), SummaryGroup(wave2+wave3: 5 cmd)]
        expect(workEntries5, hasLength(3));
        expect(workEntries5[0], isA<WorkSummaryGroupEntry>());
        expect(workEntries5[1], isA<WorkSingleEntry>());
        expect(workEntries5[2], isA<WorkSummaryGroupEntry>());

        final firstGroupSummary = summarizeWorkGroup(
          (workEntries5[0] as WorkSummaryGroupEntry).items,
          finished: true,
        );
        expect(firstGroupSummary.label, equals('已执行 3 命令'));

        final mergedGroup = workEntries5[2] as WorkSummaryGroupEntry;
        // 2 reasoning items + 5 bash items merged seamlessly across reasoning blocks.
        expect(mergedGroup.items, hasLength(7));
        final mergedSummary = summarizeWorkGroup(
          mergedGroup.items,
          finished: true,
        );
        expect(mergedSummary.commands, equals(5));
        expect(mergedSummary.label, equals('已执行 5 命令'));
        expect(mergedSummary.iconKind, equals(TimelineToolKind.command));

        // Shape 2: reasoning -> intermediate msg -> 3 bash -> reasoning + 3 bash -> reasoning + 2 bash
        final events8 = _buildMultiWaveEvents(
          threadId: 'th-wave',
          runId: 'run-wave-8',
          intermediateBeforeFirstBashWave: true,
        );
        final turns8 = buildTimelineTurns(events8);
        expect(turns8, hasLength(1));
        final workEntries8 = groupTurnWork(turns8.first.work, turnEnded: true);
        // [Single(reasoning), Single(intermediate msg), SummaryGroup(3+3+2 = 8 cmd across 2 reasoning blocks)]
        expect(workEntries8, hasLength(3));
        expect(workEntries8[0], isA<WorkSingleEntry>());
        expect(workEntries8[1], isA<WorkSingleEntry>());
        expect(workEntries8[2], isA<WorkSummaryGroupEntry>());
        final summary8 = summarizeWorkGroup(
          (workEntries8[2] as WorkSummaryGroupEntry).items,
          finished: true,
        );
        expect(summary8.commands, equals(8));
        expect(summary8.label, equals('已执行 8 命令'));
      },
    );

    test(
      'SummaryGroup filters empty streaming shell, isolates pending approval/unknown tools, and ranks priority icons',
      () {
        final turns = buildTimelineTurns(
          const <ThreadEvent>[
            ThreadEvent(
              seq: 1,
              threadId: 'th-rules',
              runId: 'run-r',
              createdAt: '2026-12-01T10:00:00Z',
              payload: ThreadEventPayloadRunStarted(),
            ),
            // Empty streaming shell without command/summary should be filtered.
            ThreadEvent(
              seq: 2,
              threadId: 'th-rules',
              runId: 'run-r',
              createdAt: '2026-12-01T10:00:01Z',
              payload: ThreadEventPayloadToolStarted(
                toolId: 'empty-bash',
                toolName: 'Bash',
              ),
            ),
            // Read-only session tool + Edit + Browser + Bash -> explore(1), run(2), change(1)
            ThreadEvent(
              seq: 3,
              threadId: 'th-rules',
              runId: 'run-r',
              createdAt: '2026-12-01T10:00:02Z',
              payload: ThreadEventPayloadToolCompleted(
                toolId: 't-read-sess',
                toolName: 'list_sessions',
                isError: false,
              ),
            ),
            ThreadEvent(
              seq: 4,
              threadId: 'th-rules',
              runId: 'run-r',
              createdAt: '2026-12-01T10:00:03Z',
              payload: ThreadEventPayloadToolStarted(
                toolId: 't-edit',
                toolName: 'Edit',
                input: <String, Object?>{'file_path': 'lib/app/theme.dart'},
              ),
            ),
            ThreadEvent(
              seq: 5,
              threadId: 'th-rules',
              runId: 'run-r',
              createdAt: '2026-12-01T10:00:04Z',
              payload: ThreadEventPayloadToolCompleted(
                toolId: 't-edit',
                toolName: 'Edit',
                isError: false,
              ),
            ),
            ThreadEvent(
              seq: 6,
              threadId: 'th-rules',
              runId: 'run-r',
              createdAt: '2026-12-01T10:00:05Z',
              payload: ThreadEventPayloadToolCompleted(
                toolId: 't-browser',
                toolName: 'mcp__ego__browser_click',
                isError: false,
              ),
            ),
            // Pending approval Bash must be excluded from summary group!
            ThreadEvent(
              seq: 7,
              threadId: 'th-rules',
              runId: 'run-r',
              createdAt: '2026-12-01T10:00:06Z',
              payload: ThreadEventPayloadToolStarted(
                toolId: 't-pending-bash',
                toolName: 'Bash',
                summary: 'rm -rf build',
              ),
            ),
            // Unknown custom tool is a boundary.
            ThreadEvent(
              seq: 8,
              threadId: 'th-rules',
              runId: 'run-r',
              createdAt: '2026-12-01T10:00:07Z',
              payload: ThreadEventPayloadToolCompleted(
                toolId: 't-custom',
                toolName: 'custom_magic_widget',
                isError: false,
              ),
            ),
          ],
          pendingRequests: const <PendingRequestView>[
            PendingRequestView(
              id: 'req-p',
              threadId: 'th-rules',
              runId: 'run-r',
              kind: PendingRequestKind.approval,
              createdAt: '2026-12-01T10:00:06Z',
              approval: ApprovalPayload(
                toolName: 'Bash',
                command: 'rm -rf build',
              ),
            ),
          ],
        );

        expect(turns, hasLength(1));
        final turn = turns.first;
        expect(turn.status, equals(TimelineTurnStatus.waiting));
        expect(turn.hasPendingRequest, isTrue);

        final entries = groupTurnWork(turn.work, turnEnded: false);
        // empty-bash filtered; [SummaryGroup(list_sessions, Edit, browser_click), Single(pending bash), Single(custom)]
        expect(entries, hasLength(3));
        expect(entries[0], isA<WorkSummaryGroupEntry>());
        expect(entries[1], isA<WorkSingleEntry>());
        expect(entries[2], isA<WorkSingleEntry>());

        final group = entries[0] as WorkSummaryGroupEntry;
        final stats = summarizeWorkGroup(group.items, finished: true);
        expect(stats.explored, equals(1));
        expect(stats.commands, equals(1));
        expect(stats.files, equals(<String>['lib/app/theme.dart']));
        expect(stats.label, equals('已查阅 1 项，已执行 1 命令，已修改 1 文件'));
        // Browser has highest priority rank (0).
        expect(stats.iconKind, equals(TimelineToolKind.browser));

        final pendingTool =
            (entries[1] as WorkSingleEntry).item as TurnWorkTool;
        expect(pendingTool.pendingApproval, isTrue);
      },
    );

    testWidgets(
      'ThreadPage renders two-layer collapsed WorkHeader + final answer, and expanding reveals merged SummaryGroup (已执行 5 命令)',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 109);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final multiWaveEvents = _buildMultiWaveEvents(
          threadId: 'th-multi',
          runId: 'run-multi',
          intermediateBeforeFirstBashWave: false,
        );

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '工作室 Mac',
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
              t.respondSuccess(
                req.id,
                ThreadSubscribeResult(
                  latestSeq: multiWaveEvents.last.seq,
                  hasMore: false,
                  events: multiWaveEvents,
                ).toJson(),
              );
            case RpcMethods.threadUpdate:
              t.respondSuccess(
                req.id,
                ThreadUpdateResult(
                  thread: buildTestThread(
                    id: 'th-multi',
                    hostId: hostId,
                    projectId: 'proj-1',
                    title: '多阶段回归检查',
                    readSeq: multiWaveEvents.last.seq,
                    latestSeq: multiWaveEvents.last.seq,
                  ),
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
              hostName: '工作室 Mac',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-multi',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const ThreadPage(threadId: 'th-multi'),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Transcript wrapped in SelectionArea, zero Material Card boxes, unboxed final Markdown.
        expect(find.byType(SelectionArea), findsOneWidget);
        expect(find.byType(Card), findsNothing);
        expect(find.byType(GptMarkdown), findsOneWidget);
        expect(find.text('检查工作区并依次运行全部检查命令'), findsOneWidget);
        expect(find.text('全部检查命令均已通过，未发现回归问题。'), findsOneWidget);
        // Outside-work notice remains visible even while WorkHeader is collapsed!
        expect(find.text('已自动复用本地缓存依赖'), findsOneWidget);

        // Layer 1: ended turn defaults to collapsed WorkHeader ("用时 18 秒").
        expect(find.text('用时 18 秒'), findsOneWidget);
        expect(find.text('第一批基础检查完成，继续执行回归测试。'), findsNothing);
        expect(find.text('已执行 5 命令'), findsNothing);
        // Baseline/final checkpoints do not clutter timeline.
        expect(find.textContaining('baseline'), findsNothing);
        expect(find.textContaining('final'), findsNothing);

        // Tap Layer 1 WorkHeader -> reveals intermediate message + merged SummaryGroups!
        await tester.tap(
          find.byKey(const ValueKey<String>('work-header-run-multi')),
        );
        await tester.pumpAndSettle();

        expect(find.text('第一批基础检查完成，继续执行回归测试。'), findsOneWidget);
        expect(find.text('已执行 3 命令'), findsOneWidget);
        expect(find.text('已执行 5 命令'), findsOneWidget);
        // Layer 2 SummaryGroup starts collapsed (individual commands hidden until tapped).
        expect(find.textContaining('echo wave3-step-2'), findsNothing);

        // Tap Layer 2 SummaryGroup ("已执行 5 命令") -> expands vertical-guide command list.
        await tester.tap(find.text('已执行 5 命令'));
        await tester.pumpAndSettle();
        expect(find.textContaining('echo wave2-step-1'), findsOneWidget);
        expect(find.textContaining('echo wave3-step-2'), findsOneWidget);
      },
    );

    testWidgets(
      'Running turn stays expanded with live tail preview and hides 工作中 when waiting on approval',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 115);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        final fixedNow = DateTime.utc(2026, 12, 1, 10, 0, 12);

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '工作室 Mac',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 1,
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
              t.respondSuccess(
                req.id,
                const ThreadSubscribeResult(
                  latestSeq: 4,
                  hasMore: false,
                  activeRun: RunSummary(
                    id: 'run-live',
                    threadId: 'th-live',
                    status: RunStatus.running,
                    startedAt: '2026-12-01T10:00:05Z',
                  ),
                  events: <ThreadEvent>[
                    ThreadEvent(
                      seq: 1,
                      threadId: 'th-live',
                      createdAt: '2026-12-01T10:00:04Z',
                      payload: ThreadEventPayloadMessageUser(text: '运行完整检查'),
                    ),
                    ThreadEvent(
                      seq: 2,
                      threadId: 'th-live',
                      runId: 'run-live',
                      createdAt: '2026-12-01T10:00:05Z',
                      payload: ThreadEventPayloadRunStarted(),
                    ),
                    ThreadEvent(
                      seq: 3,
                      threadId: 'th-live',
                      runId: 'run-live',
                      createdAt: '2026-12-01T10:00:06Z',
                      payload: ThreadEventPayloadToolCompleted(
                        toolId: 't-read',
                        toolName: 'Read',
                        output: 'ok',
                        isError: false,
                      ),
                    ),
                    ThreadEvent(
                      seq: 4,
                      threadId: 'th-live',
                      runId: 'run-live',
                      createdAt: '2026-12-01T10:00:08Z',
                      payload: ThreadEventPayloadToolStarted(
                        toolId: 't-bash',
                        toolName: 'Bash',
                        summary: 'cargo test --workspace',
                      ),
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadUpdate:
              t.respondSuccess(
                req.id,
                ThreadUpdateResult(
                  thread: buildTestThread(
                    id: 'th-live',
                    hostId: hostId,
                    projectId: 'proj-1',
                    title: '运行完整检查',
                    status: ThreadStatus.running,
                    readSeq: 4,
                    latestSeq: 4,
                  ),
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
            clockProvider.overrideWithValue(() => fixedNow),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '工作室 Mac',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-live',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const ThreadPage(threadId: 'th-live'),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Active turn shows live tail preview of active tool and "工作中 7 秒".
        expect(find.text('正在执行 cargo test --workspace'), findsOneWidget);
        expect(find.text('工作中 7 秒'), findsOneWidget);

        // Once a pending approval arrives, 工作中 indicator hides cleanly.
        transport.deliverNotification(
          RpcNotifications.requestPending,
          const RequestPendingParams(
            request: PendingRequestView(
              id: 'req-wait',
              threadId: 'th-live',
              runId: 'run-live',
              kind: PendingRequestKind.approval,
              createdAt: '2026-12-01T10:00:10Z',
              approval: ApprovalPayload(
                toolName: 'Bash',
                command: 'cargo test --workspace',
              ),
            ),
          ).toJson(),
        );
        await tester.pumpAndSettle();

        expect(find.text('工作中 7 秒'), findsNothing);
        expect(find.text('等待审批'), findsOneWidget);

        // Unmount cleanly so active 1s timer cancels before test exit.
        await tester.pumpWidget(const SizedBox.shrink());
        await tester.pump();
      },
    );

    testWidgets(
      'SidebarPage eliminates FloatingActionButton and Material Card nesting',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 113);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: 'MacBook Pro',
                  protocolVersion: 1,
                  runtime: 'pigcode-host',
                  activeRuns: 1,
                  pendingRequests: 0,
                ).toJson(),
              );
            case RpcMethods.projectList:
              t.respondSuccess(
                req.id,
                ProjectListResult(
                  projects: <ProjectSummary>[
                    buildTestProject(
                      id: 'p-1',
                      name: 'pigcode',
                      rootPath: '/Users/dev/pigcode',
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                ThreadListResult(
                  threads: <ThreadSummary>[
                    buildTestThread(
                      id: 'th-a',
                      hostId: hostId,
                      projectId: 'p-1',
                      title: '优化手机端会话排版',
                      status: ThreadStatus.running,
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadDraftOptions:
              t.respondSuccess(req.id, buildTestDraftOptions().toJson());
          }
        };

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) => FakeHostConnectionDriver(
            transport: transport,
            connectChannel: TransportChannel.lan,
          ),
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
              hostName: 'MacBook Pro',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-flat-sidebar',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const SidebarPage(),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.byType(FloatingActionButton), findsNothing);
        expect(find.byType(Card), findsNothing);
        expect(
          find.byKey(const ValueKey<String>('sidebar-new-thread-fab')),
          findsOneWidget,
        );
        expect(find.textContaining('/Users/dev'), findsNothing);
      },
    );
  });
}
