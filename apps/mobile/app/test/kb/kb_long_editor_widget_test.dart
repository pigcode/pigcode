import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/kb/kb_browser_pane.dart';
import 'package:pigcode_mobile/features/kb/kb_editor_view.dart';
import 'package:pigcode_mobile/features/kb/kb_workspace_page.dart';
import 'package:pigcode_mobile/features/kb_poc/benchmark_generator.dart';
import 'package:pigcode_mobile/features/kb_poc/block_renderers.dart';
import 'package:pigcode_mobile/features/kb_poc/document_model.dart';
import 'package:pigcode_mobile/state/providers.dart';

import 'kb_widget_harness.dart';

Future<void> _openWorkspace(
  WidgetTester tester,
  ProviderContainer container, {
  bool dark = false,
}) async {
  await tester.pumpWidget(
    UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: dark ? PigcodeTheme.dark() : PigcodeTheme.light(),
        home: const KbWorkspacePage(),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('万行笔记连打时只重建正在编辑的段落，保存与撤销使用最新原文', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final note = h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
    note.rawContent = KbBenchmarkGenerator.generate10kDocument().markdown;
    final original = note.rawContent;
    await _openWorkspace(tester, h.container);
    await tester.tap(
      find.byKey(const ValueKey('kb-tree-note-engineering/架构决策.md')),
    );
    await tester.pumpAndSettle();
    final paragraph = find
        .byWidgetPredicate(
          (w) => w is KbBlockItemWidget && w.block.source.contains('加粗结论'),
        )
        .first;
    final item = tester.widget<KbBlockItemWidget>(paragraph);
    final controller = item.controller;
    final id = item.block.id;
    expect(controller.blockCount, greaterThan(9000));
    await tester.tap(paragraph);
    await tester.pump();
    controller.setCaret(id, item.block.source.length);
    await tester.pump();
    Future<void> add(String input) async {
      final end = controller.document.blockById(id)!.source.length;
      controller.applyImeEdit(
        blockId: id,
        startUtf16: end,
        endUtf16: end,
        replacement: input,
        selectionBaseUtf16: end + input.length,
        selectionExtentUtf16: end + input.length,
        composing: TextRange.empty,
      );
      await tester.pump();
    }

    // Include the first keystroke that enables Undo and transitions to dirty.
    final before = debugOnRebuildDirtyWidget;
    final existing = tester
        .widgetList<KbBlockItemWidget>(find.byType(KbBlockItemWidget))
        .map((w) => w.block.id)
        .toSet();
    final unrelated = <String>{};
    var active = 0;
    debugOnRebuildDirtyWidget = (element, wasBuilt) {
      final w = element.widget;
      if (w is KbBlockItemWidget) {
        if (w.block.id == id) {
          active++;
        } else if (existing.contains(w.block.id)) {
          unrelated.add('正文段落 ${w.block.id}');
        }
      }
      if (w is KbEditorView || w is KbWorkspacePage || w is KbBrowserPane) {
        unrelated.add(w.runtimeType.toString());
      }
    };
    try {
      for (final ch in ['先', '核', '对', '字', '数']) {
        await add(ch);
      }
    } finally {
      debugOnRebuildDirtyWidget = before;
    }
    final updated = original.replaceFirst(
      item.block.source,
      '${item.block.source}先核对字数',
    );
    expect(
      tester
          .widget<KbBlockItemWidget>(paragraph)
          .block
          .source
          .endsWith('先核对字数'),
      isTrue,
    );
    expect(active, greaterThanOrEqualTo(5));
    final tab = h.container.read(kbProvider).activeTab!;
    expect(tab.workingRawContent == updated, isTrue);
    expect(tab.isDirty, isTrue);
    await h.container.read(kbProvider.notifier).saveTabNow(tab.key);
    await tester.pumpAndSettle();
    expect(note.rawContent == updated, isTrue);
    controller.undo();
    await tester.pump();
    expect(controller.document.toMarkdown() != updated, isTrue);
    controller.redo();
    await tester.pump();
    expect(controller.document.toMarkdown() == updated, isTrue);
    await tester.pump(const Duration(milliseconds: 100));
    await tester.pumpAndSettle();
    expect(unrelated, isEmpty, reason: '普通输入不应重建目录、工具栏或无关段落');
  });

  testWidgets('键盘升起、自动换行和换段后插入点始终可见，主动上滑仍可回看', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    tester.view.physicalSize = const Size(390, 780);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final note = h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
    note.rawContent = List.generate(280, (i) => '第 $i 行 编辑区').join('\n');
    await _openWorkspace(tester, h.container);
    await tester.tap(
      find.byKey(const ValueKey('kb-tree-note-engineering/架构决策.md')),
    );
    await tester.pumpAndSettle();
    final list = find.byType(KbBlockItemWidget);
    final block = list.at(13);
    final row = tester.widget<KbBlockItemWidget>(block);
    final controller = row.controller;
    await tester.tap(block);
    await tester.pumpAndSettle();
    expect(tester.testTextInput.isVisible, isTrue);
    tester.view.viewInsets = const FakeViewPadding(bottom: 323);
    await tester.pumpAndSettle();
    void visible() {
      final focus = controller.selection.focus;
      final caret = row.registry
          .handleFor(focus.blockId)
          ?.caretGeometryForSource(focus.utf16Offset);
      final bar = tester
          .getTopLeft(find.byKey(const ValueKey('kb-keyboard-accessory-bar')))
          .dy;
      expect(caret, isNotNull);
      expect(caret!.globalBottom.dy, lessThanOrEqualTo(bar - 6));
      expect(caret.globalTopLeft.dy, greaterThan(44));
    }

    visible();
    controller.setCaret(row.block.id, row.block.source.length);
    controller.replaceSelection('继续输入正文验证换行与定位。' * 55);
    await tester.pumpAndSettle();
    visible();
    controller.splitBlockAtCaret();
    await tester.pumpAndSettle();
    visible();
    final scroll = tester
        .widget<CustomScrollView>(
          find.byKey(
            const ValueKey('kb-editor-scroll-kb_arch::engineering/架构决策.md'),
          ),
        )
        .controller!;
    scroll.jumpTo(0);
    await tester.pumpAndSettle();
    await tester.pump(const Duration(milliseconds: 1100));
    expect(scroll.offset, 0, reason: '光标闪烁不能强行滚回编辑点');
    expect(tester.takeException(), isNull);
  });

  testWidgets('返回目录再打开同一篇，恢复长文的位置并尊重显式跳转', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    const path = 'engineering/架构决策.md';
    final file = h.server.notesByKb['kb_arch']![path]!;
    file.rawContent = List.generate(
      200,
      (i) => '## 第 $i 章\n\n${'正文段落\n\n' * 24}',
    ).join();
    await _openWorkspace(tester, h.container);
    Future<void> tap(String key) async {
      final finder = find.byKey(ValueKey(key));
      expect(finder, findsOneWidget, reason: key);
      await tester.tap(finder);
      await tester.pumpAndSettle();
    }

    const tree = 'kb-tree-note-$path';
    await tap(tree);
    final note = h.container.read(kbProvider.notifier);
    final current = h.container.read(kbProvider).activeTab!;
    final first = find.byWidgetPredicate(
      (w) => w is KbBlockItemWidget && w.block.source == '## 第 110 章',
    );
    note.revealSourceBlock(current, 110 * 50);
    await tester.pumpAndSettle();
    expect(first, findsOneWidget);
    final y = tester.getTopLeft(first).dy;
    await tap('kb-editor-back');
    await tap(tree);
    expect(first, findsOneWidget, reason: '接着上一次所在的章节阅读');
    expect(tester.getTopLeft(first).dy, closeTo(y, 2));
    await tap('kb-editor-back');
    note.revealSourceBlock(h.container.read(kbProvider).activeTab!, 15 * 50);
    await tap(tree);
    expect(first, findsNothing);
    expect(
      find.byWidgetPredicate(
        (w) => w is KbBlockItemWidget && w.block.source == '## 第 15 章',
      ),
      findsOneWidget,
    );
    expect(tester.takeException(), isNull);
  });

  testWidgets('长文大纲可以直接筛选并远跳，阅读中隐藏移动操作', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final file = h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
    file.rawContent = List.generate(
      200,
      (i) => '## 第 $i 章\n\n${'正文段落\n\n' * 24}',
    ).join();
    final original = file.rawContent;
    await _openWorkspace(tester, h.container);
    Future<void> tap(String key) async {
      final finder = find.byKey(ValueKey(key));
      expect(finder, findsOneWidget, reason: key);
      await tester.ensureVisible(finder);
      await tester.pumpAndSettle();
      await tester.tap(finder);
      await tester.pumpAndSettle();
    }

    await tap('kb-tree-note-engineering/架构决策.md');
    await tap('kb-editor-outline');
    expect(
      tester.getSize(find.byKey(const ValueKey('kb-inspector-tab-bar'))).height,
      lessThan(65),
    );
    expect(find.byKey(const ValueKey('kb-outline-up-1')), findsNothing);
    expect(find.byKey(const ValueKey('kb-outline-organize')), findsOneWidget);
    tester.view.viewInsets = const FakeViewPadding(bottom: 264);
    await tester.showKeyboard(find.byKey(const ValueKey('kb-outline-filter')));
    tester.testTextInput.updateEditingValue(
      const TextEditingValue(
        text: 'di',
        composing: TextRange(start: 0, end: 2),
        selection: TextSelection.collapsed(offset: 2),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.text('没有匹配的章节'), findsNothing);
    expect(find.byKey(const ValueKey('kb-outline-item-0')), findsOneWidget);
    await tester.enterText(
      find.byKey(const ValueKey('kb-outline-filter')),
      '第 198 章',
    );
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('kb-outline-item-0')), findsNothing);
    expect(find.byKey(const ValueKey('kb-outline-up-198')), findsNothing);
    await tap('kb-outline-item-198');
    tester.view.resetViewInsets();
    await tester.pumpAndSettle();
    final block = find.byWidgetPredicate(
      (w) => w is KbBlockItemWidget && w.block.source == '## 第 198 章',
    );
    expect(block, findsOneWidget);
    expect(tester.getTopLeft(block).dy, inInclusiveRange(35, 710));
    expect(file.rawContent == original, isTrue);
    await tap('kb-editor-outline');
    final current = find.byKey(const ValueKey('kb-outline-item-198'));
    expect(current, findsOneWidget, reason: '从文末打开大纲，当前章节应在可视区');
    expect(tester.getBottomLeft(current).dy, lessThanOrEqualTo(844));
    expect(find.byKey(const ValueKey('kb-outline-item-0')), findsNothing);
    expect(
      find.byKey(const ValueKey('kb-outline-current-198')),
      findsOneWidget,
    );
    await tester.enterText(
      find.byKey(const ValueKey('kb-outline-filter')),
      '第 11 章',
    );
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('kb-outline-item-11')), findsOneWidget);
    await tester.tap(find.byTooltip('清除章节查找'));
    await tester.pumpAndSettle();
    expect(current, findsOneWidget);
    await tester.tap(find.byIcon(Icons.close_rounded).last);
    await tester.pumpAndSettle();
    await tap('kb-return-to-place');
    expect(block, findsNothing);
    expect(find.byKey(const ValueKey('kb-return-to-place')), findsNothing);
    final title = find.byKey(const ValueKey('kb-inline-title'));
    expect(tester.getTopLeft(title).dy, inInclusiveRange(35, 120));
    await tap('kb-editor-mode-toggle');
    await tap('kb-editor-outline');
    expect(find.byKey(const ValueKey('kb-outline-organize')), findsNothing);
    expect(tester.takeException(), isNull);
  });

  testWidgets('章节跳转对齐真实块，搜索与整理不会误操作相邻章节', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    final file = h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
    const raw = '# 组一\n## 子项\n| 字段 | 负责人 |\n|---|---|\n| 文件 | 林 |\n\n# 组二\n内容';
    file.rawContent = raw;
    final outline = extractKbOutline(raw);
    final doc = DocumentBuffer.fromMarkdown(raw);
    expect(outline.last.blockIndex, doc.blockCount - 2);
    await _openWorkspace(tester, h.container);
    Future<void> tap(String key) async {
      await tester.tap(find.byKey(ValueKey(key)));
      await tester.pumpAndSettle();
    }

    await tap('kb-tree-note-engineering/架构决策.md');
    await tap('kb-editor-outline');
    await tap('kb-outline-organize');
    await tap('kb-outline-up-2');
    expect(
      h.container.read(kbProvider).activeTab!.workingRawContent,
      startsWith('# 组二\n内容\n# 组一\n## 子项'),
    );
  });

  testWidgets('超长段落按实际命中行定位，双链的隐藏路径可见，查找不改变 Markdown', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    tester.view.physicalSize = const Size(390, 770);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    const path = 'engineering/架构决策.md';
    final file = h.server.notesByKb['kb_arch']![path]!;
    final original =
        '# 发布\n\n请看 [[资料/交接手册|手册]]。\n\n河畔 ${'段落中间的说明文字。' * 110} 河畔\n\n尾段\n';
    file.rawContent = original;
    await _openWorkspace(tester, h.container);
    Future<void> tap(String key) async {
      final finder = find.byKey(ValueKey(key));
      expect(finder, findsOneWidget, reason: key);
      await tester.tap(finder);
      await tester.pumpAndSettle();
    }

    await tap('kb-tree-note-$path');
    final state = tester.widget<KbBlockItemWidget>(
      find.byType(KbBlockItemWidget).first,
    );
    final doc = state.controller.document;
    final paragraph = doc.blocks.firstWhere((b) => b.source.startsWith('河畔'));
    final hidden = doc.blocks.firstWhere((b) => b.source.contains('资料/'));
    await tap('kb-editor-mode-toggle');
    await tap('kb-editor-find');
    Future<void> query(String s) async {
      await tester.enterText(
        find.byKey(const ValueKey('kb-note-find-input')),
        s,
      );
      await tester.pump(const Duration(milliseconds: 160));
      await tester.pumpAndSettle();
    }

    await query('河畔');
    await tap('kb-note-find-next');
    expect(find.text('2 / 2'), findsOneWidget);
    final end = state.registry
        .handleFor(paragraph.id)!
        .caretGeometryForSource(paragraph.source.lastIndexOf('河畔'))!;
    expect(end.globalTopLeft.dy, inInclusiveRange(132, 715));
    await tap('kb-note-find-previous');
    final start = state.registry
        .handleFor(paragraph.id)!
        .caretGeometryForSource(0)!;
    expect(start.globalTopLeft.dy, inInclusiveRange(132, 715));
    await query('资料/交接');
    expect(find.text('1 / 1'), findsOneWidget);
    String shown() =>
        state.registry.handleFor(hidden.id)!.displayProjection.displayText;
    expect(shown(), contains('资料/交接手册'));
    await tap('kb-note-find-close');
    expect(shown(), isNot(contains('资料/交接手册')));
    expect(doc.toMarkdown(), original);
    expect(tester.takeException(), isNull);
  });

  testWidgets('笔记内查找匹配大小写、标题、中文和特殊字符，列表直达文末不改原文', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    tester.view.physicalSize = const Size(320, 626);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final file = h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
    final raw =
        '---\nowner: API\n---\n# 发布 API\n\n🍃 api [a+b] API\n\n${'记录与背景\n\n' * 4900}## 最后一个 API\n\n最后一段📝';
    file.rawContent = raw;
    await _openWorkspace(tester, h.container, dark: true);
    Future<void> tap(String key) async {
      final item = find.byKey(ValueKey(key));
      expect(item, findsOneWidget, reason: key);
      await tester.tap(item);
      await tester.pumpAndSettle();
    }

    Future<void> query(String text) async {
      await tester.enterText(
        find.byKey(const ValueKey('kb-note-find-input')),
        text,
      );
      await tester.pump(const Duration(milliseconds: 170));
      await tester.pumpAndSettle();
    }

    await tap('kb-tree-note-engineering/架构决策.md');
    await tap('kb-editor-mode-toggle');
    await tap('kb-editor-find');
    tester.view.viewInsets = const FakeViewPadding(bottom: 245);
    await tester.pumpAndSettle();
    await query('API');
    expect(find.text('1 / 4'), findsOneWidget);
    await tap('kb-note-find-case');
    expect(find.text('1 / 3'), findsOneWidget);
    await tap('kb-note-find-headings');
    expect(find.text('1 / 2'), findsOneWidget);
    await tap('kb-note-find-list');
    await tap('kb-note-find-hit-1');
    expect(find.text('2 / 2'), findsOneWidget);
    final last = find.byWidgetPredicate(
      (w) => w is KbBlockItemWidget && w.block.source == '## 最后一个 API',
    );
    expect(last, findsOneWidget);
    expect(tester.getTopLeft(last).dy, inInclusiveRange(70, 367));
    await tap('kb-note-find-next');
    expect(find.text('1 / 2'), findsOneWidget);
    await tap('kb-note-find-headings');
    await query('[a+b]');
    expect(find.text('1 / 1'), findsOneWidget);
    await query('没有这句话');
    expect(find.text('无匹配'), findsOneWidget);
    await tap('kb-note-find-clear');
    await query('最后一段📝');
    expect(find.text('1 / 1'), findsOneWidget);
    await tap('kb-note-find-close');
    tester.view.resetViewInsets();
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('kb-editor-find')), findsOneWidget);
    await tap('kb-return-to-place');
    expect(last, findsNothing);
    expect(
      tester.getTopLeft(find.byKey(const ValueKey('kb-inline-title'))).dy,
      inInclusiveRange(35, 120),
    );
    expect(h.container.read(kbProvider).activeTab!.isDirty, isFalse);
    expect(file.rawContent == raw, isTrue);
    expect(tester.takeException(), isNull);
  });

  testWidgets('笔记选词跨过自动保存间隔也不发布拼音，确认后的整词只撤销一次', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    final note = h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    note.rawContent = '确认内容没有丢失。';
    final initial = note.rawContent;
    await _openWorkspace(tester, h.container);
    await tester.tap(
      find.byKey(const ValueKey('kb-tree-note-engineering/架构决策.md')),
    );
    await tester.pumpAndSettle();
    final editor = tester
        .widget<KbBlockItemWidget>(find.byType(KbBlockItemWidget).first)
        .controller;
    final blockId = editor.document.blockAt(0).id;
    editor.setCaret(blockId, 4);
    Future<void> type(
      String word,
      int previous, {
      bool composing = true,
    }) async {
      editor.applyImeEdit(
        blockId: blockId,
        startUtf16: 4,
        endUtf16: 4 + previous,
        replacement: word,
        selectionBaseUtf16: 4 + word.length,
        selectionExtentUtf16: 4 + word.length,
        composing: composing
            ? TextRange(start: 4, end: 4 + word.length)
            : TextRange.empty,
      );
      await tester.pump(const Duration(milliseconds: 650));
      await tester.pumpAndSettle();
    }

    await type('ce', 0);
    await type('ce shi', 2);
    expect(editor.document.blockAt(0).source, contains('ce shi'));
    expect(note.rawContent, initial);
    expect(h.container.read(kbProvider).activeTab!.workingRawContent, initial);
    expect(editor.document.undoDepth, 0);
    await tester.tap(find.byKey(const ValueKey('kb-editor-back')));
    await tester.pumpAndSettle();
    expect(find.text('请先完成输入法选词'), findsOneWidget);
    expect(find.byKey(const ValueKey('kb-editor-find')), findsOneWidget);
    await type('测试', 6, composing: false);
    expect(find.text('请先完成输入法选词'), findsNothing);
    expect(find.byKey(const ValueKey('kb-kbbar-done')), findsOneWidget);
    expect(note.rawContent, '确认内容测试没有丢失。');
    expect(editor.document.undoDepth, 1);
    expect(editor.undo(), isTrue);
    await tester.pump(const Duration(milliseconds: 650));
    await tester.pumpAndSettle();
    expect(note.rawContent, initial);
    await type('lin', 0);
    await tester.tap(find.byKey(const ValueKey('kb-kbbar-done')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('取消选词'));
    await tester.pumpAndSettle();
    expect(find.text('请先完成输入法选词'), findsNothing);
    expect(note.rawContent, initial);
    expect(editor.document.undoDepth, 0);
    await type('cao', 0);
    await type('', 3, composing: false);
    expect(editor.document.undoDepth, 0);
    expect(editor.redo(), isTrue);
    expect(editor.document.toMarkdown(), '确认内容测试没有丢失。');
    await tester.pump(const Duration(milliseconds: 650));
    await tester.pumpAndSettle();
    await type('API', 0);
    editor.updateSelectionAndComposingFromIme(
      blockId: blockId,
      baseUtf16: 7,
      extentUtf16: 7,
      composing: TextRange.empty,
    );
    await tester.pump(const Duration(milliseconds: 650));
    await tester.pumpAndSettle();
    expect(note.rawContent, '确认内容API测试没有丢失。');
  });
}
