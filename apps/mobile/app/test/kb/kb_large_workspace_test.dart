import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/kb/kb_note_find.dart';
import 'package:pigcode_mobile/features/kb/kb_workspace_page.dart';
import 'package:pigcode_mobile/features/kb_poc/editor_controller.dart';
import 'package:pigcode_mobile/state/providers.dart';

import 'kb_fake_host.dart';
import 'kb_widget_harness.dart';

void main() {
  testWidgets('千篇树在末尾只挂载视口附近的项目，折叠和刷新重新映射路径', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final items = h.server.notesByKb['kb_arch']!;
    for (var i = 0; i < 1000; i++) {
      final name = '清单/记录${i.toString().padLeft(4, '0')}.md';
      items[name] = FakeKbNoteRecord(
        kbId: 'kb_arch',
        relPath: name,
        title: name,
        rawContent: '正文 $i',
      );
    }
    await h.container.read(kbProvider.notifier).refreshTree();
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
    final tree = find.byKey(const ValueKey('kb-browser-scroll'));
    final scroll = tester
        .state<ScrollableState>(
          find.descendant(of: tree, matching: find.byType(Scrollable)).first,
        )
        .position;
    final notes = find.byWidgetPredicate(
      (w) =>
          w.key is ValueKey<String> &&
          (w.key! as ValueKey<String>).value.startsWith('kb-tree-note-清单/'),
    );
    final last = find.byKey(const ValueKey('kb-tree-note-清单/记录0999.md'));
    expect(notes.evaluate().length, lessThan(45));
    expect(last, findsNothing);
    final directory = find.byKey(const ValueKey('kb-section-folders'));
    expect(directory, findsOneWidget);
    await tester.tap(directory);
    await tester.pumpAndSettle();
    expect(notes, findsNothing);
    expect(
      find.byKey(const ValueKey('kb-section-tags')).hitTestable(),
      findsOneWidget,
    );
    await tester.tap(directory);
    await tester.pumpAndSettle();
    scroll.jumpTo(scroll.maxScrollExtent);
    await tester.pumpAndSettle();
    expect(last, findsOneWidget);
    expect(notes.evaluate().length, lessThan(45));
    scroll.jumpTo(0);
    await tester.pumpAndSettle();
    final folder = find.byKey(const ValueKey('kb-folder-清单'));
    await tester.tap(folder);
    await tester.pumpAndSettle();
    expect(notes, findsNothing);
    await tester.tap(folder);
    await tester.pumpAndSettle();
    expect(notes, findsWidgets);
    items.remove('清单/记录0999.md');
    await h.container.read(kbProvider.notifier).refreshTree();
    await tester.pumpAndSettle();
    scroll.jumpTo(scroll.maxScrollExtent);
    await tester.pumpAndSettle();
    expect(last, findsNothing);
    expect(
      find.byKey(const ValueKey('kb-tree-note-清单/记录0998.md')),
      findsOneWidget,
    );
    expect(tester.takeException(), isNull);
  });

  testWidgets('小屏放大字体时保留匹配计数，输入法和过期预览不会触发替换', (tester) async {
    tester.view.physicalSize = const Size(320, 626);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    const initial = 'API 说明\n\n选择 API 后替换';
    final editor = KbEditorController.fromMarkdown(initial);
    StateSetter? update;
    final bar = KbNoteFind((_) {
      update?.call(() {});
    })..show(editor.document);
    addTearDown(() {
      bar.dispose();
      editor.dispose();
    });
    await tester.pumpWidget(
      MaterialApp(
        theme: PigcodeTheme.light(),
        home: Scaffold(
          body: MediaQuery(
            data: const MediaQueryData(
              size: Size(320, 626),
              viewInsets: EdgeInsets.only(bottom: 230),
              textScaler: TextScaler.linear(1.6),
            ),
            child: StatefulBuilder(
              builder: (context, setState) {
                update = setState;
                return KbNoteFindBar(
                  find: bar,
                  editor: editor,
                  onClose: bar.hide,
                  showLine: () => bar.showLine(editor.document, 0),
                  jump: () {},
                );
              },
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.enterText(
      find.byKey(const ValueKey('kb-note-find-input')),
      'API',
    );
    await tester.pump(const Duration(milliseconds: 150));
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
    final count = find.byKey(const ValueKey('kb-note-find-counter'));
    expect(tester.getSize(count).width, greaterThanOrEqualTo(38));
    bar.toggleReplace();
    await tester.pumpAndSettle();
    bar.replacement.value = const TextEditingValue(
      text: 'jie',
      composing: TextRange(start: 0, end: 3),
    );
    bar.apply(editor, all: false);
    bar.preview(editor);
    expect(bar.confirmation, isNull);
    expect(editor.document.toMarkdown(), initial);
    bar.replacement.text = '接口';
    bar.preview(editor);
    await tester.pumpAndSettle();
    expect(bar.confirmation?.count, 2);
    editor.replaceSelection('新增 ');
    bar.apply(editor, all: true);
    expect(editor.document.toMarkdown(), '新增 $initial');
    expect(bar.confirmation, isNull);
    expect(tester.takeException(), isNull);
  });

  testWidgets('待办和全库查找都等待选词，原样提交英文只变更组合区也能触发查询', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!.rawContent =
        '- [ ] 测试新功能\n- [ ] 复核结果';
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

    Future<void> update(String text, {required bool composing}) async {
      tester.testTextInput.updateEditingValue(
        TextEditingValue(
          text: text,
          selection: TextSelection.collapsed(offset: text.length),
          composing: composing
              ? TextRange(start: 0, end: text.length)
              : TextRange.empty,
        ),
      );
      await tester.pump(const Duration(milliseconds: 420));
      await tester.pumpAndSettle();
    }

    await tap('kb-section-tasks');
    await tap('kb-tasks-query');
    await update('ce s', composing: true);
    expect(find.text('复核结果'), findsOneWidget);
    expect(find.text('没有匹配的待办'), findsNothing);
    await update('测试', composing: false);
    expect(find.text('测试新功能'), findsOneWidget);
    expect(find.text('复核结果'), findsNothing);
    await tap('kb-tasks-back');
    await tap('kb-browser-search-button');
    await tap('kb-search-input');
    await update('engineering', composing: true);
    expect(h.container.read(kbProvider).searchQueryText, isEmpty);
    await update('engineering', composing: false);
    expect(h.container.read(kbProvider).searchQueryText, 'engineering');
    await tap('kb-search-close');
    expect(h.container.read(kbProvider).searchQueryText, isEmpty);
  });
}
