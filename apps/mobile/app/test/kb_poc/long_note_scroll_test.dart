import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/kb_poc/block_renderers.dart';
import 'package:pigcode_mobile/features/kb_poc/kb_poc_page.dart';

void main() {
  testWidgets('跳到万行文档中部与首尾时不创建沿途的数千个段落', (tester) async {
    KbPocDebugHandle? handle;
    await tester.pumpWidget(
      MaterialApp(
        theme: PigcodeTheme.light(),
        home: KbPocPage(startInBenchMode: true, onReady: (h) => handle = h),
      ),
    );
    await tester.pumpAndSettle();
    final editor = handle!.controller;
    final scroll = handle!.scrollController;
    final list = find.byType(KbBlockItemWidget);
    final positions = <double>[.5, .97, .12, 1, 0, .55];
    var count = 0;
    final old = debugOnRebuildDirtyWidget;
    debugOnRebuildDirtyWidget = (e, again) {
      if (e.widget is KbBlockItemWidget) count++;
    };
    try {
      for (final fraction in positions) {
        count = 0;
        scroll.jumpTo(scroll.position.maxScrollExtent * fraction);
        await tester.pumpAndSettle();
        final indices =
            tester
                .widgetList<KbBlockItemWidget>(list)
                .map((w) => editor.document.indexOfBlock(w.block.id))
                .toList()
              ..sort();
        expect(indices, isNotEmpty);
        expect(count, lessThan(140), reason: '单次长距离跳转只需创建目标附近的节点');
        expect(indices.last - indices.first + 1, indices.length);
        if (fraction == 0) expect(indices.first, 0);
        if (fraction == 1) expect(indices.last, editor.blockCount - 1);
        if (fraction == .5) {
          expect(indices.first, closeTo(editor.blockCount * .5, 80));
        }
        expect(tester.takeException(), isNull);
      }
    } finally {
      debugOnRebuildDirtyWidget = old;
    }
  });
}
