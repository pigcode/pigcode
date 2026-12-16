import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/kb/kb_mention_picker.dart';
import 'package:pigcode_mobile/features/kb/kb_workspace_page.dart';
import 'package:pigcode_mobile/features/kb_poc/document_model.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import 'kb_fake_host.dart';
import 'kb_widget_harness.dart';

Finder by(String key) => find.byKey(ValueKey(key));
Future<void> tap(WidgetTester t, String key) async {
  final f = by(key);
  expect(f, findsOneWidget, reason: key);
  await t.ensureVisible(f);
  await t.pumpAndSettle();
  await t.tap(f.hitTestable());
  await t.pumpAndSettle();
}

Future<void> pump(
  WidgetTester t,
  ProviderContainer container, {
  Widget? child,
}) async {
  t.view.devicePixelRatio = 1;
  t.view.physicalSize = const Size(390, 844);
  addTearDown(t.view.reset);
  await t.pumpWidget(
    UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: PigcodeTheme.light(),
        home: child ?? const KbWorkspacePage(),
      ),
    ),
  );
  await t.pumpAndSettle();
}

Future<void> type(WidgetTester t, String key, String value) async {
  await t.enterText(by(key), value);
  await t.pump(const Duration(milliseconds: 300));
  await t.pumpAndSettle();
}

KbSearchHit passage(
  FakeKbNoteRecord file,
  String anchor,
  String raw, {
  String? digest,
}) {
  final blocks = DocumentBuffer.fromMarkdown(file.rawContent).blocks;
  final i = blocks.indexWhere((b) => b.source == raw);
  expect(i, greaterThanOrEqualTo(0));
  return KbSearchHit(
    kbId: file.kbId,
    note: file.toSummary(),
    score: 20,
    matchedAnchor: anchor,
    matchedFields: const ['body', 'question'],
    matchedTerms: const ['深色', '调大'],
    snippet: raw,
    passage: KbSearchPassage(
      blockIndex: i,
      blockSha256: digest ?? kbSha256Utf8(raw),
      headings: const ['发布', '外观'],
      sectionAnchor: '#外观',
    ),
  );
}

