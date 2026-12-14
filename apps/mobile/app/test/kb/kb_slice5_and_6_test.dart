import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/approval/approval_card.dart';
import 'package:pigcode_mobile/features/kb/kb_distill_sheet.dart';
import 'package:pigcode_mobile/features/kb/kb_graph_view.dart';
import 'package:pigcode_mobile/features/kb/kb_mention_picker.dart';
import 'package:pigcode_mobile/features/kb/kb_workspace_page.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';
import 'kb_fake_host.dart';

Future<
  ({
    ProviderContainer container,
    FakeKbHostServer server,
    InMemoryKbLocalStore localStore,
  })
>
_pumpKbApp(
  WidgetTester tester, {
  required Widget home,
  Size size = const Size(393, 852),
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.resetPhysicalSize);
  addTearDown(tester.view.resetDevicePixelRatio);

  final store = InMemorySecureStore();
  final localStore = InMemoryKbLocalStore();
  final hostKey = await testHostKeyPair(seedByte: 109);
  final hostId = await hostKey.fingerprintHex();
  final server = FakeKbHostServer(hostId: hostId);
  final driverFactory = FakeHostConnectionDriverFactory(
    driverBuilder: (_) {
      final transport = FakeRpcTransport();
      server.attach(transport);
      return FakeHostConnectionDriver(
        transport: transport,
        connectChannel: TransportChannel.lan,
      );
    },
  );

  final container = ProviderContainer(
    overrides: <Override>[
      secureStoreProvider.overrideWithValue(store),
      connectionDriverFactoryProvider.overrideWithValue(driverFactory),
      kbLocalStoreProvider.overrideWithValue(localStore),
      kbAutosaveDebounceProvider.overrideWithValue(
        const Duration(milliseconds: 50),
      ),
      kbFeatureEnabledProvider.overrideWithValue(true),
    ],
  );
  addTearDown(container.dispose);

  await container
      .read(hostProfilesProvider.notifier)
      .savePairedHost(
        hostId: hostId,
        hostName: '测试开发主机',
        hostPublicKey: hostKey.publicKeyBase64Url,
        relayUrl: 'wss://relay.example.com/ws/v1/connect',
        relayToken: 'tok-kb-s56',
      );
  container.read(kbProvider);
  await container.read(connectionProvider.notifier).connectToHost(hostId);
  await container.read(kbProvider.notifier).refreshKbs();

  await tester.pumpWidget(
    UncontrolledProviderScope(
      container: container,
      child: MaterialApp(theme: PigcodeTheme.light(), home: home),
    ),
  );
  await tester.pumpAndSettle(const Duration(milliseconds: 250));
  return (container: container, server: server, localStore: localStore);
}

