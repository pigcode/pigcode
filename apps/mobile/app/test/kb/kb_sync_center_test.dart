import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/kb/kb_workspace_page.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import 'kb_widget_harness.dart';

const path = 'engineering/架构决策.md';
Finder by(String key) => find.byKey(ValueKey(key));
Future<void> press(WidgetTester t, String key) async {
  final keyWidget = by(key);
  expect(keyWidget, findsOneWidget, reason: key);
  await t.ensureVisible(keyWidget);
  await t.pumpAndSettle();
  await t.tap(keyWidget.hitTestable());
  await t.pumpAndSettle();
}

void main() {
  test('重连时另存冲突副本，不能清除等待期间新修改的属性', () async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    final n = h.container.read(kbProvider.notifier);
    final tab = (await n.openNote(path))!;
    final record = h.server.notesByKb[tab.kbId]![path]!;
    const body = '手机改动';
    n.editTabContent(tab.key, body);
    await n.offlineCache.enqueueDraft(
      KbPendingDraft(
        hostId: h.hostId,
        kbId: tab.kbId,
        relPath: path,
        baseRevision: tab.baseRevision,
        baseSha256: tab.note.contentSha256,
        rawContent: body,
        queuedAtIso: '2026-12-17T01:00:00Z',
      ),
    );
    record.revision++;
    record.rawContent = '新桌面内容';
    final resume = Completer<void Function()>();
    h.latestTransport().onRequest = (r, tx) {
      if (r.method == RpcMethods.kbNoteCreate) {
        resume.complete(() => h.server.handleRequest(r, tx));
        return;
      }
      h.server.handleRequest(r, tx);
    };
    final flush = n.flushPendingDrafts();
    final release = await resume.future.timeout(const Duration(seconds: 3));
    final save = n.updateTabProperties(
      tab.key,
      propertiesPatch: {'owner': '新负责人'},
    );
    release();
    await flush;
    await save;
    final current = h.container.read(kbProvider).findTab(tab.kbId, path)!;
    expect(current.pendingProperties['owner'], '新负责人');
    expect(current.isDirty, isTrue);
    expect(current.activeConflict, isNotNull);
    expect(current.workingRawContent, body);
    expect(record.rawContent, '新桌面内容');
    expect(h.container.read(kbProvider).conflictCopyNotices.length, 1);
  });

  test('重连时待同步草稿不等待整棵目录加载完毕', () async {
    final requested = Completer<void>();
    final release = Completer<void>();
    var slow = false;
    final h = await createWidgetHarness(
      onAttach: (server, tx) {
        tx.onRequest = (r, t) {
          if (slow && r.method == RpcMethods.kbTree) {
            if (!requested.isCompleted) requested.complete();
            unawaited(
              release.future.then((_) {
                server.handleRequest(r, t);
              }),
            );
            return;
          }
          server.handleRequest(r, t);
        };
      },
    );
    addTearDown(h.container.dispose);
    final n = h.container.read(kbProvider.notifier);
    final tab = (await n.openNote(path))!;
    final conn = h.container.read(connectionProvider.notifier);
    await conn.disconnect();
    n.editTabContent(tab.key, '离线修改先上传');
    await n.closeTab(tab.key);
    slow = true;
    await conn.connectToHost(h.hostId);
    try {
      await requested.future.timeout(const Duration(seconds: 3));
      for (
        int i = 0;
        i < 100 && h.container.read(kbProvider).pendingDraftCount > 0;
        i++
      ) {
        await Future<void>.delayed(const Duration(milliseconds: 10));
      }
      expect(h.server.notesByKb[tab.kbId]![path]!.rawContent, '离线修改先上传');
      expect(h.container.read(kbProvider).pendingDrafts, isEmpty);
    } finally {
      release.complete();
      await Future<void>.delayed(const Duration(milliseconds: 60));
    }
  });

  test('重新打开过期草稿不能把旧正文套用在新修订上静默覆盖原文', () async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    final n = h.container.read(kbProvider.notifier);
    final tab = (await n.openNote(path))!;
    await n.closeTab(tab.key);
    await n.offlineCache.enqueueDraft(
      KbPendingDraft(
        hostId: h.hostId,
        kbId: tab.kbId,
        relPath: path,
        baseRevision: tab.baseRevision,
        baseSha256: tab.note.contentSha256,
        rawContent: '地铁上的新想法',
        queuedAtIso: '2026-12-17T01:00:00Z',
      ),
    );
    final record = h.server.notesByKb[tab.kbId]![path]!;
    record.revision++;
    record.rawContent = '桌面端已经核实的版本';
    final reopened = (await n.openNote(path))!;
    expect(reopened.activeConflict, isNotNull);
    expect(reopened.workingRawContent, '地铁上的新想法');
    expect(await n.saveTabNow(tab.key), isFalse);
    expect(record.rawContent, '桌面端已经核实的版本');
    expect(n.offlineCache.pendingDrafts, isNotEmpty);
  });

  testWidgets('离线清单能看到待提交的原文，清理阅读缓存不删除草稿', (t) async {
    final store = InMemoryKbLocalStore();
    final h = await createWidgetHarness(persistent: store);
    addTearDown(h.container.dispose);
    t.view.physicalSize = const Size(360, 690);
    t.view.devicePixelRatio = 1;
    addTearDown(t.view.reset);
    final n = h.container.read(kbProvider.notifier);
    final tab = (await n.openNote(path))!;
    await t.runAsync(
      () => h.container.read(connectionProvider.notifier).disconnect(),
    );
    await t.pump(const Duration(milliseconds: 60));
    const text = '断线后补写的第二段。';
    n.editTabContent(tab.key, text);
    await n.closeTab(tab.key);
    await t.pumpWidget(
      UncontrolledProviderScope(
        container: h.container,
        child: MaterialApp(
          theme: PigcodeTheme.light(),
          home: const KbWorkspacePage(),
        ),
      ),
    );
    await t.pumpAndSettle();
    await press(t, 'kb-sync-center');
    expect(find.textContaining('待同步 · 1'), findsOneWidget);
    expect(find.textContaining(path), findsWidgets);
    await press(t, 'kb-sync-draft-0');
    expect(find.text(text), findsOneWidget);
    await t.pageBack();
    await t.pumpAndSettle();
    await press(t, 'kb-sync-cache');
    await press(t, 'kb-sync-clear');
    await press(t, 'kb-sync-confirm-clear');
    final disk = KbOfflineCache(store: store).forHost(h.hostId);
    await disk.hydrate();
    expect(disk.pendingDrafts[tab.key]!.rawContent, text);
    expect(h.server.notesByKb[tab.kbId]![path]!.rawContent, isNot(text));
    expect(t.takeException(), isNull);
  });

  test('冲突副本提示在手机重启后仍能找回且不跨主机', () async {
    final store = InMemoryKbLocalStore();
    final h = await createWidgetHarness(persistent: store);
    addTearDown(h.container.dispose);
    final n = h.container.read(kbProvider.notifier);
    final tab = (await n.openNote(path))!;
    await n.offlineCache.enqueueDraft(
      KbPendingDraft(
        hostId: h.hostId,
        kbId: tab.kbId,
        relPath: path,
        baseRevision: tab.baseRevision,
        baseSha256: tab.note.contentSha256,
        rawContent: '手机改动',
        queuedAtIso: '2026-12-17T01:00:00Z',
      ),
    );
    final record = h.server.notesByKb[tab.kbId]![path]!;
    record.revision += 1;
    record.rawContent = '最新主机内容';
    await n.flushPendingDrafts();
    final copy = h.container.read(kbProvider).conflictCopyNotices.single;
    final next = await createWidgetHarness(persistent: store);
    addTearDown(next.container.dispose);
    expect(
      next.container
          .read(kbProvider)
          .conflictCopyNotices
          .single
          .conflictCopyRelPath,
      copy.conflictCopyRelPath,
    );
    expect(record.rawContent, '最新主机内容');
  });

  test('同一草稿重试时复用写入标识，新内容使用不同标识', () async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    final n = h.container.read(kbProvider.notifier);
    final tab = (await n.openNote(path))!;
    final seen = <KbNoteUpdateParams>[];
    h.latestTransport().onRequest = (req, tx) {
      if (req.method == RpcMethods.kbNoteUpdate) {
        final p = KbNoteUpdateParams.fromJson(
          req.params! as Map<String, Object?>,
        );
        seen.add(p);
        if (seen.length == 1) {
          tx.respondFailure(
            req.id,
            code: ErrorCode.internalError,
            message: '测试丢失回执',
          );
          return;
        }
      }
      h.server.handleRequest(req, tx);
    };
    const content = '尚未收到回执的输入';
    n.editTabContent(tab.key, content);
    await n.saveTabNow(tab.key);
    await n.offlineCache.enqueueDraft(
      KbPendingDraft(
        hostId: h.hostId,
        kbId: tab.kbId,
        relPath: path,
        baseRevision: tab.baseRevision,
        baseSha256: tab.note.contentSha256,
        rawContent: content,
        queuedAtIso: '2026-12-17T07:00:00Z',
      ),
    );
    await n.flushPendingDrafts();
    n.editTabContent(tab.key, '追加的新段落');
    await n.saveTabNow(tab.key);
    expect(seen.length, 3);
    expect(seen[0].receiptId, isNotEmpty);
    expect(seen[1].receiptId, seen[0].receiptId);
    expect(seen[2].receiptId, isNot(seen[0].receiptId));
    expect(n.offlineCache.pendingDrafts, isEmpty);
  });
}
