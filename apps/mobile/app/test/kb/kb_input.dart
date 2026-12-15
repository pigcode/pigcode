import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/kb/kb_workspace_page.dart';
import 'package:pigcode_mobile/features/kb_poc/benchmark_generator.dart';
import 'package:pigcode_mobile/features/kb_poc/block_renderers.dart';
import 'package:pigcode_mobile/state/providers.dart';

import 'kb_widget_harness.dart';

/// Run separately from other test suites with scripts/benchmark_kb_input.py.
/// The same provider, production editor, live preview and save paths as the
/// phone are used. Only the remote endpoint and attachment picker are fakes.
void main() {
  testWidgets('KB-INPUT: long document edit and seek', (tester) async {
    final harness = await createWidgetHarness();
    addTearDown(harness.container.dispose);
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final note = harness.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
    final fixture = KbBenchmarkGenerator.generate10kDocument();
    note.rawContent = fixture.markdown;
    await tester.pumpWidget(
      UncontrolledProviderScope(
        container: harness.container,
        child: MaterialApp(
          theme: PigcodeTheme.light(),
          home: const KbWorkspacePage(),
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(
      find.byKey(const ValueKey('kb-tree-note-engineering/架构决策.md')),
    );
    await tester.pumpAndSettle();
    final first = find
        .byWidgetPredicate(
          (widget) =>
              widget is KbBlockItemWidget &&
              widget.block.source.contains('加粗结论'),
        )
        .first;
    final item = tester.widget<KbBlockItemWidget>(first);
    final controller = item.controller;
    final id = item.block.id;
    final target = controller.document.indexOfBlock(id);
    expect(controller.blockCount, greaterThan(9000));
    await tester.tapAt(tester.getTopLeft(first) + const Offset(6, 8));
    controller.setCaret(id, item.block.source.length);
    await tester.pump();
    expect(tester.testTextInput.isVisible, isTrue);
    const count = 120;
    final inputUs = <int>[];
    final applyUs = <int>[];
    final pumpUs = <int>[];
    for (var i = 0; i < count; i++) {
      final end = controller.document.blockById(id)!.source.length;
      final sw = Stopwatch()..start();
      controller.applyImeEdit(
        blockId: id,
        startUtf16: end,
        endUtf16: end,
        replacement: '字',
        selectionBaseUtf16: end + 1,
        selectionExtentUtf16: end + 1,
        composing: TextRange.empty,
      );
      final applied = sw.elapsedMicroseconds;
      await tester.pump();
      sw.stop();
      inputUs.add(sw.elapsedMicroseconds);
      applyUs.add(applied);
      pumpUs.add(sw.elapsedMicroseconds - applied);
    }
    final typed = '${item.block.source}${'字' * count}';
    expect(
      tester.widget<KbBlockItemWidget>(first).block.source == typed,
      isTrue,
    );
    final expected = fixture.markdown.replaceFirst(item.block.source, typed);
    final state = harness.container.read(kbProvider).activeTab!;
    expect(state.workingRawContent == expected, isTrue);
    await harness.container.read(kbProvider.notifier).saveTabNow(state.key);
    await tester.pumpAndSettle();
    expect(note.rawContent == expected, isTrue);
    final scroll = tester
        .widget<CustomScrollView>(
          find.byKey(
            const ValueKey('kb-editor-scroll-kb_arch::engineering/架构决策.md'),
          ),
        )
        .controller!;
    final seek = Stopwatch()..start();
    scroll.jumpTo(scroll.position.maxScrollExtent * .5);
    await tester.pump();
    seek.stop();
    final rows = tester.widgetList<KbBlockItemWidget>(
      find.byType(KbBlockItemWidget),
    );
    final index = controller.document.indexOfBlock(rows.first.block.id);
    expect(index, greaterThan(1500));
    final ordered = [...inputUs]..sort();
    int quantile(double q) => ordered[(ordered.length * q).ceil() - 1];
    final metrics = <String, Object>{
      'lines': fixture.lineCount,
      'blocks': controller.blockCount,
      'startBlock': target,
      'n': count,
      'p50Us': quantile(.5),
      'p95Us': quantile(.95),
      'p99Us': quantile(.99),
      'maxUs': ordered.last,
      'over50': ordered.where((v) => v >= 50000).length,
      'seekUs': seek.elapsedMicroseconds,
      'seekBlock': index,
      'mounted': rows.length,
      'verified': true,
      'inputUs': inputUs,
      'applyUs': applyUs,
      'pumpUs': pumpUs,
    };
    debugPrintSynchronously('[KB-INPUT] ${jsonEncode(metrics)}');
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pumpAndSettle();
    expect(quantile(.99), lessThan(50000));
  });
}