void main() {
  testWidgets('负责人搜索排除正文提及，保存和重开后仍使用结构化条件', (t) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    final notes = h.server.notesByKb['kb_arch']!;
    notes.clear();
    for (final (name, file) in [
      ('小林', '离线恢复'),
      ('阿宁', '深色模式'),
      ('小陶', '更新说明'),
    ]) {
      notes['$file.md'] = FakeKbNoteRecord(
        kbId: 'kb_arch',
        relPath: '$file.md',
        title: file,
        rawContent: '单独的验收步骤',
        properties: {'owner': name, 'status': 'accepted'},
      );
    }
    notes['复盘.md'] = FakeKbNoteRecord(
      kbId: 'kb_arch',
      relPath: '复盘.md',
      title: '复盘',
      rawContent: '正文里提到小林',
    );
    await pump(t, h.container);
    await tap(t, 'kb-browser-search-button');
    await type(t, 'kb-search-input', '小林');
    expect(by('kb-search-hit-复盘.md'), findsOneWidget);
    await tap(t, 'kb-search-property');
    await tap(t, 'kb-property-apply');
    expect(by('kb-search-hit-复盘.md'), findsNothing);
    expect(by('kb-search-hit-离线恢复.md'), findsOneWidget);
    expect(h.container.read(kbProvider).searchQueryText, isEmpty);
    await tap(t, 'kb-search-pin');
    await tap(t, 'kb-search-close');
    await tap(t, 'kb-pinned-0');
    expect(h.container.read(kbProvider).searchProperty?.condition.value, '小林');
    for (final (name, file) in [('阿宁', '深色模式'), ('小陶', '更新说明')]) {
      await tap(t, 'kb-search-property');
      await type(t, 'kb-property-value', name);
      await tap(t, 'kb-property-apply');
      expect(h.container.read(kbProvider).searchHits.single.note.title, file);
    }
    await tap(t, 'kb-search-property');
    await tap(t, 'kb-property-field');
    await t.tap(find.textContaining('状态').last);
    await t.pumpAndSettle();
    await tap(t, 'kb-property-option-status');
    await t.tap(find.text('已采纳').last);
    await t.pumpAndSettle();
    await tap(t, 'kb-property-apply');
    final query = h.container.read(kbProvider).searchProperty!.condition;
    expect(query.field, 'status');
    expect(query.value, 'accepted');
    expect(h.container.read(kbProvider).searchHits, hasLength(3));
    await tap(t, 'kb-search-property-clear');
    expect(h.container.read(kbProvider).searchHits, hasLength(4));
  });

  testWidgets('问句结果标出命中词、标题层级与双链，打开长文定位后返回保留搜索', (t) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    const path = 'engineering/架构决策.md';
    const target = '手机文字调大后复测深色模式。 ^font';
    final file = h.server.notesByKb['kb_arch']![path]!;
    file.rawContent =
        '---\nowner: 阿宁\n---\n\n# 发布\n\n${'背景信息\n\n' * 80}## 外观\n\n$target\n\n## 记录\n\n其他段落';
    final found = passage(file, '^font', target);
    final other = h.server.notesByKb['kb_arch']!.values.last;
    final related = KbSearchHit(
      kbId: 'kb_arch',
      note: other.toSummary(),
      matchedFields: const ['graph'],
      score: 1,
    );
    final questions =
        jsonDecode(
              File(
                '../../../fixtures/kb_search/starter.json',
              ).readAsStringSync(),
            )
            as List;
    final question =
        (questions[3] as Map<String, dynamic>)['question'] as String;
    h.latestTransport().onRequest = (req, transport) {
      if (req.method == RpcMethods.kbSearch) {
        final params = KbSearchParams.fromJson(
          req.params! as Map<String, Object?>,
        );
        final hits = [
          if (params.query.text == question) found,
          if (params.query.matchAll == false) related,
        ];
        transport.respondSuccess(
          req.id,
          KbSearchResult(hits: hits, totalCount: hits.length).toJson(),
        );
      } else {
        h.server.handleRequest(req, transport);
      }
    };
    await pump(t, h.container);
    await tap(t, 'kb-browser-search-button');
    await type(t, 'kb-search-input', question);
    expect(find.textContaining('发布 › 外观'), findsOneWidget);
    expect(find.textContaining('深色、调大'), findsOneWidget);
    expect(find.textContaining('双链相关'), findsNothing);
    await tap(t, 'kb-search-related');
    expect(find.textContaining('双链相关'), findsOneWidget);
    await tap(t, 'kb-search-hit-$path');
    final scroll = find.descendant(
      of: by('kb-editor-scroll-kb_arch::$path'),
      matching: find.byType(Scrollable),
    );
    expect(
      t.state<ScrollableState>(scroll.first).position.pixels,
      greaterThan(500),
    );
    final tab = h.container.read(kbProvider).activeTab!;
    expect(kbPassageBlock(tab, found), found.passage!.blockIndex);
    expect(
      kbPassageBlock(tab, passage(file, '^font', target, digest: 'changed')),
      isNull,
    );
    expect(
      kbPassageBlock(
        tab.copyWith(workingRawContent: '已改动\n${tab.workingRawContent}'),
        found,
      ),
      isNull,
    );
    await tap(t, 'kb-editor-back');
    expect(h.container.read(kbProvider).searchQueryText, question);
    expect(by('kb-search-hit-$path'), findsOneWidget);
    expect(h.container.read(kbProvider).searchRelated, isTrue);
  });

  testWidgets('会话输入查整座可见库，按需选择段落或章节，过期响应不覆盖新结果', (t) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    h.server.kbs[1] = KbSummary.fromJson({
      ...h.server.kbs[1].toJson(),
      'globalEnabled': true,
    });
    await h.container.read(kbProvider.notifier).refreshKbs();
    const target = '最后一页里的正文 ^font';
    final file = FakeKbNoteRecord(
      kbId: 'kb_docs',
      relPath: '指南/旧手册.md',
      title: '旧手册',
      rawContent: '# 发布\n\n## 外观\n\n$target',
    );
    final hit = passage(file, '^font', target);
    final pending = <void Function()>[];
    final requests = <KbSearchParams>[];
    h.latestTransport().onRequest = (req, transport) {
      if (req.method != RpcMethods.kbSearch) {
        h.server.handleRequest(req, transport);
        return;
      }
      final p = KbSearchParams.fromJson(req.params! as Map<String, Object?>);
      requests.add(p);
      void reply() {
        final hits = [if (p.query.text == '正文') hit];
        transport.respondSuccess(
          req.id,
          KbSearchResult(hits: hits, totalCount: hits.length).toJson(),
        );
      }

      if (p.query.text == '旧查询') {
        pending.add(reply);
      } else {
        reply();
      }
    };
    final selections = <KbTurnRef>[];
    await pump(
      t,
      h.container,
      child: Scaffold(
        body: Builder(
          builder: (context) => TextButton(
            onPressed: () async {
              final selected = await showKbMentionPickerSheet(
                context,
                hostId: h.hostId,
                projectId: 'proj',
              );
              if (selected != null) selections.add(selected.toWire());
            },
            child: const Text('引用'),
          ),
        ),
      ),
    );
    for (final (label, anchor) in [
      ('段落 · 发布 › 外观', '^font'),
      ('章节 · 发布 › 外观', '#外观'),
      ('旧手册', null),
    ]) {
      await t.tap(find.text('引用'));
      await t.pumpAndSettle();
      await t.enterText(by('kb-mention-search-input'), '旧查询');
      await t.pump(const Duration(milliseconds: 190));
      await type(t, 'kb-mention-search-input', '正文');
      pending.removeLast()();
      await t.pumpAndSettle();
      expect(requests.last.kbIds, containsAll(['kb_arch', 'kb_docs']));
      expect(requests.last.query.mentionScope?.projectId, 'proj');
      expect(requests.last.query.mentionScope?.hostId, h.hostId);
      await t.tap(find.text(label).hitTestable());
      await t.pumpAndSettle();
      expect(selections.last.kbId, 'kb_docs');
      expect(selections.last.noteKey, file.noteKey);
      expect(selections.last.anchor, anchor);
      expect(selections.last.contentSha256, kbSha256Utf8(file.rawContent));
      expect(h.container.read(kbProvider).activeKbId, 'kb_arch');
    }
  });

  testWidgets('原文被替换或切库后迟到的读取不能打开错误笔记', (t) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    final kb = h.container.read(kbProvider.notifier);
    final note = h.server.notesByKb['kb_arch']!['engineering/架构决策.md']!;
    const original = '待核对原文 ^code';
    note.rawContent = original;
    final result = passage(note, '^code', original);
    note.rawContent = '已经替换的内容';
    final before = h.container.read(kbProvider).activeTabKey;
    expect(await kb.openNote(note.relPath, fromSearch: result), isNull);
    expect(h.container.read(kbProvider).activeTabKey, before);
    expect(h.container.read(kbProvider).errorMessage, contains('已更新'));
    note.rawContent = original;
    final deferred = <void Function()>[];
    h.latestTransport().onRequest = (req, transport) {
      if (req.method == RpcMethods.kbNoteRead) {
        deferred.add(() => h.server.handleRequest(req, transport));
      } else {
        h.server.handleRequest(req, transport);
      }
    };
    final request = kb.openNote(note.relPath, fromSearch: result);
    await t.pump();
    expect(deferred, hasLength(1));
    await kb.selectKb('kb_docs');
    deferred.single();
    await t.pump();
    expect(await request, isNull);
    expect(h.container.read(kbProvider).activeKbId, 'kb_docs');
    expect(h.container.read(kbProvider).activeTabKey, before);
  });

  test('固定的属性筛选保留数值类型，离线时不把同名文字当成数字', () {
    const number = KbSearchProperty(
      condition: KbFilterExprCondition(
        field: 'priority',
        cmp: KbFilterOp.eq,
        value: 2,
      ),
      caption: '优先级 · 2',
    );
    const pin = KbSavedSearch(
      host: 'h',
      kb: 'library',
      text: '',
      property: number,
      related: true,
    );
    final loaded = KbSavedSearch.fromJson(
      jsonDecode(jsonEncode(pin.toJson())) as Map<String, dynamic>,
    );
    expect(loaded, pin);
    expect(loaded.meaningful, isTrue);
    expect(loaded.property!.matches({'priority': 2}), isTrue);
    expect(loaded.property!.matches({'priority': '2'}), isFalse);
    expect(loaded.property!.matches({'owner': '2'}), isFalse);
    const label = KbSearchProperty(
      condition: KbFilterExprCondition(
        field: 'reviewers',
        cmp: KbFilterOp.contains,
        value: '阿宁',
      ),
      caption: '复核人 · 阿宁',
    );
    expect(
      label.matches({
        'reviewers': ['阿宁', '小陶'],
      }),
      isTrue,
    );
    expect(
      label.matches({
        'reviewers': ['阿宁同学'],
      }),
      isFalse,
    );
  });

  test('离线草稿只修改进度时保留负责人，明确删除时不再命中', () async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    final kb = h.container.read(kbProvider.notifier);
    final file = FakeKbNoteRecord(
      kbId: 'kb_arch',
      relPath: '待办.md',
      title: '待办',
      rawContent: '---\nowner: 小林\nstatus: todo\n---\n正文无署名',
      properties: const {'owner': '小林', 'status': 'todo'},
    );
    await kb.offlineCache.cacheNote(file.kbId, file.toDetail());
    await h.container.read(connectionProvider.notifier).disconnect();
    final cache = kb.offlineCache;
    Future<void> store(Map<String, Object?> patch) => cache.enqueueDraft(
      KbPendingDraft(
        hostId: cache.hostId,
        kbId: file.kbId,
        relPath: file.relPath,
        baseRevision: 1,
        rawContent: file.rawContent,
        properties: patch,
        queuedAtIso: '2026-12-16T12:00:00Z',
      ),
    );
    await store({'status': 'done'});
    const owner = KbSearchProperty(
      condition: KbFilterExprCondition(
        field: 'owner',
        cmp: KbFilterOp.eq,
        value: '小林',
      ),
      caption: '负责人 · 小林',
    );
    await kb.searchNotes(property: owner);
    expect(
      h.container.read(kbProvider).searchHits.single.note.relPath,
      file.relPath,
    );
    await kb.searchNotes(text: '小林', clearProperty: true);
    expect(h.container.read(kbProvider).searchHits, isEmpty);
    await store({'owner': null});
    await kb.searchNotes(text: '', property: owner);
    expect(h.container.read(kbProvider).searchHits, isEmpty);
  });
}
