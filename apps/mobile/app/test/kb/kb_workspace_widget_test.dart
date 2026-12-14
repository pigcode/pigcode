import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/app_shell.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/core/image_attachment_picker.dart';
import 'package:pigcode_mobile/features/kb/kb_editor_view.dart';
import 'package:pigcode_mobile/features/kb/kb_workspace_page.dart';
import 'package:pigcode_mobile/features/kb_poc/block_renderers.dart';
import 'package:pigcode_mobile/features/kb_poc/document_model.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/fake_rpc_transport.dart';
import '../helpers/test_fixtures.dart';
import 'kb_fake_host.dart';

void main() {
  test('Markdown 相对路径只在当前知识库内解析', () {
    expect(
      kbMarkdownDestination('工作/记录/今日.md', '../资料/Hello%20World.md'),
      '工作/资料/Hello World.md',
    );
    expect(kbMarkdownDestination('工作/记录/今日.md', '/指南'), '指南.md');
    expect(kbMarkdownDestination('工作/记录/今日.md', '../../../文档.md'), isNull);
    expect(
      kbMarkdownDestination('工作/记录/今日.md', '%2e%2e/%2e%2e/../文档.md'),
      isNull,
    );
    expect(kbMarkdownDestination('今日.md', '未提供附件.pdf'), isNull);
    expect(kbMarkdownDestination('今日.md', '%AB%zz'), isNull);
  });

  test('knowledge links select exact headings and explicit paragraph ids', () {
    final doc = DocumentBuffer.fromMarkdown(
      '# 保存设置\n\n## 保存\n\n段落 ^item\n\n### 新 标题',
    );
    String? locate(String anchor) {
      final index = kbAnchorBlockIndex(doc.blocks, anchor);
      return index == null ? null : doc.blocks[index].source;
    }

    expect(locate('#保存'), '## 保存');
    expect(locate('#^item'), '段落 ^item');
    expect(locate('新-标题'), '### 新 标题');
    expect(locate('#缺失'), isNull);
  });

  group('Mobile Knowledge Base Workspace Widget Flows', () {
    Future<
      ({
        ProviderContainer container,
        FakeKbHostServer server,
        FakeRpcTransport Function() latestTransport,
        String hostId,
      })
    >
    createWidgetHarness({
      InMemorySecureStore? credentials,
      InMemoryKbLocalStore? persistent,
    }) async {
      final store = credentials ?? InMemorySecureStore();
      final localStore = persistent ?? InMemoryKbLocalStore();
      final hostKey = await testHostKeyPair(seedByte: 97);
      final hostId = await hostKey.fingerprintHex();
      final server = FakeKbHostServer(hostId: hostId);
      late FakeRpcTransport currentTransport;

      final factory = FakeHostConnectionDriverFactory(
        driverBuilder: (_) {
          currentTransport = FakeRpcTransport();
          server.attach(currentTransport);
          return FakeHostConnectionDriver(
            transport: currentTransport,
            connectChannel: TransportChannel.lan,
          );
        },
      );

      final picker = FakeImageAttachmentPicker(
        scriptedBatches: <List<PickedImageAttachment>>[
          <PickedImageAttachment>[
            PickedImageAttachment(
              bytes: validTestPngBytes,
              fileName: 'mobile-capture.png',
              mimeType: 'image/png',
            ),
          ],
        ],
      );

      final container = ProviderContainer(
        overrides: <Override>[
          secureStoreProvider.overrideWithValue(store),
          connectionDriverFactoryProvider.overrideWithValue(factory),
          imageAttachmentPickerProvider.overrideWithValue(picker),
          kbLocalStoreProvider.overrideWithValue(localStore),
          kbAutosaveDebounceProvider.overrideWithValue(
            const Duration(milliseconds: 50),
          ),
          clockProvider.overrideWithValue(() => DateTime(2026, 12, 7, 18, 30)),
        ],
      );

      await container
          .read(hostProfilesProvider.notifier)
          .savePairedHost(
            hostId: hostId,
            hostName: '测试开发主机',
            hostPublicKey: hostKey.publicKeyBase64Url,
            relayUrl: 'wss://relay.example.com/ws/v1/connect',
            relayToken: 'tok-kb-widget',
          );
      container.read(kbProvider);
      await container.read(connectionProvider.notifier).connectToHost(hostId);
      await container.read(kbProvider.notifier).refreshKbs();

      return (
        container: container,
        server: server,
        latestTransport: () => currentTransport,
        hostId: hostId,
      );
    }

    testWidgets('手机日历设置和撤销到期日、逾期筛选和可关闭的本库提醒', (tester) async {
      final h = await createWidgetHarness();
      addTearDown(h.container.dispose);
      tester.view.physicalSize = const Size(320, 626);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final source = h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
      const original =
          '- [ ] 复核 ^ref01\n- [ ] 往期任务 📅 2026-12-05\n- [x] 已完成 📅 2026-12-07\n';
      source.rawContent = original;
      await tester.pumpWidget(
        UncontrolledProviderScope(
          container: h.container,
          child: MaterialApp(
            theme: PigcodeTheme.dark(),
            home: const KbWorkspacePage(),
          ),
        ),
      );
      await tester.pumpAndSettle();
      Future<void> tap(String key) async {
        final hit = find.byKey(ValueKey(key));
        expect(hit, findsOneWidget, reason: key);
        await tester.ensureVisible(hit);
        await tester.pumpAndSettle();
        await tester.tap(hit);
        await tester.pumpAndSettle();
      }

      expect(find.byKey(const ValueKey('kb-reminder-overdue')), findsNothing);
      await tap('kb-section-tasks');
      await tap('kb-tasks-reminder');
      await tap('kb-tasks-date-0');
      await tap('kb-date-today');
      expect(source.rawContent, contains('复核 📅 2026-12-07 ^ref01'));
      await tap('kb-tasks-today');
      expect(find.text('复核'), findsOneWidget);
      expect(find.text('已完成'), findsNothing);
      await tap('kb-tasks-undo');
      expect(source.rawContent, original);
      expect(find.text('今天没有到期的待办'), findsOneWidget);
      await tap('kb-tasks-overdue');
      expect(find.text('往期任务'), findsOneWidget);
      await tap('kb-tasks-back');
      await tap('kb-reminder-overdue');
      await tap('kb-tasks-date-0');
      await tap('kb-date-clear');
      expect(source.rawContent, contains('往期任务\n'));
      expect(find.text('没有逾期的待办'), findsOneWidget);
      await tap('kb-tasks-undo');
      await tap('kb-tasks-back');
      await tap('kb-reminder-dismiss');
      expect(find.byKey(const ValueKey('kb-reminder-overdue')), findsNothing);
      expect(tester.takeException(), isNull);
    });

    testWidgets('手机待办搜索、勾选、撤销和定位长文原文', (tester) async {
      final h = await createWidgetHarness();
      addTearDown(h.container.dispose);
      tester.view.physicalSize = const Size(360, 680);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final source = h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
      source.rawContent = '背景信息\n\n' * 60 + '- [ ] 校验发行包\n- [x] 已确认';
      final original = source.rawContent;
      await tester.pumpWidget(
        UncontrolledProviderScope(
          container: h.container,
          child: MaterialApp(
            theme: PigcodeTheme.light(),
            home: const KbWorkspacePage(),
          ),
        ),
      );
      await tester.pumpAndSettle();
      Future<void> tap(String key) async {
        await tester.tap(find.byKey(ValueKey(key)));
        await tester.pumpAndSettle();
      }

      await tap('kb-section-tasks');
      expect(find.text('校验发行包'), findsOneWidget);
      await tap('kb-tasks-done');
      expect(find.text('已确认'), findsOneWidget);
      await tap('kb-tasks-all');
      await tester.enterText(
        find.byKey(const ValueKey('kb-tasks-query')),
        '发行',
      );
      await tester.pump(const Duration(milliseconds: 240));
      await tester.pumpAndSettle();
      expect(find.text('已确认'), findsNothing);
      await tap('kb-tasks-box-0');
      expect(source.rawContent, contains('- [x] 校验发行包'));
      await tap('kb-tasks-undo');
      expect(source.rawContent, original);
      await tap('kb-tasks-source-0');
      expect(h.container.read(kbProvider).activeTab?.relPath, source.relPath);
      expect(find.byKey(const ValueKey('kb-editor-back')), findsOneWidget);
      final scroller = find.descendant(
        of: find.byKey(
          const ValueKey('kb-editor-scroll-kb_arch::engineering/架构决策.md'),
        ),
        matching: find.byType(Scrollable),
      );
      expect(
        tester.state<ScrollableState>(scroller.first).position.pixels,
        greaterThan(500),
      );
      final task = DocumentBuffer.fromMarkdown(
        original,
      ).blocks.firstWhere((b) => b.isTaskItem);
      expect(
        find.byKey(ValueKey('kb-task-checkbox-${task.id}')).hitTestable(),
        findsOneWidget,
      );
      await tap('kb-editor-back');
      expect(find.byKey(const ValueKey('kb-tasks-page')), findsOneWidget);
      expect(
        tester
            .widget<TextField>(find.byKey(const ValueKey('kb-tasks-query')))
            .controller!
            .text,
        '发行',
      );
      expect(find.text('已确认'), findsNothing);
      expect(tester.takeException(), isNull);
    });

    testWidgets('速记输入即加密保存，异常退出后恢复，确认写入后不再出现', (tester) async {
      final store = InMemorySecureStore();
      final local = InMemoryKbLocalStore();
      Future<ProviderContainer> launch() async {
        final h = await createWidgetHarness(
          credentials: store,
          persistent: local,
        );
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: h.container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const KbWorkspacePage(),
            ),
          ),
        );
        await tester.pumpAndSettle();
        return h.container;
      }

      Future<void> stop(ProviderContainer scope) async {
        await tester.pumpWidget(const SizedBox.shrink());
        scope.dispose();
      }

      Future<void> tap(String key) async {
        final hit = find.byKey(ValueKey(key));
        await tester.ensureVisible(hit);
        await tester.tap(hit);
        await tester.pumpAndSettle();
      }

      final first = await launch();
      await tap('kb-browser-add-button');
      await tap('kb-quick-capture-button');
      await tap('kb-capture-task');
      const secret = '仅保存在这台手机 🌻\n复查草稿恢复';
      await tester.enterText(
        find.byKey(const ValueKey('kb-capture-title')),
        '手机重启前',
      );
      await tester.enterText(
        find.byKey(const ValueKey('kb-capture-body')),
        secret,
      );
      await tester.pumpAndSettle();
      expect(find.text('草稿已保存在本机'), findsOneWidget);
      expect(local.jsonEntries.toString(), isNot(contains('仅保存在这台手机')));
      expect(local.jsonEntries.toString(), isNot(contains('手机重启前')));
      await stop(first);
      final second = await launch();
      expect(find.textContaining('仅保存在这台手机'), findsNothing);
      await tap('kb-resume-capture');
      expect(find.text('已恢复本机草稿'), findsOneWidget);
      expect(find.text('手机重启前'), findsOneWidget);
      expect(find.text(secret), findsOneWidget);
      await tap('kb-capture-save');
      expect(find.byKey(const ValueKey('kb-capture-body')), findsNothing);
      expect(find.byKey(const ValueKey('kb-resume-capture')), findsNothing);
      await stop(second);
      final third = await launch();
      expect(find.byKey(const ValueKey('kb-resume-capture')), findsNothing);
      await stop(third);
    });

    testWidgets('侧栏固定常用搜索，重启后重新执行关键词、目录和待办筛选', (tester) async {
      final store = InMemorySecureStore();
      final local = InMemoryKbLocalStore();
      Future<ProviderContainer> launch() async {
        final h = await createWidgetHarness(
          credentials: store,
          persistent: local,
        );
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: h.container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const KbWorkspacePage(),
            ),
          ),
        );
        await tester.pumpAndSettle();
        return h.container;
      }

      Future<void> tap(String key) async {
        final item = find.byKey(ValueKey(key));
        expect(item, findsOneWidget, reason: key);
        await tester.ensureVisible(item);
        await tester.pumpAndSettle();
        await tester.tap(item);
        await tester.pumpAndSettle();
      }

      final first = await launch();
      await tap('kb-browser-search-button');
      await tester.enterText(
        find.byKey(const ValueKey('kb-search-input')),
        '架构',
      );
      await tester.pump(const Duration(milliseconds: 310));
      await tester.pumpAndSettle();
      await tap('kb-search-folder-chip-engineering');
      await tap('kb-search-pin');
      await tap('kb-search-close');
      await tap('kb-section-tasks');
      await tap('kb-tasks-folder');
      await tap('kb-tasks-from-engineering');
      await tester.enterText(
        find.byKey(const ValueKey('kb-tasks-query')),
        '复查',
      );
      await tester.pump(const Duration(milliseconds: 310));
      await tester.pumpAndSettle();
      await tap('kb-tasks-pin');
      await tap('kb-tasks-back');
      await tester.pumpWidget(const SizedBox.shrink());
      first.dispose();
      final second = await launch();
      addTearDown(second.dispose);
      await tap('kb-pinned-1');
      expect(second.read(kbProvider).searchFolderPrefix, 'engineering');
      expect(second.read(kbProvider).searchQueryText, '架构');
      await tap('kb-search-close');
      await tap('kb-pinned-0');
      expect(find.byKey(const ValueKey('kb-tasks-page')), findsOneWidget);
      expect(find.text('复查'), findsOneWidget);
      expect(find.text('来源 · engineering'), findsOneWidget);
      await tap('kb-tasks-back');
      await tap('kb-unpin-0');
      expect(find.byKey(const ValueKey('kb-pinned-1')), findsNothing);
      expect(find.byKey(const ValueKey('kb-pinned-0')), findsOneWidget);
    });

    testWidgets('拼音候选不覆盖已提交的汉字，关闭自动保存需明确确认', (tester) async {
      final h = await createWidgetHarness();
      addTearDown(h.container.dispose);
      await tester.pumpWidget(
        UncontrolledProviderScope(
          container: h.container,
          child: MaterialApp(
            theme: PigcodeTheme.light(),
            home: const KbWorkspacePage(),
          ),
        ),
      );
      await tester.pumpAndSettle();
      Future<void> tap(String key) async {
        await tester.tap(find.byKey(ValueKey(key)));
        await tester.pumpAndSettle();
      }

      await tap('kb-browser-add-button');
      await tap('kb-quick-capture-button');
      await tap('kb-capture-auto-settings');
      expect(find.textContaining('0 份'), findsNothing);
      expect(find.textContaining('只保留到退出应用'), findsOneWidget);
      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();
      await tester.enterText(
        find.byKey(const ValueKey('kb-capture-body')),
        '已确认',
      );
      await tester.pumpAndSettle();
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '已确认fu',
          selection: TextSelection.collapsed(offset: 5),
          composing: TextRange(start: 3, end: 5),
        ),
      );
      await tester.pumpAndSettle();
      final lib = h.container.read(kbProvider).activeKb!;
      final book = h.container.read(kbPersonalProvider);
      expect(book.draft(lib)!.body, '已确认');
      expect(find.text('等待输入法确认'), findsOneWidget);
      expect(find.text('草稿已保存在本机'), findsNothing);
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '已确认复查',
          selection: TextSelection.collapsed(offset: 5),
        ),
      );
      await tester.pumpAndSettle();
      expect(book.draft(lib)!.body, '已确认复查');
      await tap('kb-capture-auto-settings');
      expect(book.autosave, isTrue);
      await tap('kb-capture-toggle-confirm');
      expect(book.autosave, isFalse);
      expect(find.text('仅本次会话'), findsOneWidget);
      await tap('kb-capture-close');
      await tap('kb-resume-capture');
      expect(find.text('已确认复查'), findsOneWidget);
      await tap('kb-capture-auto-settings');
      await tap('kb-capture-toggle-confirm');
      expect(book.autosave, isTrue);
      expect(find.text('草稿已保存在本机'), findsOneWidget);
      await tap('kb-capture-discard');
      await tap('kb-capture-discard-confirm');
      expect(book.draft(lib), isNull);
      expect(find.byKey(const ValueKey('kb-resume-capture')), findsNothing);
    });

    testWidgets('手机窄窗快速记录可收起、恢复并保存多行待办', (tester) async {
      final h = await createWidgetHarness();
      addTearDown(h.container.dispose);
      tester.view.physicalSize = const Size(320, 626);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(
        UncontrolledProviderScope(
          container: h.container,
          child: MaterialApp(
            theme: PigcodeTheme.dark(),
            home: const KbWorkspacePage(),
          ),
        ),
      );
      await tester.pumpAndSettle();
      Future<void> tap(String key) async {
        await tester.tap(find.byKey(ValueKey(key)));
        await tester.pumpAndSettle();
      }

      await tap('kb-browser-add-button');
      await tap('kb-quick-capture-button');
      await tap('kb-capture-task');
      tester.view.viewInsets = const FakeViewPadding(bottom: 254);
      await tester.pumpAndSettle();
      expect(find.textContaining('归档/收件箱'), findsOneWidget);
      const body = '完成手机端复查\n- [x] 对照发行清单';
      await tester.enterText(
        find.byKey(const ValueKey('kb-capture-body')),
        body,
      );
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      await tap('kb-capture-close');
      tester.view.resetViewInsets();
      await tester.pumpAndSettle();
      await tap('kb-section-tasks');
      await tap('kb-tasks-new');
      expect(
        tester
            .widget<TextField>(find.byKey(const ValueKey('kb-capture-body')))
            .controller!
            .text,
        body,
      );
      await tap('kb-capture-save');
      expect(
        h.server.notesByKb['kb_arch']!['归档/收件箱/完成手机端复查.md']?.rawContent,
        '- [ ] 完成手机端复查\n- [x] 对照发行清单',
      );
      expect(find.text('完成手机端复查'), findsOneWidget);
      expect(find.byKey(const ValueKey('kb-tasks-page')), findsOneWidget);
    });

    testWidgets('上传中切换笔记不向新的编辑器插入原图', (tester) async {
      final h = await createWidgetHarness();
      addTearDown(h.container.dispose);
      final notifier = h.container.read(kbProvider.notifier);
      final other = (await notifier.openNote('engineering/存储设计.md'))!;
      await notifier.openNote('engineering/架构决策.md');
      await tester.pumpWidget(
        UncontrolledProviderScope(
          container: h.container,
          child: MaterialApp(
            theme: PigcodeTheme.light(),
            home: const KbNoteEditorPage(),
          ),
        ),
      );
      await tester.pumpAndSettle();
      RpcRequest? held;
      h.latestTransport().onRequest = (req, transport) {
        if (req.method == RpcMethods.kbAssetUploadChunk) {
          held = req;
        } else {
          h.server.handleRequest(req, transport);
        }
      };
      await tester.tap(find.byKey(const ValueKey('kb-editor-more-menu')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey('kb-menu-insert-image')));
      await tester.pumpAndSettle();
      expect(held, isNotNull);
      notifier.activateTab(other.key);
      await tester.pumpAndSettle();
      h.server.handleRequest(held!, h.latestTransport());
      await tester.pumpAndSettle();
      final now = h.container.read(kbProvider).activeTab!;
      expect(now.key, other.key);
      expect(now.workingRawContent, other.workingRawContent);
      expect(now.isDirty, isFalse);
      expect(h.server.invokedMethods, isNot(contains(RpcMethods.kbNoteUpdate)));
    });

    testWidgets('旧版未绑定主机的草稿可以在本机取回，不能默认为当前主机提交', (tester) async {
      final h = await createWidgetHarness();
      addTearDown(h.container.dispose);
      final notifier = h.container.read(kbProvider.notifier);
      await notifier.offlineCache
          .forHost(null)
          .enqueueDraft(
            const KbPendingDraft(
              kbId: 'kb_arch',
              relPath: 'engineering/架构决策.md',
              baseRevision: 1,
              rawContent: '来自另一台设备的旧稿',
              queuedAtIso: '2026-12-14',
            ),
          );
      await notifier.flushPendingDrafts();
      expect(h.server.invokedMethods, isNot(contains(RpcMethods.kbNoteUpdate)));
      expect(notifier.offlineCache.pendingDrafts, isEmpty);
      await tester.pumpWidget(
        UncontrolledProviderScope(
          container: h.container,
          child: MaterialApp(
            theme: PigcodeTheme.light(),
            home: const KbWorkspacePage(),
          ),
        ),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey('kb-local-drafts')));
      await tester.pumpAndSettle();
      expect(find.text('来自另一台设备的旧稿'), findsOneWidget);
      expect(h.server.invokedMethods, isNot(contains(RpcMethods.kbNoteUpdate)));
    });

    testWidgets('切换文档后相同正文不能继承另一篇的撤销历史', (tester) async {
      final h = await createWidgetHarness();
      addTearDown(h.container.dispose);
      final notifier = h.container.read(kbProvider.notifier);
      final next = (await notifier.createNote(relPath: '乙.md', body: '相同正文'))!;
      final first = (await notifier.createNote(relPath: '甲.md', body: '旧内容'))!;
      await tester.pumpWidget(
        UncontrolledProviderScope(
          container: h.container,
          child: MaterialApp(
            theme: PigcodeTheme.light(),
            home: const KbNoteEditorPage(),
          ),
        ),
      );
      await tester.pumpAndSettle();
      KbBlockItemWidget activeBlock() => tester.widget<KbBlockItemWidget>(
        find.byType(KbBlockItemWidget).first,
      );
      final ctrl = activeBlock().controller;
      ctrl.selectAll();
      ctrl.replaceSelection('相同正文');
      await tester.pump();
      expect(ctrl.canUndo, isTrue);
      expect(h.container.read(kbProvider).activeTab!.key, first.key);
      notifier.activateTab(next.key);
      await tester.pumpAndSettle();
      expect(h.container.read(kbProvider).activeTab!.key, next.key);
      expect(activeBlock().controller.undo(), isFalse);
      expect(h.container.read(kbProvider).activeTab!.workingRawContent, '相同正文');
      expect(h.server.notesByKb['kb_arch']!['乙.md']!.rawContent, '相同正文');
      notifier.activateTab(first.key);
      await tester.pumpAndSettle();
      expect(activeBlock().controller.undo(), isTrue);
      await tester.pumpAndSettle();
      expect(h.container.read(kbProvider).activeTab!.workingRawContent, '旧内容');
      expect(h.server.notesByKb['kb_arch']!['乙.md']!.rawContent, '相同正文');
    });

    testWidgets('切换文档时未提交的标题只能改动原来的笔记', (tester) async {
      final h = await createWidgetHarness();
      addTearDown(h.container.dispose);
      final notifier = h.container.read(kbProvider.notifier);
      final next = (await notifier.createNote(relPath: '乙.md', body: '乙正文'))!;
      await notifier.createNote(relPath: '甲.md', body: '甲正文');
      await tester.pumpWidget(
        UncontrolledProviderScope(
          container: h.container,
          child: MaterialApp(
            theme: PigcodeTheme.light(),
            home: const KbNoteEditorPage(),
          ),
        ),
      );
      await tester.pumpAndSettle();
      final field = find.byKey(const ValueKey('kb-inline-title'));
      await tester.enterText(field, '甲改名');
      await tester.pump();
      notifier.activateTab(next.key);
      await tester.pumpAndSettle();
      expect(tester.widget<TextField>(field).controller!.text, '乙');
      FocusManager.instance.primaryFocus?.unfocus();
      await tester.pumpAndSettle();
      final files = h.server.notesByKb['kb_arch']!;
      expect(files['乙.md']?.rawContent, '乙正文');
      expect(files['甲改名.md']?.rawContent, '甲正文');
      expect(h.container.read(kbProvider).activeTabKey, next.key);
    });

    testWidgets('正常输入只更新活动段落，切换模式或扩大选区时重绘相关段落', (tester) async {
      final h = await createWidgetHarness();
      addTearDown(h.container.dispose);
      final notifier = h.container.read(kbProvider.notifier);
      await notifier.createNote(relPath: '逐段.md', body: '首行\n\n**第二段**');
      await tester.pumpWidget(
        UncontrolledProviderScope(
          container: h.container,
          child: MaterialApp(
            theme: PigcodeTheme.light(),
            home: const KbNoteEditorPage(),
          ),
        ),
      );
      await tester.pumpAndSettle();
      final ctrl = tester
          .widget<KbBlockItemWidget>(find.byType(KbBlockItemWidget).first)
          .controller;
      final last = ctrl.document.blocks.last;
      Widget renderedLast() =>
          tester.widget(find.byKey(ValueKey('kb-block-${last.id}')));
      ctrl.setCaret(ctrl.document.blocks.first.id, 0);
      await tester.pump();
      final initial = renderedLast();
      ctrl.replaceSelection('甲');
      await tester.pump();
      expect(identical(renderedLast(), initial), isTrue);
      ctrl.setMode(ViewMode.source);
      await tester.pump();
      final source = renderedLast();
      expect(identical(source, initial), isFalse);
      ctrl.selectAll();
      await tester.pump();
      expect(identical(renderedLast(), source), isFalse);
      expect(ctrl.copySelectedMarkdown(), '甲首行\n\n**第二段**');
      await tester.pumpAndSettle();
    });

    testWidgets('手机链接按笔记相对路径、标签和网页类型分流', (tester) async {
      final h = await createWidgetHarness();
      addTearDown(h.container.dispose);
      final notifier = h.container.read(kbProvider.notifier);
      await notifier.createNote(relPath: '目标.md', body: '根目录同名内容');
      await notifier.createNote(relPath: '资料/目标.md', body: '正确目标');
      final source = (await notifier.createNote(
        relPath: '资料/归档/来源.md',
        body:
            '查看 [上一级](../目标.md) 和 #storage 以及 [手册](https://example.org/docs)。',
      ))!;
      await tester.pumpWidget(
        UncontrolledProviderScope(
          container: h.container,
          child: MaterialApp(
            theme: PigcodeTheme.light(),
            home: const KbNoteEditorPage(),
          ),
        ),
      );
      await tester.pumpAndSettle();
      Future<void> tapLink(String target) async {
        final item = tester.widget<KbBlockItemWidget>(
          find.byType(KbBlockItemWidget).first,
        );
        final link = item.controller
            .projectionForBlock(item.block)
            .links
            .firstWhere((it) => it.target == target);
        item.onTapPosition(
          item.block,
          DocPos(blockId: item.block.id, utf16Offset: link.range.start),
          link,
        );
        await tester.pumpAndSettle();
        final jump = find.byKey(const ValueKey('kb-link-action-jump'));
        if (jump.evaluate().isNotEmpty) {
          await tester.tap(jump);
          await tester.pumpAndSettle();
        }
      }

      await tapLink('../目标.md');
      expect(h.container.read(kbProvider).activeTab?.relPath, '资料/目标.md');
      notifier.activateTab(source.key);
      await tester.pumpAndSettle();
      final reads = h.server.invokedMethods
          .where((m) => m == RpcMethods.kbNoteRead)
          .length;
      await tapLink('storage');
      expect(
        find.byKey(const ValueKey('kb-search-hit-engineering/架构决策.md')),
        findsOneWidget,
      );
      expect(h.container.read(kbProvider).searchTagFilter, 'storage');
      await tester.tap(find.byKey(const ValueKey('kb-search-close')));
      await tester.pumpAndSettle();
      await tapLink('https://example.org/docs');
      expect(find.text('用浏览器打开'), findsOneWidget);
      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();
      expect(
        h.server.invokedMethods.where((m) => m == RpcMethods.kbNoteRead).length,
        reads,
      );
      expect(h.container.read(kbProvider).activeTabKey, source.key);
    });

    testWidgets(
      'empty library has one pairing action without a redundant offline strip',
      (tester) async {
        final container = ProviderContainer(
          overrides: [
            secureStoreProvider.overrideWithValue(InMemorySecureStore()),
            kbLocalStoreProvider.overrideWithValue(InMemoryKbLocalStore()),
          ],
        );
        addTearDown(container.dispose);
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const AppShell(
                autoBootstrap: false,
                initialTab: AppShell.kbTab,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(find.text('前往配对主机'), findsOneWidget);
        expect(find.byKey(const ValueKey('kb-offline-banner')), findsNothing);
        await tester.tap(find.text('前往配对主机'));
        await tester.pumpAndSettle();
        expect(
          tester.widget<IndexedStack>(find.byType(IndexedStack).first).index,
          AppShell.hostsTab,
        );
      },
    );

    testWidgets(
      'AppShell shows 「知识库」 tab by default, hides it when enableKb=false, and launches directly when launchKbDirectly=true',
      (tester) async {
        final h = await createWidgetHarness();
        addTearDown(h.container.dispose);

        // 1. Default AppShell exposes the 4-tab layout (会话 / 助手 / 知识库 / 主机).
        expect(h.container.read(kbFeatureEnabledProvider), isTrue);
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: h.container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const AppShell(autoBootstrap: false),
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('nav-threads-tab')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('nav-bots-tab')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('nav-kb-tab')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('nav-hosts-tab')),
          findsOneWidget,
        );

        await tester.tap(find.byKey(const ValueKey<String>('nav-kb-tab')));
        await tester.pumpAndSettle();
        expect(find.byType(KbWorkspacePage), findsOneWidget);
        expect(find.text('工程架构知识库'), findsOneWidget);

        // 2. Explicit enableKb=false override hides the 「知识库」 tab cleanly.
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: h.container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const AppShell(autoBootstrap: false, enableKb: false),
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(find.byType(KbWorkspacePage), findsNothing);
        expect(
          tester.widget<IndexedStack>(find.byType(IndexedStack).first).index,
          AppShell.threadsTab,
        );
        expect(find.byKey(const ValueKey<String>('nav-kb-tab')), findsNothing);
        expect(
          find.byKey(const ValueKey<String>('nav-threads-tab')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('nav-hosts-tab')),
          findsOneWidget,
        );

        // 3. launchKbDirectly=true opens straight into the Knowledge Base workspace.
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: h.container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const AppShell(
                autoBootstrap: false,
                launchKbDirectly: true,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(find.text('工程架构知识库'), findsOneWidget);
      },
    );

    testWidgets(
      'full KB browser, multi-tab Live Preview editor, Frontmatter diagnostics fix, Conflict Sheet, and Inspector (Backlinks/Outlinks/Outline/History Diff & Restore)',
      (tester) async {
        tester.view.physicalSize = const Size(412, 915);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final h = await createWidgetHarness();
        addTearDown(h.container.dispose);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: h.container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const KbWorkspacePage(),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Pure Obsidian browser: ONLY 1 top row (KB name + search + add),
        // ZERO second horizontal tab bar, ZERO `.md` subtitles, ZERO per-row
        // menu/add icons, and collapsible Bookmarks/Tags/Trash below tree!
        expect(find.text('工程架构知识库'), findsOneWidget);
        expect(find.text('审批写入'), findsNothing);
        expect(find.text('文件'), findsNothing);
        expect(find.text('书签'), findsOneWidget);
        expect(find.text('标签'), findsOneWidget);
        expect(find.text('回收站'), findsOneWidget);
        expect(find.textContaining('文件 ('), findsNothing);
        expect(find.text('engineering/架构决策.md'), findsNothing);
        expect(find.byIcon(Icons.more_horiz_rounded), findsNothing);
        expect(
          find.byKey(const ValueKey<String>('kb-offline-banner')),
          findsNothing,
        );
        expect(find.textContaining('/Users/secret'), findsNothing);

        // Policy badge & connection status live inside the KB Switcher sheet!
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-switcher-button')),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('kb-policy-badge')),
          findsOneWidget,
        );
        expect(find.text('审批写入'), findsOneWidget);
        expect(find.textContaining('/Users/secret'), findsNothing);
        // Close switcher sheet.
        await tester.tapAt(const Offset(20, 20));
        await tester.pumpAndSettle();

        // Single-line File Tree renders folders and filename stems cleanly.
        expect(find.text('engineering'), findsOneWidget);
        expect(find.text('架构决策'), findsOneWidget);
        expect(find.text('存储设计'), findsOneWidget);

        // Open `engineering/架构决策.md` -> pushes dedicated full-screen immersive editor!
        await tester.tap(
          find.byKey(
            const ValueKey<String>('kb-tree-note-engineering/架构决策.md'),
          ),
        );
        await tester.pumpAndSettle();

        // Obsidian immersive full-screen editor assertions:
        // - Single 44pt top bar with EMPTY center nav title at scroll top (opacity == 0)
        // - Editable Inline Title (`kb-inline-title`) at very top of paper
        // - Quiet collapsed properties disclosure BELOW Inline Title
        // - ZERO KB switcher header, ZERO 3-mode bar, ZERO sparkle icon, ZERO grey props strip!
        expect(
          find.byKey(const ValueKey<String>('kb-note-editor-page')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('kb-editor-back')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('kb-editor-mode-toggle')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('kb-editor-more-menu')),
          findsOneWidget,
        );
        final navOpacityAtTop = tester.widget<AnimatedOpacity>(
          find.byKey(const ValueKey<String>('kb-editor-nav-title-opacity')),
        );
        expect(navOpacityAtTop.opacity, equals(0.0));
        expect(
          find.byKey(const ValueKey<String>('kb-inline-title')),
          findsOneWidget,
        );
        // Scrolling past 44pt smoothly fades the top nav title into view (iOS large-title pattern).
        final scrollView = tester.widget<CustomScrollView>(
          find.byKey(
            const ValueKey<String>(
              'kb-editor-scroll-kb_arch::engineering/架构决策.md',
            ),
          ),
        );
        if ((scrollView.controller?.position.maxScrollExtent ?? 0) > 60) {
          scrollView.controller!.jumpTo(64);
          await tester.pumpAndSettle();
          final navOpacityScrolled = tester.widget<AnimatedOpacity>(
            find.byKey(const ValueKey<String>('kb-editor-nav-title-opacity')),
          );
          expect(navOpacityScrolled.opacity, equals(1.0));
          scrollView.controller!.jumpTo(0);
          await tester.pumpAndSettle();
        }
        expect(
          find.byKey(const ValueKey<String>('kb-inline-props-trigger')),
          findsOneWidget,
        );
        // Properties disclosure MUST sit BELOW the Inline Title!
        final titleRect = tester.getRect(
          find.byKey(const ValueKey<String>('kb-inline-title')),
        );
        final propsRect = tester.getRect(
          find.byKey(const ValueKey<String>('kb-inline-props-trigger')),
        );
        expect(propsRect.top, greaterThanOrEqualTo(titleRect.bottom - 2));
        expect(
          find.byKey(const ValueKey<String>('kb-switcher-button')),
          findsNothing,
        );
        expect(
          find.byKey(const ValueKey<String>('kb-editor-mode-switcher')),
          findsNothing,
        );
        expect(find.byIcon(Icons.auto_awesome_outlined), findsNothing);
        expect(
          find.byKey(const ValueKey<String>('kb-frontmatter-editor')),
          findsNothing,
        );
        expect(
          find.byKey(const ValueKey<String>('kb-keyboard-accessory-bar')),
          findsNothing,
        );

        // Tap quiet inline properties trigger BELOW Inline Title -> fix diagnostic with schema enum!
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-inline-props-trigger')),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('kb-frontmatter-diag-badge')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('kb-diag-fix-status')),
          findsOneWidget,
        );
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-diag-fix-status')),
        );
        await tester.pumpAndSettle();
        // Diagnostic cleared with concrete schema enum value (NEVER host prose)!
        expect(
          find.byKey(const ValueKey<String>('kb-frontmatter-diag-badge')),
          findsNothing,
        );
        expect(
          h
              .server
              .notesByKb['kb_arch']!['engineering/架构决策.md']!
              .properties['status'],
          equals('accepted'),
        );
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-frontmatter-sheet-close')),
        );
        await tester.pumpAndSettle();

        // Toggle Reading <-> LivePreview via single top-bar icon, and Source via `⋯` menu.
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-editor-mode-toggle')),
        );
        await tester.pumpAndSettle();
        expect(find.byIcon(Icons.edit_outlined), findsOneWidget);
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-editor-mode-toggle')),
        );
        await tester.pumpAndSettle();
        expect(find.byIcon(Icons.menu_book_outlined), findsOneWidget);

        await tester.tap(
          find.byKey(const ValueKey<String>('kb-editor-more-menu')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-menu-source-mode')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-editor-more-menu')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-menu-source-mode')),
        );
        await tester.pumpAndSettle();

        // Open Context Inspector via `⋯` -> `反链与大纲`: verify Outlinks, Outline reorder, History Diff + Restore!
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-editor-more-menu')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-menu-inspector')),
        );
        await tester.pumpAndSettle();

        // Outlinks tab.
        await tester.tap(find.textContaining('出链('));
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('kb-outlink-engineering/存储设计')),
          findsOneWidget,
        );

        // Outline tab + reorder section.
        await tester.tap(find.textContaining('大纲('));
        await tester.pumpAndSettle();
        expect(find.text('存储选型'), findsOneWidget);
        expect(find.text('客户端边界'), findsOneWidget);
        await tester.tap(find.byKey(const ValueKey<String>('kb-outline-up-2')));
        await tester.pumpAndSettle();

        // History tab -> load Unified Diff -> 1-click Restore.
        await tester.tap(find.textContaining('历史('));
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-history-diff-btn-snap_init_1')),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('kb-unified-diff-viewer')),
          findsOneWidget,
        );
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-history-restore-snap_init_1')),
        );
        await tester.pumpAndSettle();

        // Trigger a live CONFLICT and verify Conflict Resolution Sheet appears!
        final hostRecord =
            h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
        hostRecord.revision += 5;
        hostRecord.rawContent = '# 架构决策\n\n远端并发修改内容';
        final tabKey = h.container.read(kbProvider).activeTabKey!;
        h.container
            .read(kbProvider.notifier)
            .editTabContent(tabKey, '# 架构决策\n\n手机端冲突编辑');
        await h.container.read(kbProvider.notifier).saveTabNow(tabKey);
        await tester.pumpAndSettle();

        expect(find.text('检测到版本冲突'), findsOneWidget);
        expect(
          find.byKey(const ValueKey<String>('kb-conflict-keep-local')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('kb-conflict-use-remote')),
          findsOneWidget,
        );
        expect(
          find.byKey(const ValueKey<String>('kb-conflict-save-copy')),
          findsOneWidget,
        );

        await tester.tap(
          find.byKey(const ValueKey<String>('kb-conflict-use-remote')),
        );
        await tester.pumpAndSettle();
        expect(find.text('检测到版本冲突'), findsNothing);

        // Return to Browser, open Chunked Image Embed note, verify multi-tab switcher `[2]`!
        await tester.tap(find.byKey(const ValueKey<String>('kb-editor-back')));
        await tester.pumpAndSettle();

        // Open `engineering/存储设计.md` containing `![[assets/arch-diagram.png]]`.
        await tester.tap(
          find.byKey(
            const ValueKey<String>('kb-tree-note-engineering/存储设计.md'),
          ),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(
            const ValueKey<String>('kb-chunked-image-assets/arch-diagram.png'),
          ),
          findsOneWidget,
        );
        // Quiet `[2]` open-tab counter opens tab switcher sheet.
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-editor-tabs-button')),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(
            const ValueKey<String>('kb-editor-tab-engineering/架构决策.md'),
          ),
          findsOneWidget,
        );
        await tester.tap(
          find.byKey(
            const ValueKey<String>('kb-editor-tab-engineering/架构决策.md'),
          ),
        );
        await tester.pumpAndSettle();

        // Return to Browser -> inline search via `🔍` + tag chip -> switch KB to `kb_docs`.
        await tester.tap(find.byKey(const ValueKey<String>('kb-editor-back')));
        await tester.pumpAndSettle();

        await tester.tap(
          find.byKey(const ValueKey<String>('kb-browser-search-button')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-search-tag-chip-storage')),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(
            const ValueKey<String>('kb-search-hit-engineering/存储设计.md'),
          ),
          findsOneWidget,
        );
        await tester.tap(find.byKey(const ValueKey<String>('kb-search-close')));
        await tester.pumpAndSettle();

        await tester.tap(
          find.byKey(const ValueKey<String>('kb-switcher-button')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-switch-item-kb_docs')),
        );
        await tester.pumpAndSettle();
        expect(find.text('产品规格库'), findsOneWidget);
        expect(find.textContaining('/Users/secret'), findsNothing);

        // Verify ZERO desktop_only RPC calls throughout entire UI session!
        for (final method in h.server.invokedMethods) {
          expect(DesktopOnlyRpcMethods.all, isNot(contains(method)));
        }
      },
    );

    testWidgets(
      'immersive editor hides AppShell bottom nav bar, shows keyboard-only accessory bar while editing, and supports Daily Note, New Note, Trash restore, Bookmarks, Tags, and chunked image upload',
      (tester) async {
        tester.view.physicalSize = const Size(412, 915);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final h = await createWidgetHarness();
        addTearDown(h.container.dispose);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: h.container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const AppShell(
                autoBootstrap: false,
                enableKb: true,
                launchKbDirectly: true,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('nav-kb-tab')),
          findsOneWidget,
        );

        // 1. Open `+` sheet -> Quick Daily Note pushes full-screen editor hiding bottom nav bar!
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-browser-add-button')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-quick-daily-button')),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('kb-note-editor-page')),
          findsOneWidget,
        );
        expect(
          h.container.read(kbProvider).activeTab?.relPath,
          equals('daily/2026-12-07.md'),
        );
        // Bottom 3-tab AppShell navigation bar is hidden behind full-screen editor!
        expect(find.byKey(const ValueKey<String>('nav-kb-tab')), findsNothing);
        expect(
          find.byKey(const ValueKey<String>('kb-keyboard-accessory-bar')),
          findsNothing,
        );

        // 2. Tap editor body to focus -> keyboard-only 40pt accessory bar appears!
        await tester.tap(
          find.byKey(
            const ValueKey<String>(
              'kb-editor-scroll-kb_arch::daily/2026-12-07.md',
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('kb-keyboard-accessory-bar')),
          findsOneWidget,
        );
        // Upload image via keyboard accessory bar -> inserts ![[assets/mobile-capture.png]]!
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-kbbar-insert-image')),
        );
        await tester.pumpAndSettle();
        expect(h.server.uploadChunks, isNotEmpty);
        expect(
          h.container.read(kbProvider).activeTab!.workingRawContent,
          contains('![[assets/mobile-capture.png]]'),
        );
        // Tap `完成` -> hides keyboard accessory bar!
        await tester.tap(find.byKey(const ValueKey<String>('kb-kbbar-done')));
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('kb-keyboard-accessory-bar')),
          findsNothing,
        );

        // 3. Return to browser (bottom nav bar returns) -> `+` -> `新建笔记` immediately
        //    creates blank `未命名.md` (ZERO blocking modal, ZERO properties chrome, Inline Title focused)!
        await tester.tap(find.byKey(const ValueKey<String>('kb-editor-back')));
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('nav-kb-tab')),
          findsOneWidget,
        );

        await tester.tap(
          find.byKey(const ValueKey<String>('kb-browser-add-button')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-quick-new-note-button')),
        );
        await tester.pumpAndSettle();
        expect(
          h.container.read(kbProvider).activeTab?.relPath,
          equals('未命名.md'),
        );
        // Plain blank note MUST render ZERO properties chrome (0pt blank paper)!
        expect(
          find.byKey(const ValueKey<String>('kb-inline-props-trigger')),
          findsNothing,
        );

        // Edit Inline Title directly & press Enter -> commits kb.note.rename (`移动记录.md`)
        // AND focuses Live Preview body (showing 40pt keyboard accessory bar)!
        await tester.enterText(
          find.byKey(const ValueKey<String>('kb-inline-title')),
          '移动记录',
        );
        await tester.testTextInput.receiveAction(TextInputAction.done);
        await tester.pumpAndSettle();
        expect(
          h.container.read(kbProvider).activeTab?.relPath,
          equals('移动记录.md'),
        );
        expect(
          find.byKey(const ValueKey<String>('kb-keyboard-accessory-bar')),
          findsOneWidget,
        );
        await tester.tap(find.byKey(const ValueKey<String>('kb-kbbar-done')));
        await tester.pumpAndSettle();

        // 4. Back to browser -> long-press `移动记录.md` -> native action sheet -> delete -> expand Trash -> restore!
        await tester.tap(find.byKey(const ValueKey<String>('kb-editor-back')));
        await tester.pumpAndSettle();
        await tester.longPress(
          find.byKey(const ValueKey<String>('kb-tree-note-移动记录.md')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-note-action-delete-移动记录.md')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-delete-confirm')),
        );
        await tester.pumpAndSettle();

        // Expand collapsed-by-default Trash section below the file tree.
        await tester.ensureVisible(
          find.byKey(const ValueKey<String>('kb-section-trash')),
        );
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-section-trash')),
        );
        await tester.pumpAndSettle();
        expect(find.text('恢复'), findsOneWidget);
        await tester.tap(find.text('恢复'));
        await tester.pumpAndSettle();
        expect(find.text('回收站为空'), findsOneWidget);

        // 5. Collapsible Bookmarks and Tags sections expand cleanly below the tree.
        await tester.ensureVisible(
          find.byKey(const ValueKey<String>('kb-section-bookmarks')),
        );
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-section-bookmarks')),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('kb-bookmark-engineering/架构决策.md')),
          findsOneWidget,
        );
        await tester.ensureVisible(
          find.byKey(const ValueKey<String>('kb-section-tags')),
        );
        await tester.tap(find.byKey(const ValueKey<String>('kb-section-tags')));
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('kb-tag-item-storage')),
          findsOneWidget,
        );
      },
    );

    testWidgets(
      'search loads the next page without duplicates and clears the cursor on cancel',
      (tester) async {
        final h = await createWidgetHarness();
        addTearDown(h.container.dispose);
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: h.container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const KbWorkspacePage(),
            ),
          ),
        );
        await tester.pumpAndSettle();
        final notes = h.server.notesByKb['kb_arch']!.values
            .map(
              (n) =>
                  KbSearchHit(kbId: 'kb_arch', note: n.toSummary(), score: 1),
            )
            .toList();
        final cursors = <String?>[];
        h.latestTransport().onRequest = (req, t) {
          if (req.method != RpcMethods.kbSearch) {
            h.server.handleRequest(req, t);
            return;
          }
          final query = KbSearchParams.fromJson(
            req.params! as Map<String, Object?>,
          ).query;
          cursors.add(query.cursor);
          t.respondSuccess(
            req.id,
            KbSearchResult(
              hits: query.cursor == null ? [notes.first] : notes,
              nextCursor: query.cursor == null ? 'off:1' : null,
              totalCount: 2,
            ).toJson(),
          );
        };
        await tester.tap(
          find.byKey(const ValueKey('kb-browser-search-button')),
        );
        await tester.pumpAndSettle();
        final more = find.byKey(const ValueKey('kb-search-more'));
        expect(more, findsOneWidget);
        await tester.tap(more);
        await tester.pumpAndSettle();
        final state = h.container.read(kbProvider);
        expect(cursors, [null, 'off:1']);
        expect(state.searchHits, hasLength(2));
        expect(state.nextSearchCursor, isNull);
        expect(more, findsNothing);
        for (final hit in notes) {
          expect(
            find.byKey(ValueKey('kb-search-hit-${hit.note.relPath}')),
            findsOneWidget,
          );
        }
        await tester.tap(find.byKey(const ValueKey('kb-search-close')));
        await tester.pumpAndSettle();
        expect(h.container.read(kbProvider).searchHits, isEmpty);
      },
    );

    testWidgets(
      'save failure retains input and the retry button saves the same tab',
      (tester) async {
        final h = await createWidgetHarness();
        addTearDown(h.container.dispose);
        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: h.container,
            child: MaterialApp(
              theme: PigcodeTheme.dark(),
              home: const KbWorkspacePage(),
            ),
          ),
        );
        await tester.pumpAndSettle();
        const path = 'engineering/架构决策.md';
        await tester.tap(find.byKey(const ValueKey('kb-tree-note-$path')));
        await tester.pumpAndSettle();
        final key = h.container.read(kbProvider).activeTab!.key;
        final notifier = h.container.read(kbProvider.notifier);
        h.latestTransport().onRequest = (req, transport) {
          if (req.method == RpcMethods.kbNoteUpdate) {
            transport.respondFailure(
              req.id,
              code: ErrorCode.internalError,
              message: '暂时无法保存',
            );
          } else {
            h.server.handleRequest(req, transport);
          }
        };
        notifier.editTabContent(key, '请保留这段文字');
        expect(await notifier.saveTabNow(key), isFalse);
        await tester.pumpAndSettle();
        expect(h.container.read(kbProvider).activeTab!.isDirty, isTrue);
        final retry = find.byKey(const ValueKey('kb-save-retry'));
        expect(retry, findsOneWidget);
        h.server.attach(h.latestTransport());
        await tester.tap(retry);
        await tester.pumpAndSettle();
        expect(h.server.notesByKb['kb_arch']![path]!.rawContent, '请保留这段文字');
        expect(retry, findsNothing);
      },
    );

    testWidgets(
      'offline banner, pending draft badge, and reconnect conflict-copy banner render cleanly in dark theme',
      (tester) async {
        tester.view.physicalSize = const Size(412, 915);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final h = await createWidgetHarness();
        addTearDown(h.container.dispose);

        // Pre-open note so it enters offline read cache.
        final tab = await h.container
            .read(kbProvider.notifier)
            .openNote('engineering/架构决策.md');
        expect(tab, isNotNull);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: h.container,
            child: MaterialApp(
              theme: PigcodeTheme.dark(),
              home: const KbWorkspacePage(),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Disconnect -> offline banner renders & offline edit enqueues draft.
        await tester.runAsync(
          () => h.container.read(connectionProvider.notifier).disconnect(),
        );
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 50));
        expect(
          find.byKey(const ValueKey<String>('kb-offline-banner')),
          findsOneWidget,
        );

        h.container
            .read(kbProvider.notifier)
            .editTabContent(tab!.key, '# 架构决策\n\n暗色离线草稿内容');
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 50));
        // Deduplicated: ONLY the single 28pt offline strip reports pending drafts (no duplicate pill!).
        expect(
          find.byKey(const ValueKey<String>('kb-offline-banner')),
          findsOneWidget,
        );
        expect(find.textContaining('1 份草稿待联网同步'), findsOneWidget);
        expect(
          find.byKey(const ValueKey<String>('kb-pending-drafts-pill')),
          findsNothing,
        );

        // Simulate concurrent desktop update while offline, then reconnect ->
        // offline draft auto-saves as conflict copy and renders conflict banner.
        final remoteRecord =
            h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
        remoteRecord.rawContent = '# 架构决策\n\n桌面端离线期间更新内容';
        remoteRecord.revision += 1;
        // The fake driver and serialized host selection use the widget test's
        // clock. Keep reconnect in that zone and advance it with pump below.
        await h.container
            .read(connectionProvider.notifier)
            .connectToHost(h.hostId);
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 50));

        // Once back online & flushed, the 28pt offline/sync strip disappears completely!
        expect(
          find.byKey(const ValueKey<String>('kb-offline-banner')),
          findsNothing,
        );
        expect(
          find.byKey(const ValueKey<String>('kb-pending-drafts-strip')),
          findsNothing,
        );

        const expectedCopy = 'engineering/架构决策 (冲突 2026-12-07 18-30).md';
        expect(
          find.byKey(
            const ValueKey<String>('kb-conflict-copy-banner-$expectedCopy'),
          ),
          findsOneWidget,
        );
        expect(find.text('打开副本'), findsOneWidget);
        await tester.tap(
          find.byKey(
            const ValueKey<String>('kb-open-conflict-copy-$expectedCopy'),
          ),
        );
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('kb-note-editor-page')),
          findsOneWidget,
        );
        expect(
          h.container.read(kbProvider).activeTab?.relPath,
          equals(expectedCopy),
        );
      },
    );

    testWidgets(
      'Frontmatter sheet handles unknown soft-schema noteType without crashing, clears noteType via type:null, and keeps prose-only diagnostics hint-only',
      (tester) async {
        tester.view.physicalSize = const Size(412, 915);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final h = await createWidgetHarness();
        addTearDown(h.container.dispose);

        // 1. Seed a note with an unknown soft-schema noteType (`custom_rfc`)
        //    plus a prose-only datetime diagnostic (matching real pigcode-kb output).
        h
            .server
            .notesByKb['kb_arch']!['engineering/未知类型.md'] = FakeKbNoteRecord(
          kbId: 'kb_arch',
          relPath: 'engineering/未知类型.md',
          title: '未知类型笔记',
          noteType: 'custom_rfc',
          properties: const <String, Object?>{
            'title': '未知类型笔记',
            'type': 'custom_rfc',
            'reviewed_at': 'not-a-date',
          },
          diagnostics: const <KbPropertyDiagnostic>[
            KbPropertyDiagnostic(
              fieldKey: 'reviewed_at',
              kind: KbDiagnosticKind.typeMismatch,
              message:
                  "Field 'reviewed_at' expects ISO-8601/RFC3339 datetime string",
              rawValue: 'not-a-date',
              suggestedFix:
                  'Format as ISO-8601 UTC (e.g. 2026-12-07T10:00:00Z)',
            ),
          ],
          rawContent:
              '---\ntitle: 未知类型笔记\ntype: custom_rfc\nreviewed_at: not-a-date\n---\n# 未知类型笔记\n\n软 Schema 兼容测试。',
        );
        await h.container.read(kbProvider.notifier).refreshKbs();

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: h.container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const KbWorkspacePage(),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Open unknown-type note -> open `⋯` -> `文档属性` sheet without DropdownButton assertion crash!
        await tester.tap(
          find.byKey(
            const ValueKey<String>('kb-tree-note-engineering/未知类型.md'),
          ),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-editor-more-menu')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-menu-properties')),
        );
        await tester.pumpAndSettle();

        expect(find.text('custom_rfc（未定义类型）'), findsOneWidget);
        // Prose diagnostic shown as hint-only with manual `编辑` button (no blind 1-tap `修复`).
        expect(find.textContaining('Format as ISO-8601 UTC'), findsOneWidget);
        expect(
          find.byKey(const ValueKey<String>('kb-diag-fix-reviewed_at')),
          findsNothing,
        );
        expect(
          find.byKey(const ValueKey<String>('kb-diag-edit-reviewed_at')),
          findsOneWidget,
        );

        // Select `自由笔记（无类型）` -> sends properties: {"type": null} and clears type on host!
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-prop-type-dropdown')),
        );
        await tester.pumpAndSettle();
        await tester.tap(find.text('自由笔记（无类型）').last);
        await tester.pumpAndSettle();

        expect(
          h.server.notesByKb['kb_arch']!['engineering/未知类型.md']!.noteType,
          isNull,
        );
        final wireProps =
            h.server.lastNoteUpdateParams?['properties']
                as Map<String, Object?>?;
        expect(wireProps?.containsKey('type'), isTrue);
        expect(wireProps?['type'], isNull);
        // Host prose was never written into `reviewed_at`.
        expect(
          h
              .server
              .notesByKb['kb_arch']!['engineering/未知类型.md']!
              .properties['reviewed_at'],
          equals('not-a-date'),
        );
      },
    );

    testWidgets(
      'Slice 7: host kb.changed after Desktop kb.importExternal surfaces imported KB in switcher with redacted rootPath',
      (tester) async {
        final h = await createWidgetHarness();
        addTearDown(h.container.dispose);

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: h.container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const KbWorkspacePage(),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Simulate Desktop finishing `kb.importExternal` and Host emitting `kb.changed`.
        final importedSummary = KbSummary(
          createdAt: '2026-12-08T10:00:00Z',
          defaultAgentPolicy: KbAgentPolicy.approvalWrite,
          description: '从 Obsidian Vault 导入的知识库',
          globalEnabled: true,
          hasMetaLayer: true,
          hostId: h.hostId,
          id: 'kb_imported_obsidian',
          name: '导入的 Obsidian 知识库',
          noteCount: 1,
          rootPath: '/Users/secret/ObsidianVault-DoNotExpose',
          trashRetentionDays: 30,
          updatedAt: '2026-12-08T10:00:00Z',
        );
        h.server.kbs.add(importedSummary);
        h.server.notesByKb['kb_imported_obsidian'] = <String, FakeKbNoteRecord>{
          'imported/迁移指南.md': FakeKbNoteRecord(
            kbId: 'kb_imported_obsidian',
            relPath: 'imported/迁移指南.md',
            title: '迁移指南',
            rawContent: '# 迁移指南\n\n从外部 Vault 导入成功。',
          ),
        };
        h.latestTransport().deliverNotification(
          RpcNotifications.kbChanged,
          KbChangedParams(
            kbId: 'kb_imported_obsidian',
            kind: KbChangeKind.registered,
            kb: importedSummary,
          ).toJson(),
        );
        await tester.pumpAndSettle();

        // Open KB Switcher -> imported KB appears and NEVER leaks host rootPath!
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-switcher-button')),
        );
        await tester.pumpAndSettle();
        expect(find.text('导入的 Obsidian 知识库'), findsOneWidget);
        expect(find.textContaining('/Users/secret'), findsNothing);
        expect(find.textContaining('ObsidianVault-DoNotExpose'), findsNothing);

        // Switch to the imported KB and verify its imported file tree renders.
        await tester.tap(find.text('导入的 Obsidian 知识库'));
        await tester.pumpAndSettle();
        expect(find.text('导入的 Obsidian 知识库'), findsOneWidget);
        expect(find.text('imported'), findsOneWidget);
        expect(find.text('迁移指南'), findsOneWidget);

        // Mobile MUST NEVER invoke `kb.importExternal` or any desktop_only method.
        expect(
          h.server.invokedMethods,
          isNot(contains(DesktopOnlyRpcMethods.kbImportExternal)),
        );
        for (final method in h.server.invokedMethods) {
          expect(DesktopOnlyRpcMethods.all, isNot(contains(method)));
        }
      },
    );

    testWidgets(
      'editor image insert catches picker & RPC failures gracefully without uncaught async exceptions and uses Glossary labels',
      (tester) async {
        final store = InMemorySecureStore();
        final localStore = InMemoryKbLocalStore();
        final hostKey = await testHostKeyPair(seedByte: 109);
        final hostId = await hostKey.fingerprintHex();
        final server = FakeKbHostServer(hostId: hostId);

        final factory = FakeHostConnectionDriverFactory(
          driverBuilder: (_) {
            final transport = FakeRpcTransport();
            server.attach(transport);
            return FakeHostConnectionDriver(
              transport: transport,
              connectChannel: TransportChannel.lan,
            );
          },
        );
        final picker = _ScriptedErrorImagePicker();

        final container = ProviderContainer(
          overrides: <Override>[
            secureStoreProvider.overrideWithValue(store),
            connectionDriverFactoryProvider.overrideWithValue(factory),
            imageAttachmentPickerProvider.overrideWithValue(picker),
            kbLocalStoreProvider.overrideWithValue(localStore),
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
              relayToken: 'tok-upload-err',
            );
        container.read(kbProvider);
        await container.read(connectionProvider.notifier).connectToHost(hostId);
        await container.read(kbProvider.notifier).refreshKbs();

        await tester.pumpWidget(
          UncontrolledProviderScope(
            container: container,
            child: MaterialApp(
              theme: PigcodeTheme.light(),
              home: const KbWorkspacePage(),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Open note -> verify Glossary labels (`笔记属性`, not `文档属性`).
        await tester.tap(
          find.byKey(
            const ValueKey<String>('kb-tree-note-engineering/架构决策.md'),
          ),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-editor-more-menu')),
        );
        await tester.pumpAndSettle();
        expect(find.text('笔记属性'), findsOneWidget);
        expect(find.text('文档属性'), findsNothing);

        // 1. Picker throws exception -> caught gracefully, zero uncaught exception, SnackBar shown.
        picker.throwError = StateError('相册权限被拒绝');
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-menu-insert-image')),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(
          find.descendant(
            of: find.byType(SnackBar),
            matching: find.textContaining('选择图片失败'),
          ),
          findsOneWidget,
        );
        expect(container.read(kbProvider).errorMessage, contains('选择图片失败'));

        // 2. Picker succeeds, host uploadChunk fails -> caught gracefully, SnackBar shown.
        picker.throwError = null;
        server.failAssetUploadMessage = '主机磁盘空间不足';
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-editor-more-menu')),
        );
        await tester.pumpAndSettle();
        await tester.tap(
          find.byKey(const ValueKey<String>('kb-menu-insert-image')),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(
          find.descendant(
            of: find.byType(SnackBar),
            matching: find.textContaining('上传资源失败'),
          ),
          findsOneWidget,
        );
        expect(container.read(kbProvider).errorMessage, contains('主机磁盘空间不足'));
      },
    );
  });
}

final class _ScriptedErrorImagePicker implements ImageAttachmentPicker {
  Object? throwError;

  @override
  Future<List<PickedImageAttachment>> pickImages({
    required ImageAttachmentPickSource source,
    required int maxRemaining,
  }) async {
    if (throwError != null) {
      throw throwError!;
    }
    return <PickedImageAttachment>[
      PickedImageAttachment(
        bytes: validTestPngBytes,
        fileName: 'err-case.png',
        mimeType: 'image/png',
      ),
    ];
  }
}
