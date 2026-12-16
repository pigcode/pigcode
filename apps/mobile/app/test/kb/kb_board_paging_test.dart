import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/kb/kb_data_view.dart';
import 'package:pigcode_mobile/state/kb.dart' show kbProvider;
import 'package:pigcode_transport/pigcode_transport.dart';
import 'kb_fake_host.dart';
import 'kb_widget_harness.dart';

Finder by(String key) => find.byKey(ValueKey(key));
const board = KbDataView(
  name: '发布看板',
  slug: 'release',
  layout: KbViewLayout.board,
  schemaVersion: 1,
  source: KbViewSource(),
  groupBy: 'stage',
  columns: ['owner'],
);
KbViewRow row(int n) => KbViewRow(
  note: FakeKbNoteRecord(
    kbId: 'kb_arch',
    relPath: '任务-$n.md',
    title: '任务-$n',
    rawContent: '',
  ).toSummary(),
  values: {'stage': 'doing', 'owner': n == 9999 ? '小满' : '组员'},
);

class Lab {
  final requests = <KbBoardPageParams>[];
  final delayed = <void Function()>[];
  bool delayNext = false;
  Future<void> open(WidgetTester t, {KbDataView initial = board}) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    await h.container
        .read(kbProvider.notifier)
        .selectKb('kb_arch', forceReload: true);
    t.view.physicalSize = const Size(370, 730);
    t.view.devicePixelRatio = 1;
    addTearDown(t.view.reset);
    h.latestTransport().onRequest = (req, tx) {
      if (req.method != RpcMethods.kbBoardPage) {
        h.server.handleRequest(req, tx);
        return;
      }
      final p = KbBoardPageParams.fromJson(req.params! as Map<String, Object?>);
      requests.add(p);
      final small = p.text.isNotEmpty;
      final start = p.cursor == null ? 0 : 18;
      final total = small ? 1 : 10000;
      void respond() => tx.respondSuccess(
        req.id,
        KbBoardPage(
          kbId: p.kbId,
          totalCount: total,
          sourceCount: 10000,
          columns: [
            KbBoardColumn(
              group: KbViewGroup(
                key: 'doing',
                label: '进行中',
                totalCount: total,
                rows: small
                    ? [row(p.text == '小满' ? 9999 : 7777)]
                    : List.generate(18, (n) => row(n + start)),
              ),
              nextCursor: small ? null : 'start-${start + 18}',
            ),
          ],
        ).toJson(),
      );
      if (delayNext || p.text == '组员') {
        delayed.add(respond);
        delayNext = false;
      } else {
        respond();
      }
    };
    await t.pumpWidget(
      UncontrolledProviderScope(
        container: h.container,
        child: MaterialApp(
          theme: PigcodeTheme.light(),
          home: KbDataViewPage(initialView: initial),
        ),
      ),
    );
    await t.pumpAndSettle();
  }
}

void main() {
  testWidgets('缺少分组字段的旧看板按界面推断的选择字段分页，不改保存定义', (t) async {
    final lab = Lab();
    final legacy = KbDataView.fromJson(board.toJson()..remove('groupBy'));
    await lab.open(t, initial: legacy);
    expect(lab.requests.single.view.groupBy, 'status');
    expect(legacy.groupBy, isNull);
    expect(t.takeException(), isNull);
  });

  testWidgets('万篇看板只取首批就可见，滚动取本列，切换筛选后迟到的两种旧响应均无效', (t) async {
    final lab = Lab();
    await lab.open(t);
    expect(by('kb-board-card-任务-0.md'), findsOneWidget);
    expect(lab.requests.length, 1);
    expect(find.text('10000'), findsOneWidget);
    lab.delayNext = true;
    await t.drag(by('kb-board-list-doing'), const Offset(0, -2100));
    await t.pump(const Duration(milliseconds: 150));
    expect(lab.requests.last.cursor, 'start-18');
    await t.enterText(by('kb-board-search'), '组员');
    await t.pump(const Duration(milliseconds: 350));
    await t.enterText(by('kb-board-search'), '小满');
    await t.pump(const Duration(milliseconds: 350));
    await t.pumpAndSettle();
    expect(lab.delayed.length, 2);
    expect(by('kb-board-card-任务-9999.md'), findsOneWidget);
    for (final send in lab.delayed.reversed) {
      send();
      await t.pumpAndSettle();
    }
    expect(find.textContaining('1 / 10000'), findsOneWidget);
    expect(by('kb-board-card-任务-9999.md'), findsOneWidget);
    expect(by('kb-board-card-任务-7777.md'), findsNothing);
    expect(lab.requests.last.view, board);
    expect(t.takeException(), isNull);
  });
}
