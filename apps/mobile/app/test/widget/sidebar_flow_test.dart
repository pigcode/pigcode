import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/app_shell.dart';
import 'package:pigcode_mobile/core/agent_accent_badge.dart';
import 'package:pigcode_mobile/features/sidebar/sidebar_page.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';

void main() {
  group('Sidebar & New Thread widget flows', () {
    test('主机的类型决定实例图标，兼容旧版和未知类型', () {
      for (final entry in const {
        'codex': 'X',
        'claudeAgent': 'C',
        'cursor': 'G',
        'opencode': 'O',
        'antigravity': 'A',
        'muse': 'M',
        'pi': 'P',
        'fx': 'F',
        'kiro': 'K',
      }.entries) {
        expect(
          resolveAgentEmblem(
            driverKind: entry.key,
            agentId: 'acp',
            presetId: 'opencode-acp',
            displayName: '研发',
          ),
          entry.value,
        );
      }
      expect(resolveAgentEmblem(agentId: 'cursor'), 'R');
      expect(
        resolveAgentEmblem(
          driverKind: 'future',
          agentId: 'acp',
          displayName: '\u{1f40b}研究',
        ),
        '\u{1f40b}',
      );
      expect(
        resolveAgentEmblem(
          driverKind: 'acpRegistry',
          agentId: 'acp',
          displayName: '开发',
        ),
        '开',
      );
    });
    testWidgets('手机横屏大字号时可以滚动到主机入口', (tester) async {
      var opened = false;
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(568, 320);
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      await tester.pumpWidget(
        ProviderScope(
          overrides: [
            secureStoreProvider.overrideWithValue(InMemorySecureStore()),
          ],
          child: MaterialApp(
            builder: (context, child) => MediaQuery(
              data: MediaQuery.of(
                context,
              ).copyWith(textScaler: const TextScaler.linear(1.6)),
              child: child!,
            ),
            home: SidebarPage(onNavigateToHosts: () => opened = true),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('连接你的第一台主机'), findsOneWidget);
      await tester.ensureVisible(find.text('前往主机'));
      await tester.tap(find.text('前往主机'));
      await tester.pumpAndSettle();
      expect(opened, isTrue);
    });

    testWidgets('辅助大字下底部导航、筛选和会话表单都能完整显示', (tester) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(375, 667);
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      final key = await testHostKeyPair(seedByte: 82);
      final id = await key.fingerprintHex();
      final rpc = FakeRpcTransport();
      rpc.onRequest = (req, t) {
        final response = switch (req.method) {
          RpcMethods.hostStatus => HostStatusResult(
            hostId: id,
            hostName: '测试主机',
            protocolVersion: 1,
            runtime: 'test',
            activeRuns: 0,
            pendingRequests: 0,
          ).toJson(),
          RpcMethods.projectList => ProjectListResult(
            projects: [buildTestProject(id: 'p1', name: '小型记账本')],
          ).toJson(),
          RpcMethods.threadList => const ThreadListResult(
            threads: <ThreadSummary>[],
          ).toJson(),
          RpcMethods.threadDraftOptions => buildTestDraftOptions().toJson(),
          _ => <String, Object?>{},
        };
        t.respondSuccess(req.id, response);
      };
      final container = ProviderContainer(
        overrides: [
          secureStoreProvider.overrideWithValue(InMemorySecureStore()),
          connectionDriverFactoryProvider.overrideWithValue(
            FakeHostConnectionDriverFactory(
              driverBuilder: (_) => FakeHostConnectionDriver(transport: rpc),
            ),
          ),
        ],
      );
      addTearDown(container.dispose);
      await container
          .read(hostProfilesProvider.notifier)
          .savePairedHost(
            hostId: id,
            hostName: '测试主机',
            hostPublicKey: key.publicKeyBase64Url,
            relayUrl: 'wss://relay.example.com/ws/v1/connect',
            relayToken: 'test',
          );
      await container.read(connectionProvider.notifier).connectToHost(id);
      await tester.pumpWidget(
        UncontrolledProviderScope(
          container: container,
          child: MaterialApp(
            builder: (context, child) => MediaQuery(
              data: MediaQuery.of(
                context,
              ).copyWith(textScaler: const TextScaler.linear(2.8)),
              child: child!,
            ),
            home: const AppShell(autoBootstrap: false),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      final nav = find.byKey(const ValueKey<String>('nav-threads-tab'));
      expect(tester.getSize(nav).height, greaterThan(60));
      final pill = find.byKey(const ValueKey<String>('sidebar-filter-pinned'));
      expect(tester.getSize(pill).height, greaterThan(40));
      await tester.tap(pill);
      await tester.pumpAndSettle();
      expect(container.read(sidebarProvider).pinnedOnly, isTrue);
      await tester.tap(find.byTooltip('新建会话'));
      await tester.pumpAndSettle();
      final project = find.byKey(
        const ValueKey<String>('new-thread-project-dropdown'),
      );
      expect(tester.takeException(), isNull);
      expect(
        tester.getRect(project).top,
        greaterThan(tester.getRect(find.text('所属项目')).bottom),
      );
      expect(tester.getSize(project).width, greaterThan(300));
      final submit = find.byKey(
        const ValueKey<String>('new-thread-submit-button'),
      );
      await tester.ensureVisible(submit);
      await tester.pumpAndSettle();
      expect(tester.getSize(submit).height, greaterThan(44));
      expect(tester.takeException(), isNull);
    });

    testWidgets(
      'groups threads by project without leaking rootPath, toggles pin/archive, and creates a new thread',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 83);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();

        var threads = <ThreadSummary>[
          buildTestThread(
            id: 'th-1',
            hostId: hostId,
            projectId: 'proj-1',
            title: '修复连接重连逻辑',
            status: ThreadStatus.running,
            unread: true,
            readSeq: 3,
            latestSeq: 7,
            updatedAt: '2026-11-30T11:30:00Z',
          ),
          buildTestThread(
            id: 'th-2',
            hostId: hostId,
            projectId: 'proj-1',
            title: '旧版本迁移记录',
            archived: true,
            updatedAt: '2026-11-29T08:00:00Z',
          ),
        ];
        var liveDraft = buildTestDraftOptions();
        ThreadCreateParams? createdParams;
        ProjectId? draftProjectId;

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '开发主机',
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
                    // Even if rootPath were ever present in a fixture, mobile UI MUST NOT render it.
                    buildTestProject(
                      id: 'proj-1',
                      name: 'Pigcode 主仓',
                      rootPath: '/Users/secret/private-host-path',
                    ),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadList:
              final params = ThreadListParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              final list = params.includeArchived == true
                  ? threads
                  : threads.where((th) => !th.archived).toList();
              t.respondSuccess(
                req.id,
                ThreadListResult(threads: list).toJson(),
              );
            case RpcMethods.threadUpdate:
              final params = ThreadUpdateParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              threads = threads.map((th) {
                if (th.id != params.threadId) {
                  return th;
                }
                return buildTestThread(
                  id: th.id,
                  hostId: th.hostId,
                  projectId: th.projectId,
                  title: th.title,
                  status: th.status,
                  pinned: params.pinned ?? th.pinned,
                  archived: params.archived ?? th.archived,
                  unread: th.unread,
                  readSeq: params.readSeq ?? th.readSeq,
                  latestSeq: th.latestSeq,
                );
              }).toList();
              final updated = threads.firstWhere(
                (th) => th.id == params.threadId,
              );
              t.respondSuccess(
                req.id,
                ThreadUpdateResult(thread: updated).toJson(),
              );
            case RpcMethods.threadDraftOptions:
              if (req.params case final Map<String, Object?> params) {
                draftProjectId = ThreadDraftOptionsParams.fromJson(
                  params,
                ).projectId;
              }
              t.respondSuccess(req.id, liveDraft.toJson());
            case RpcMethods.threadCreate:
              createdParams = ThreadCreateParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              final created = buildTestThread(
                id: 'th-new',
                hostId: hostId,
                projectId: createdParams!.projectId,
                title: createdParams!.text,
                status: ThreadStatus.running,
                updatedAt: '2026-11-30T12:00:00Z',
              );
              threads = <ThreadSummary>[created, ...threads];
              t.respondSuccess(
                req.id,
                ThreadCreateResult(
                  receipt: CommandReceipt(
                    commandId: createdParams!.commandId,
                    createdAt: fixedTestNow.toIso8601String(),
                    result: const <String, Object?>{'ok': true},
                  ),
                  runId: 'run-new',
                  thread: created,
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
            case RpcMethods.threadUnsubscribe:
              t.respondSuccess(
                req.id,
                const ThreadUnsubscribeResult(unsubscribed: true).toJson(),
              );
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
            uuidGeneratorProvider.overrideWithValue(() => 'uuid-ui-create-1'),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '开发主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-ui-sidebar',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: const MaterialApp(home: SidebarPage()),
          ),
        );
        await tester.pumpAndSettle();

        // Project name is shown, rootPath is strictly hidden, unread badge shows 4.
        expect(find.text('Pigcode 主仓'), findsOneWidget);
        expect(find.textContaining('/Users/secret'), findsNothing);
        expect(find.text('修复连接重连逻辑'), findsOneWidget);
        expect(find.text('4'), findsOneWidget);
        expect(find.text('直连 LAN'), findsOneWidget);
        expect(find.text('旧版本迁移记录'), findsNothing);

        // Pin thread via popup menu.
        await tester.tap(
          find.byKey(const ValueKey<String>('thread-menu-th-1')),
        );
        await tester.pumpAndSettle();
        await tester.tap(find.text('置顶会话'));
        await tester.pumpAndSettle();
        expect(find.byIcon(Icons.push_pin), findsOneWidget);

        // Toggle show archived filter chip -> archived thread becomes visible.
        await tester.tap(
          find.byKey(const ValueKey<String>('sidebar-filter-archived')),
        );
        await tester.pumpAndSettle();
        expect(find.text('旧版本迁移记录'), findsOneWidget);

        // Open New Thread bottom sheet and create a thread with plan mode enabled.
        await tester.tap(
          find.byKey(const ValueKey<String>('sidebar-new-thread-fab')),
        );
        await tester.pumpAndSettle();

        Future<void> changeAgents(ThreadDraftOptionsResult draft) async {
          liveDraft = draft;
          transport.deliverNotification(
            RpcNotifications.capabilitiesChanged,
            const CapabilitiesChangedParams(
              kind: CapabilityChangeKind.agents,
              projectId: 'proj-1',
            ).toJson(),
          );
          await tester.pump();
          await tester.pumpAndSettle();
        }

        await changeAgents(
          const ThreadDraftOptionsResult(
            defaultInstanceId: 'opencode_2',
            defaultModelId: 'selected',
            instances: [
              AgentInstanceOption(
                id: 'opencode',
                driverKind: 'opencode',
                agentId: 'opencode',
                displayName: '研发',
                enabled: true,
                available: true,
              ),
              AgentInstanceOption(
                id: 'opencode_2',
                driverKind: 'opencode',
                agentId: 'opencode',
                displayName: '研发',
                enabled: true,
                available: true,
                hiddenModels: ['private'],
                models: [
                  AgentModelOption(id: 'private', displayName: '隐藏模型'),
                  AgentModelOption(id: 'selected', displayName: '项目模型'),
                ],
              ),
              AgentInstanceOption(
                id: 'off',
                agentId: 'codex',
                displayName: '已停用',
                enabled: false,
                available: true,
              ),
              AgentInstanceOption(
                id: 'unavailable',
                agentId: 'future',
                displayName: '缺少驱动',
                enabled: true,
                available: false,
              ),
            ],
          ),
        );
        final instancePicker = tester.widget<DropdownButton<String>>(
          find.byKey(const ValueKey<String>('new-thread-instance-dropdown')),
        );
        expect(instancePicker.value, 'opencode_2');
        expect(instancePicker.items!.map((i) => i.value), [
          'opencode',
          'opencode_2',
        ]);
        expect(find.text('研发 · opencode_2'), findsOneWidget);
        final modelPicker = tester.widget<DropdownButton<String>>(
          find.byKey(const ValueKey<String>('new-thread-model-dropdown')),
        );
        expect(modelPicker.items!.map((i) => i.value), ['selected']);
        expect(modelPicker.value, 'selected');

        // A prompt binds the default instance even without touching the picker.
        // An update must never redirect unsent text to a different account.
        final prompt = find.byKey(
          const ValueKey<String>('new-thread-prompt-input'),
        );
        final picker = find.byKey(
          const ValueKey<String>('new-thread-instance-dropdown'),
        );
        await tester.enterText(prompt, '仅发送给当前工作账号');
        await tester.pumpAndSettle();
        final beforeSwitch = liveDraft;
        await changeAgents(
          ThreadDraftOptionsResult(
            defaultInstanceId: 'opencode',
            instances: beforeSwitch.instances,
          ),
        );
        expect(
          tester.widget<DropdownButton<String>>(picker).value,
          'opencode_2',
        );
        await changeAgents(
          ThreadDraftOptionsResult(
            defaultInstanceId: 'opencode',
            instances: [beforeSwitch.instances.first],
          ),
        );
        expect(tester.widget<DropdownButton<String>>(picker).value, isNull);
        expect(find.text('原实例已不可用，请重新选择'), findsOneWidget);
        expect(find.text('仅发送给当前工作账号'), findsOneWidget);
        expect(
          tester
              .widget<FilledButton>(
                find.byKey(const ValueKey<String>('new-thread-submit-button')),
              )
              .onPressed,
          isNull,
        );
        await changeAgents(beforeSwitch);
        expect(tester.widget<DropdownButton<String>>(picker).value, isNull);
        await tester.tap(
          find.byKey(const ValueKey<String>('new-thread-instance-dropdown')),
        );
        await tester.pumpAndSettle();
        await tester.tap(find.text('研发 · opencode').last);
        await tester.pumpAndSettle();
        await changeAgents(const ThreadDraftOptionsResult(instances: []));
        expect(find.text('此项目暂无可用 Agent'), findsOneWidget);
        expect(
          tester
              .widget<FilledButton>(
                find.byKey(const ValueKey<String>('new-thread-submit-button')),
              )
              .onPressed,
          isNull,
        );
        await changeAgents(buildTestDraftOptions());
        expect(find.text('原实例已不可用，请重新选择'), findsOneWidget);
        final refreshedPicker = tester.widget<DropdownButton<String>>(
          find.byKey(const ValueKey<String>('new-thread-instance-dropdown')),
        );
        expect(refreshedPicker.value, isNull);
        await tester.tap(
          find.byKey(const ValueKey<String>('new-thread-instance-dropdown')),
        );
        await tester.pumpAndSettle();
        await tester.tap(find.text('Claude Code').last);
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('new-thread-plan-mode-switch')),
        );
        await tester.pumpAndSettle();

        await tester.enterText(
          find.byKey(const ValueKey<String>('new-thread-prompt-input')),
          '编写端到端回归测试',
        );
        await tester.pumpAndSettle();

        await tester.tap(
          find.byKey(const ValueKey<String>('new-thread-submit-button')),
        );
        await tester.pumpAndSettle();

        expect(createdParams, isNotNull);
        expect(createdParams!.commandId, equals('uuid-ui-create-1'));
        expect(createdParams!.projectId, equals('proj-1'));
        expect(draftProjectId, equals('proj-1'));
        expect(createdParams!.instanceId, equals('claude-default'));
        expect(createdParams!.planMode, isTrue);
        expect(createdParams!.text, equals('编写端到端回归测试'));
        // Automatically navigated into ThreadPage for the created thread.
        expect(find.text('编写端到端回归测试'), findsOneWidget);
      },
    );

    testWidgets(
      'NewThreadSheet updates per-model thinking depth dynamically and forwards effort in thread.create',
      (tester) async {
        final store = InMemorySecureStore();
        final hostKey = await testHostKeyPair(seedByte: 84);
        final hostId = await hostKey.fingerprintHex();
        final transport = FakeRpcTransport();
        ThreadCreateParams? createdParams;

        const antigravityDraftOptions = ThreadDraftOptionsResult(
          defaultInstanceId: 'antigravity-acp',
          instances: <AgentInstanceOption>[
            AgentInstanceOption(
              id: 'antigravity-acp',
              agentId: 'antigravity',
              displayName: 'Antigravity (ACP)',
              available: true,
              enabled: true,
              defaultModelId: 'gemini-4-neon',
              supportsPlanMode: false,
              models: <AgentModelOption>[
                AgentModelOption(
                  id: 'gemini-4-neon',
                  displayName: 'Gemini 4 Neon',
                  defaultEffort: 'medium',
                  efforts: <ModelEffortOption>[
                    ModelEffortOption(value: 'low', label: 'Low'),
                    ModelEffortOption(value: 'medium', label: 'Medium'),
                    ModelEffortOption(value: 'high', label: 'High'),
                    ModelEffortOption(value: 'xhigh', label: 'Extra High'),
                  ],
                ),
                AgentModelOption(
                  id: 'claude-opus-5-5',
                  displayName: 'Claude Opus 5.5',
                  efforts: <ModelEffortOption>[
                    ModelEffortOption(value: 'low', label: 'Low'),
                    ModelEffortOption(value: 'medium', label: 'Medium'),
                    ModelEffortOption(value: 'high', label: 'High'),
                  ],
                ),
                AgentModelOption(
                  id: 'gemini-pro-orchestrator',
                  displayName: 'Orchestrator (Carbon)',
                ),
              ],
              supportedPermissionModes: <PermissionMode>[
                PermissionMode.fullAccess,
                PermissionMode.approvalRequired,
              ],
            ),
          ],
        );

        transport.onRequest = (req, t) {
          switch (req.method) {
            case RpcMethods.hostStatus:
              t.respondSuccess(
                req.id,
                HostStatusResult(
                  hostId: hostId,
                  hostName: '开发主机',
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
                    buildTestProject(id: 'proj-1', name: 'Pigcode 主仓'),
                  ],
                ).toJson(),
              );
            case RpcMethods.threadList:
              t.respondSuccess(
                req.id,
                const ThreadListResult(threads: <ThreadSummary>[]).toJson(),
              );
            case RpcMethods.threadDraftOptions:
              t.respondSuccess(req.id, antigravityDraftOptions.toJson());
            case RpcMethods.threadCreate:
              createdParams = ThreadCreateParams.fromJson(
                req.params! as Map<String, Object?>,
              );
              final created = buildTestThread(
                id: 'th-effort-1',
                hostId: hostId,
                projectId: createdParams!.projectId,
                title: createdParams!.text,
                status: ThreadStatus.running,
              );
              t.respondSuccess(
                req.id,
                ThreadCreateResult(
                  receipt: CommandReceipt(
                    commandId: createdParams!.commandId,
                    createdAt: fixedTestNow.toIso8601String(),
                    result: const <String, Object?>{'ok': true},
                  ),
                  runId: 'run-effort-1',
                  thread: created,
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
            case RpcMethods.threadUnsubscribe:
              t.respondSuccess(
                req.id,
                const ThreadUnsubscribeResult(unsubscribed: true).toJson(),
              );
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
            uuidGeneratorProvider.overrideWithValue(() => 'uuid-effort-create'),
          ],
        );
        addTearDown(container.dispose);

        await container
            .read(hostProfilesProvider.notifier)
            .savePairedHost(
              hostId: hostId,
              hostName: '开发主机',
              hostPublicKey: hostKey.publicKeyBase64Url,
              relayUrl: 'wss://relay.example.com/ws/v1/connect',
              relayToken: 'tok-ui-effort',
            );
        await container.read(connectionProvider.notifier).connectToHost(hostId);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: const MaterialApp(home: SidebarPage()),
          ),
        );
        await tester.pumpAndSettle();

        await tester.tap(
          find.byKey(const ValueKey<String>('sidebar-new-thread-fab')),
        );
        await tester.pumpAndSettle();

        // Gemini 4 Neon shows 默认 + 低/中/高/超高.
        expect(
          find.byKey(const ValueKey<String>('new-thread-effort-row')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('new-thread-effort-xhigh')),
          findsOneWidget,
        );

        // Select xhigh on Gemini 4 Neon.
        await tester.tap(
          find.byKey(const ValueKey<String>('new-thread-effort-xhigh')),
        );
        await tester.pumpAndSettle();

        // Switch model to Claude Opus 5.5 -> xhigh disappears and effort resets to 默认.
        await tester.tap(
          find.byKey(const ValueKey<String>('new-thread-model-dropdown')),
        );
        await tester.pumpAndSettle();
        await tester.tap(find.text('Claude Opus 5.5').last);
        await tester.pumpAndSettle();

        expect(
          find.byKey(const ValueKey<String>('new-thread-effort-row')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('new-thread-effort-high')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('new-thread-effort-xhigh')),
          findsNothing,
        );

        // Switch model to Orchestrator (Carbon) -> effort row is completely omitted.
        await tester.tap(
          find.byKey(const ValueKey<String>('new-thread-model-dropdown')),
        );
        await tester.pumpAndSettle();
        await tester.tap(find.text('Orchestrator (Carbon)').last);
        await tester.pumpAndSettle();

        expect(
          find.byKey(const ValueKey<String>('new-thread-effort-row')),
          findsNothing,
        );

        // Switch back to Gemini 4 Neon -> saved xhigh preference is restored and submitted.
        await tester.tap(
          find.byKey(const ValueKey<String>('new-thread-model-dropdown')),
        );
        await tester.pumpAndSettle();
        await tester.tap(find.text('Gemini 4 Neon').last);
        await tester.pumpAndSettle();

        expect(
          find.byKey(const ValueKey<String>('new-thread-effort-xhigh')),
          findsOneWidget,
        );

        final promptField = find.byKey(
          const ValueKey<String>('new-thread-prompt-input'),
        );
        await tester.ensureVisible(promptField);
        await tester.pumpAndSettle();
        await tester.enterText(promptField, '使用超高思考深度做架构评审');
        await tester.pumpAndSettle();

        final submitButton = find.byKey(
          const ValueKey<String>('new-thread-submit-button'),
        );
        await tester.ensureVisible(submitButton);
        await tester.pumpAndSettle();
        await tester.tap(submitButton);
        await tester.pumpAndSettle();

        expect(createdParams, isNotNull);
        expect(createdParams!.instanceId, equals('antigravity-acp'));
        expect(createdParams!.modelId, equals('gemini-4-neon'));
        expect(createdParams!.effort, equals('xhigh'));
      },
    );
  });
}