void main() {
  group('Slice 5: Pure-Dart Force-Directed Graph (500+ nodes & Live UI)', () {
    test('520-node force-directed layout settles fast with finite positions, degree scaling & hit-test', () {
      const nodeCount = 520;
      final nodes = <KbGraphNode>[
        for (var i = 0; i < nodeCount; i++)
          KbGraphNode(
            id: 'note_$i',
            label: i == 0 ? '架构总览' : '笔记 $i',
            relPath: 'notes/note_$i.md',
            degree: i == 0 ? 24 : (i % 7) + 1,
            isGhost: i % 25 == 24,
          ),
      ];
      final edges = <KbGraphEdge>[
        for (var i = 1; i < nodeCount; i++)
          KbGraphEdge(
            source: 'note_${i % 12}',
            target: 'note_$i',
            kind: KbLinkKind.wikilink,
            weight: 1,
          ),
      ];

      final graph = KbGraphResult(
        kbId: 'kb_arch',
        centerNodeId: 'note_0',
        nodes: nodes,
        edges: edges,
      );

      final sw = Stopwatch()..start();
      final layout = KbForceGraphLayout.fromResult(graph);
      layout.settle(45);
      sw.stop();

      expect(layout.nodes.length, equals(nodeCount));
      expect(sw.elapsedMilliseconds, lessThan(2000));
      for (final n in layout.nodes) {
        expect(n.x.isFinite, isTrue);
        expect(n.y.isFinite, isTrue);
      }
      // Hub node (degree 24 + center) renders noticeably larger than leaf node.
      expect(layout.nodes[0].radius, greaterThan(layout.nodes[1].radius));
      // Hit-testing exact center hits node 0.
      expect(layout.hitTest(Offset(layout.nodes[0].x, layout.nodes[0].y)), equals(0));
    });

    testWidgets('Global Graph opens from collapsed browser row, filters & keeps zero desktop_only calls', (tester) async {
      final h = await _pumpKbApp(tester, home: const KbWorkspacePage());

      // Collapsed `图谱` entry below file tree opens full-screen Global Graph.
      await tester.tap(find.byKey(const ValueKey<String>('kb-section-graph')));
      await tester.pumpAndSettle();

      expect(find.byKey(const ValueKey<String>('kb-global-graph-page')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('kb-global-graph-canvas')), findsOneWidget);
      expect(h.server.invokedMethods, contains(RpcMethods.kbGraphGlobal));

      // Open filter sheet, toggle ghost nodes off, and apply.
      await tester.tap(find.byKey(const ValueKey<String>('kb-graph-filter-button')));
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey<String>('kb-graph-filter-sheet')), findsOneWidget);
      await tester.tap(find.byKey(const ValueKey<String>('kb-graph-ghost-switch')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey<String>('kb-graph-filter-apply')));
      await tester.pumpAndSettle();

      expect(
        h.container.read(kbProvider).globalGraph?.nodes.any((n) => n.isGhost),
        isFalse,
      );
      for (final method in h.server.invokedMethods) {
        expect(DesktopOnlyRpcMethods.all, isNot(contains(method)));
      }
    });

    testWidgets('Editor Inspector 5th tab renders Local Graph with 1-hop / 2-hop depth toggle', (tester) async {
      final h = await _pumpKbApp(tester, home: const KbWorkspacePage());

      await tester.tap(
        find.byKey(const ValueKey<String>('kb-tree-note-engineering/架构决策.md')),
      );
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const ValueKey<String>('kb-editor-more-menu')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey<String>('kb-menu-inspector')));
      await tester.pumpAndSettle();

      // Tap 5th tab `图谱`.
      await tester.tap(find.text('图谱'));
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey<String>('kb-local-graph-canvas')), findsOneWidget);
      expect(h.server.invokedMethods, contains(RpcMethods.kbGraphLocal));

      // Toggle depth to 2 hops.
      await tester.tap(find.text('2 跳'));
      await tester.pumpAndSettle();
      expect(h.container.read(kbProvider).localGraphDepth, equals(2));
    });
  });

  group('Slice 5: 3-Layout Declarative Data Views & Templates', () {
    testWidgets('视图切库后仍保存到原库，并基于最后一次读取的定义更新', (tester) async {
      final h = await _pumpKbApp(tester, home: const KbWorkspacePage());
      Future<void> tapKey(String key) async {
        final item = find.byKey(ValueKey<String>(key));
        await tester.ensureVisible(item);
        await tester.tap(item);
        await tester.pumpAndSettle();
      }
      await tapKey('kb-section-views');
      await tapKey('kb-view-item-adr-board');
      await tapKey('kb-view-layout-card');
      await tester.runAsync(() async {
        await h.container.read(kbProvider.notifier).selectKb('kb_docs');
      });
      await tester.pumpAndSettle();
      await tapKey('kb-view-filter-button');
      await tapKey('kb-view-config-save');
      expect(h.server.lastViewUpsert?.kbId, 'kb_arch');
      expect(h.server.lastViewUpsert?.expectedView?.layout, KbViewLayout.table);
      expect(h.server.lastViewUpsert?.view.layout, KbViewLayout.card);
      expect(h.server.viewsByKb['kb_docs'] ?? [], isEmpty);
    });

    testWidgets('Table inline cell edit, Card view, and Board column move persist live via kb.note.update', (tester) async {
      final h = await _pumpKbApp(tester, home: const KbWorkspacePage());

      // Expand collapsed `视图` section and open saved `ADR 决策视图`.
      await tester.tap(find.byKey(const ValueKey<String>('kb-section-views')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey<String>('kb-view-item-adr-board')));
      await tester.pumpAndSettle();

      expect(find.byKey(const ValueKey<String>('kb-data-view-page')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('kb-data-view-table')), findsOneWidget);
      expect(h.server.invokedMethods, contains(RpcMethods.kbViewQuery));

      // 1. Table inline edit: tap `status` cell -> pick `accepted` -> persisted!
      await tester.tap(
        find.byKey(
          const ValueKey<String>('kb-view-cell-engineering/架构决策.md-status'),
        ),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey<String>('kb-cell-option-accepted')));
      await tester.pumpAndSettle();

      expect(
        h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!.properties['status'],
        equals('accepted'),
      );

      // 2. Switch to Card layout.
      await tester.tap(find.byKey(const ValueKey<String>('kb-view-layout-card')));
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey<String>('kb-data-view-cards')), findsOneWidget);
      expect(
        find.byKey(const ValueKey<String>('kb-view-card-engineering/架构决策.md')),
        findsOneWidget,
      );

      // 3. Switch to Board layout & move card from `accepted` -> `deprecated`.
      await tester.tap(find.byKey(const ValueKey<String>('kb-view-layout-board')));
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey<String>('kb-data-view-board')), findsOneWidget);

      final moveFinder = find.byKey(
        const ValueKey<String>('kb-board-move-engineering/架构决策.md'),
      );
      await tester.ensureVisible(moveFinder);
      await tester.pumpAndSettle();
      await tester.tap(moveFinder);
      await tester.pumpAndSettle();
      await tester.tap(
        find.byKey(const ValueKey<String>('kb-board-move-target-deprecated')),
      );
      await tester.pumpAndSettle();

      expect(
        h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!.properties['status'],
        equals('deprecated'),
      );
      for (final method in h.server.invokedMethods) {
        expect(DesktopOnlyRpcMethods.all, isNot(contains(method)));
      }
    });

    testWidgets('Browser + -> 从模板新建 applies template variables & opens note', (tester) async {
      final h = await _pumpKbApp(tester, home: const KbWorkspacePage());

      await tester.tap(find.byKey(const ValueKey<String>('kb-browser-add-button')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey<String>('kb-quick-template-button')));
      await tester.pumpAndSettle();

      expect(find.byKey(const ValueKey<String>('kb-template-picker-sheet')), findsOneWidget);
      await tester.tap(find.byKey(const ValueKey<String>('kb-template-item-adr-template')));
      await tester.pumpAndSettle();

      await tester.enterText(
        find.byKey(const ValueKey<String>('kb-template-note-name-input')),
        '新缓存决策',
      );
      await tester.enterText(
        find.byKey(const ValueKey<String>('kb-template-var-owner')),
        'Alice',
      );
      await tester.tap(find.byKey(const ValueKey<String>('kb-template-apply-button')));
      await tester.pumpAndSettle();

      expect(h.server.invokedMethods, contains(RpcMethods.kbTemplateApply));
      final created = h.server.notesByKb['kb_arch']!['新缓存决策.md'];
      expect(created, isNotNull);
      expect(created!.rawContent, contains('owner: Alice'));
      expect(created.rawContent, contains('新缓存决策 的背景说明'));
    });
  });

  group('Slice 6: Batch KB Diff Approval Card, @ Mentions & Distill Loop', () {
    testWidgets('kb_propose_batch renders expandable unified diffs, high-risk badge & partial excludedIndices', (tester) async {
      ApprovalDecision? capturedDecision;
      String? capturedReason;

      const req = PendingRequestView(
        id: 'req_kb_batch_1',
        threadId: 'thread_1',
        runId: 'run_1',
        kind: PendingRequestKind.approval,
        createdAt: '2026-12-08T10:30:00Z',
        approval: ApprovalPayload(
          toolName: 'mcp__pigcode__kb_propose_batch',
          summary: '整理架构文档并清理过期草稿',
          riskLevel: 'high',
          allowsSessionGrant: false,
          input: <String, Object?>{
            'kind': 'kb_batch_diff',
            'tool': 'kb_propose_batch',
            'kbId': 'kb_arch',
            'kbName': '工程架构知识库',
            'effectivePolicy': 'approval_write',
            'summary': '批量更新 3 篇笔记',
            'highRisk': true,
            'highRiskReasons': <String>['delete_note'],
            'allowPartialExclusion': true,
            'items': <Map<String, Object?>>[
              <String, Object?>{
                'index': 0,
                'op': 'create_note',
                'relPath': 'adr/ADR-0005.md',
                'addedLines': 1,
                'removedLines': 0,
                'diff': '+++ adr/ADR-0005.md\n+新增架构决策内容',
              },
              <String, Object?>{
                'index': 1,
                'op': 'update_note',
                'relPath': 'engineering/架构决策.md',
                'addedLines': 1,
                'removedLines': 1,
                'diff': '@@ -1,2 +1,2 @@\n-旧内容\n+新内容',
                'diagnostics': <Map<String, Object?>>[
                  <String, Object?>{
                    'fieldKey': 'owner',
                    'kind': 'missing_required',
                    'message': '缺少 owner 字段',
                  },
                ],
              },
              <String, Object?>{
                'index': 2,
                'op': 'delete_type',
                'relPath': '.pigcode-kb/types/legacy.json',
                'schemaKind': 'note_type',
                'schemaSlug': 'legacy',
                'diff': '--- .pigcode-kb/types/legacy.json\n-legacy schema',
                'highRisk': true,
              },
            ],
          },
        ),
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: PigcodeTheme.light(),
          home: Scaffold(
            body: SingleChildScrollView(
              padding: const EdgeInsets.all(16),
              child: InlineApprovalCard(
                request: req,
                isSubmitting: false,
                onDecision: (d) => capturedDecision = d,
                onDecisionWithDetails: (d, {String? reason}) {
                  capturedDecision = d;
                  capturedReason = reason;
                },
              ),
            ),
          ),
        ),
      );

      expect(
        find.byKey(const ValueKey<String>('kb-approval-diff-card-req_kb_batch_1')),
        findsOneWidget,
      );
      expect(
        find.byKey(const ValueKey<String>('kb-approval-high-risk-req_kb_batch_1')),
        findsOneWidget,
      );
      // High-risk KB batch approval must NOT offer `本会话允许`.
      expect(find.text('本会话允许'), findsNothing);

      // Expand item #1 to inspect unified diff & soft diagnostic.
      await tester.tap(find.byKey(const ValueKey<String>('kb-approval-item-expand-1')));
      await tester.pumpAndSettle();
      expect(find.text('+新内容'), findsOneWidget);
      expect(find.textContaining('缺少 owner 字段'), findsOneWidget);

      // Uncheck item #1 -> selection count updates to 2/3 & approves with excludedIndices:[1].
      await tester.tap(find.byKey(const ValueKey<String>('kb-approval-item-check-1')));
      await tester.pumpAndSettle();
      expect(find.text('批准已选 (2/3)'), findsOneWidget);

      await tester.tap(find.byKey(const ValueKey<String>('approval-allow-once-req_kb_batch_1')));
      await tester.pumpAndSettle();

      expect(capturedDecision, equals(ApprovalDecision.allowOnce));
      expect(capturedReason, equals('{"excludedIndices":[1]}'));
    });

    testWidgets('KbDistillSheet previews with source provenance & commits note to KB', (tester) async {
      final h = await _pumpKbApp(
        tester,
        home: const Scaffold(
          body: KbDistillSheet(
            threadId: 'thread_42',
            runId: 'run_99',
            defaultTitle: '架构复盘总结',
          ),
        ),
      );

      expect(find.byKey(const ValueKey<String>('kb-distill-sheet')), findsOneWidget);
      expect(find.byKey(const ValueKey<String>('kb-distill-source-badge')), findsOneWidget);
      expect(
        find.descendant(
          of: find.byKey(const ValueKey<String>('kb-distill-source-badge')),
          matching: find.textContaining('thread_42'),
        ),
        findsOneWidget,
      );
      expect(h.server.invokedMethods, contains(RpcMethods.kbDistillPreview));

      await tester.tap(find.byKey(const ValueKey<String>('kb-distill-commit-button')));
      await tester.pumpAndSettle();

      expect(h.server.invokedMethods, contains(RpcMethods.kbDistillCommit));
      expect(h.server.notesByKb['kb_arch']!.containsKey('inbox/架构复盘总结.md'), isTrue);
    });

    testWidgets('KB Editor Send-to-Thread stages @note chip & StagedKbMentionsStrip formats prompt', (tester) async {
      var switchedToThreads = false;
      final h = await _pumpKbApp(
        tester,
        home: KbWorkspacePage(
          onNavigateToThreads: () => switchedToThreads = true,
        ),
      );

      await tester.tap(
        find.byKey(const ValueKey<String>('kb-tree-note-engineering/架构决策.md')),
      );
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const ValueKey<String>('kb-editor-more-menu')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey<String>('kb-menu-send-to-thread')));
      await tester.pumpAndSettle();

      expect(switchedToThreads, isTrue);
      final staged = h.container.read(kbProvider).stagedThreadMentions;
      expect(staged.length, equals(1));
      expect(staged.first.token, equals('@note:engineering/架构决策.md'));
      expect(
        composePromptWithKbMentions('请帮我评审这份 ADR', staged),
        equals('@note:engineering/架构决策.md\n请帮我评审这份 ADR'),
      );

      // Verify StagedKbMentionsStrip renders chip and removal works cleanly.
      final removed = <KbMentionRef>[];
      await tester.pumpWidget(
        MaterialApp(
          theme: PigcodeTheme.light(),
          home: Scaffold(
            body: StagedKbMentionsStrip(
              mentions: staged,
              onRemove: removed.add,
            ),
          ),
        ),
      );
      expect(find.byKey(const ValueKey<String>('kb-staged-mention-0')), findsOneWidget);
      await tester.tap(find.byKey(const ValueKey<String>('kb-staged-mention-remove-0')));
      expect(removed, equals(staged));
    });

    test('KbMentionRef.token quotes paths with spaces or quotes matching host parse_kb_prompt_mentions', () {
      final plain = KbMentionRef.note(
        kbId: 'kb_arch',
        relPath: 'engineering/架构决策.md',
      );
      expect(plain.token, equals('@note:engineering/架构决策.md'));

      final withSpaces = KbMentionRef.note(
        kbId: 'kb_arch',
        relPath: 'adr/ADR-0001 知识库架构总览.md',
      );
      expect(withSpaces.token, equals('@note:"adr/ADR-0001 知识库架构总览.md"'));
      expect(
        composePromptWithKbMentions('请总结架构', <KbMentionRef>[withSpaces]),
        equals('@note:"adr/ADR-0001 知识库架构总览.md"\n请总结架构'),
      );

      final withDoubleQuote = KbMentionRef.note(
        kbId: 'kb_arch',
        relPath: 'notes/My "Spec".md',
      );
      expect(withDoubleQuote.token, equals("@note:'notes/My \"Spec\".md'"));

      final folderWithSpaces = KbMentionRef.folder(
        kbId: 'kb_arch',
        folderPath: 'design docs/v2',
      );
      expect(folderWithSpaces.token, equals('@folder:"design docs/v2"'));
    });

    testWidgets('Multi-KB KbDistillSheet fetches per-KB types/templates without mutating activeKbId & resets dropdowns', (tester) async {
      final h = await _pumpKbApp(
        tester,
        home: const Scaffold(
          body: KbDistillSheet(
            threadId: 'thread_multi',
            runId: 'run_multi',
            defaultTitle: '规格沉淀',
          ),
        ),
      );

      // Seed distinct schema/template on secondary KB `kb_docs`.
      h.server.typesByKb['kb_docs'] = <KbNoteType>[
        const KbNoteType(
          slug: 'spec',
          name: '产品规格',
          schemaVersion: 1,
        ),
      ];
      h.server.templatesByKb['kb_docs'] = const <KbTemplateSummary>[
        KbTemplateSummary(
          slug: 'spec-tpl',
          name: '规格模板',
          noteType: 'spec',
          relPath: '.pigcode-kb/templates/spec-tpl.md',
        ),
      ];

      // Initially targets `kb_arch`: pick `adr` type first.
      expect(h.container.read(kbProvider).activeKbId, equals('kb_arch'));
      await tester.tap(find.byKey(const ValueKey<String>('kb-distill-type-dropdown')));
      await tester.pumpAndSettle();
      await tester.tap(find.text('架构决策 (ADR)').last);
      await tester.pumpAndSettle();

      // Switch target KB to `kb_docs` (`产品规格库`).
      await tester.tap(find.byKey(const ValueKey<String>('kb-distill-kb-dropdown')));
      await tester.pumpAndSettle();
      await tester.tap(find.text('产品规格库').last);
      await tester.pumpAndSettle();

      // Active workspace KB remains `kb_arch`, while dropdown resets cleanly & loads `kb_docs` types!
      expect(h.container.read(kbProvider).activeKbId, equals('kb_arch'));
      await tester.tap(find.byKey(const ValueKey<String>('kb-distill-type-dropdown')));
      await tester.pumpAndSettle();
      expect(find.text('产品规格'), findsWidgets);
      expect(find.text('架构决策 (ADR)'), findsNothing);
      await tester.tap(find.text('产品规格').last);
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const ValueKey<String>('kb-distill-commit-button')));
      await tester.pumpAndSettle();
      expect(h.server.notesByKb['kb_docs']!.containsKey('inbox/规格沉淀.md'), isTrue);
    });

    testWidgets('Send-to-Thread from note opened via Data View forwards onNavigateToThreads cleanly', (tester) async {
      var switchedToThreads = false;
      final h = await _pumpKbApp(
        tester,
        home: KbWorkspacePage(
          onNavigateToThreads: () => switchedToThreads = true,
        ),
      );

      await tester.tap(find.byKey(const ValueKey<String>('kb-section-views')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey<String>('kb-view-item-adr-board')));
      await tester.pumpAndSettle();

      await tester.tap(
        find.byKey(const ValueKey<String>('kb-view-row-title-engineering/架构决策.md')),
      );
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const ValueKey<String>('kb-editor-more-menu')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey<String>('kb-menu-send-to-thread')));
      await tester.pumpAndSettle();

      expect(switchedToThreads, isTrue);
      expect(
        h.container.read(kbProvider).stagedThreadMentions.map((m) => m.token),
        contains('@note:engineering/架构决策.md'),
      );
    });
  });
}
