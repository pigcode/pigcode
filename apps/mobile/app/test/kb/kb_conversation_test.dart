import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/kb/kb_distill_sheet.dart';
import 'package:pigcode_mobile/features/kb/kb_mention_picker.dart';
import 'package:pigcode_mobile/features/sidebar/new_thread_sheet.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../helpers/test_fixtures.dart';
import 'kb_fake_host.dart';
import 'kb_widget_harness.dart';

final fixture =
    jsonDecode(
          File(
            '../../../fixtures/kb_conversations/turn.json',
          ).readAsStringSync(),
        )
        as Map<String, dynamic>;
Finder keyed(String key) => find.byKey(ValueKey<String>(key));

Future<void> pumpSheet(
  WidgetTester tester,
  ProviderContainer container,
  Widget sheet,
) async {
  tester.view.devicePixelRatio = 1;
  tester.view.physicalSize = const Size(390, 844);
  addTearDown(tester.view.reset);
  await tester.pumpWidget(
    UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: PigcodeTheme.light(),
        home: Scaffold(body: sheet),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('手选的来源在切库和模板回执乱序时不被覆盖', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    final transport = h.latestTransport();
    final requests = <RpcRequest>[];
    final replies = <void Function()>[];
    var partial = true;
    transport.onRequest = (req, t) {
      if (req.method != RpcMethods.kbDistillPreview) {
        h.server.handleRequest(req, t);
        return;
      }
      final p = KbDistillPreviewParams.fromJson(
        req.params! as Map<String, Object?>,
      );
      requests.add(req);
      final n = requests.length;
      final incomplete = partial && !p.fullText;
      void reply() => t.respondSuccess(
        req.id,
        KbDistillPreviewResult(
          draft: KbDistillDraft(
            kbId: p.kbId,
            properties: const {},
            tags: const [],
            suggestedRelPath: 'notes/$n.md',
            title: '第 $n 版',
            body: '摘录 $n · ${p.kbId} · ${fixture["correction"]}',
            source: KbNoteSource(
              hostId: h.hostId,
              threadId: p.threadId,
              runId: p.runId,
              selectedSeq: p.selectedSeq,
              finalSeq: 33,
              partial: incomplete,
            ),
            extraction: KbDistillExtraction(
              omittedItems: 0,
              truncatedItems: incomplete ? 1 : 0,
              appliedTemplate: p.templateSlug,
            ),
          ),
        ).toJson(),
      );
      if (n == 2) {
        replies.add(reply);
      } else {
        reply();
      }
    };
    await pumpSheet(
      tester,
      h.container,
      const KbDistillSheet(
        threadId: 'thread',
        runId: 'run',
        selectedSeq: 33,
        answers: {2: '初判', 33: '复测'},
      ),
    );
    expect(keyed('kb-distill-full'), findsOneWidget);
    expect(
      tester.widget<FilledButton>(keyed('kb-distill-commit-button')).onPressed,
      isNull,
    );
    final body = keyed('kb-distill-body-input');
    TextEditingController controller(String key) =>
        tester.widget<TextField>(keyed(key)).controller!;
    final manual = fixture['manualEdit'] as String;
    await tester.enterText(body, manual);
    controller('kb-distill-title-input').text = '自定标题';
    controller('kb-distill-relpath-input').text = '我的/结果.md';
    await tester.ensureVisible(keyed('kb-distill-full'));
    await tester.tap(keyed('kb-distill-full'));
    await tester.pump();
    expect(replies, hasLength(1));
    expect(controller('kb-distill-body-input').text, manual);
    partial = false;
    await tester.ensureVisible(keyed('kb-distill-answer'));
    await tester.tap(keyed('kb-distill-answer'));
    await tester.pump(const Duration(milliseconds: 400));
    await tester.tap(find.textContaining('初判').last);
    await tester.pumpAndSettle();
    replies.single();
    await tester.pumpAndSettle();
    expect(controller('kb-distill-body-input').text, manual);
    expect(controller('kb-distill-title-input').text, '自定标题');
    expect(controller('kb-distill-relpath-input').text, '我的/结果.md');
    await tester.ensureVisible(keyed('kb-distill-review'));
    await tester.tap(keyed('kb-distill-review'));
    await tester.pumpAndSettle();
    expect(find.textContaining('摘录 3'), findsOneWidget);
    await tester.tap(find.text('保留我的编辑'));
    await tester.pumpAndSettle();
    await tester.ensureVisible(keyed('kb-distill-kb-dropdown'));
    await tester.tap(keyed('kb-distill-kb-dropdown'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('产品规格库').last);
    await tester.pumpAndSettle();
    expect(controller('kb-distill-body-input').text, manual);
    expect(controller('kb-distill-relpath-input').text, '我的/结果.md');
    await tester.ensureVisible(keyed('kb-distill-confirm'));
    await tester.tap(keyed('kb-distill-confirm'));
    await tester.pumpAndSettle();
    await tester.tap(keyed('kb-distill-commit-button'));
    await tester.pumpAndSettle();
    final commit = KbDistillCommitParams.fromJson(
      transport.sentRequests
              .lastWhere((r) => r.method == RpcMethods.kbDistillCommit)
              .params!
          as Map<String, Object?>,
    );
    expect(commit.kbId, 'kb_docs');
    expect(commit.source.selectedSeq, 2);
    expect(commit.body, manual);
    expect(commit.relPath, '我的/结果.md');
  });

  testWidgets('手机切换候选库时不改变工作区，保留同名笔记的主机、库、标识与内容摘要', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    final server = h.server;
    final path = fixture['path'] as String;
    final second = server.kbs[1];
    server.kbs[1] = KbSummary.fromJson({
      ...second.toJson(),
      'globalEnabled': true,
    });
    for (final id in ['kb_arch', 'kb_docs']) {
      server.notesByKb[id]![path] = FakeKbNoteRecord(
        kbId: id,
        relPath: path,
        title: '部署 说明',
        rawContent: id,
      );
    }
    await h.container.read(kbProvider.notifier).refreshKbs();
    final selected = <KbMentionRef>[];
    await pumpSheet(
      tester,
      h.container,
      Builder(
        builder: (ctx) => TextButton(
          onPressed: () async {
            final item = await showKbMentionPickerSheet(
              ctx,
              hostId: h.hostId,
              projectId: 'proj',
            );
            if (item != null) selected.add(item);
          },
          child: const Text('选择'),
        ),
      ),
    );
    for (final id in ['kb_arch', 'kb_docs']) {
      await tester.tap(find.text('选择'));
      await tester.pumpAndSettle();
      if (id == 'kb_docs') {
        await tester.tap(keyed('kb-mention-library'));
        await tester.pumpAndSettle();
        await tester.tap(find.textContaining('产品规格库').last);
        await tester.pumpAndSettle();
      }
      await tester.tap(find.text('部署 说明').last);
      await tester.pumpAndSettle();
      expect(selected.last.toWire().hostId, h.hostId);
      expect(selected.last.toWire().kbId, id);
      expect(selected.last.toWire().contentSha256, kbSha256Utf8(id));
      expect(h.container.read(kbProvider).activeKbId, 'kb_arch');
    }
    expect(selected.map((s) => s.uniqueKey).toSet(), hasLength(2));
    expect(kbTurnCaption('比较', selected), contains('产品规格库'));
  });

  testWidgets('切库后新会话仍引用原笔记，旧主机拒绝时保留文字与引用供重试', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    final kb = h.container.read(kbProvider.notifier);
    h.server.kbs[1] = KbSummary.fromJson({
      ...h.server.kbs[1].toJson(),
      'globalEnabled': true,
    });
    await kb.refreshKbs();
    await kb.selectKb('kb_docs');
    final path = fixture['path'] as String;
    kb.stageThreadMention(
      KbMentionRef.note(
        kbId: 'kb_docs',
        relPath: path,
        noteKey: 'path:$path',
        contentSha256: kbSha256Utf8('乙'),
      ),
    );
    await kb.selectKb('kb_arch');
    final sent = <ThreadCreateParams>[];
    var legacy = true;
    h.latestTransport().onRequest = (req, t) {
      switch (req.method) {
        case RpcMethods.projectList:
          t.respondSuccess(
            req.id,
            ProjectListResult(
              projects: [buildTestProject(id: 'proj', name: '发布手册')],
            ).toJson(),
          );
        case RpcMethods.threadDraftOptions:
          t.respondSuccess(req.id, buildTestDraftOptions().toJson());
        case RpcMethods.kbList when legacy:
          t.respondSuccess(req.id, {'kbs': <Object?>[]});
        case RpcMethods.threadCreate:
          final p = ThreadCreateParams.fromJson(
            req.params! as Map<String, Object?>,
          );
          sent.add(p);
          t.respondSuccess(
            req.id,
            ThreadCreateResult(
              runId: 'run',
              receipt: CommandReceipt(
                commandId: p.commandId,
                createdAt: '2026-12-16',
                result: const {},
              ),
              thread: buildTestThread(
                id: 'thread',
                hostId: h.hostId,
                projectId: 'proj',
                title: '核对手册',
              ),
            ).toJson(),
          );
        default:
          h.server.handleRequest(req, t);
      }
    };
    await h.container.read(sidebarProvider.notifier).refresh();
    await pumpSheet(
      tester,
      h.container,
      Builder(
        builder: (context) => TextButton(
          onPressed: () => showModalBottomSheet<ThreadCreateResult>(
            context: context,
            isScrollControlled: true,
            builder: (_) => const NewThreadSheet(initialProjectId: 'proj'),
          ),
          child: const Text('打开会话'),
        ),
      ),
    );
    await tester.tap(find.text('打开会话'));
    await tester.pumpAndSettle();
    final input = keyed('new-thread-prompt-input');
    final submit = keyed('new-thread-submit-button');
    await tester.enterText(input, '帮我核对');
    await tester.pumpAndSettle();
    Future<void> send() async {
      await tester.ensureVisible(submit);
      await tester.pumpAndSettle();
      await tester.tap(submit.hitTestable());
      await tester.pumpAndSettle();
    }

    await send();
    expect(sent, isEmpty);
    expect(find.textContaining('升级主机'), findsOneWidget);
    expect(find.text('帮我核对'), findsOneWidget);
    expect(h.container.read(kbProvider).stagedThreadMentions, hasLength(1));
    legacy = false;
    await send();
    expect(sent.single.text, contains('帮我核对'));
    final bound = sent.single.kbRefs.single;
    expect(bound.hostId, h.hostId);
    expect(bound.kbId, 'kb_docs');
    expect(bound.value, path);
    expect(bound.contentSha256, kbSha256Utf8('乙'));
    expect(h.container.read(kbProvider).activeKbId, 'kb_arch');
    expect(h.container.read(kbProvider).stagedThreadMentions, isEmpty);
  });

  testWidgets('预览刷新不影响正在选词的字段，冲突后保留正文并允许改名重试', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    final rpc = h.latestTransport();
    var saves = 0;
    rpc.onRequest = (req, t) {
      if (req.method == RpcMethods.kbDistillCommit && saves++ == 0) {
        t.respondFailure(
          req.id,
          code: ErrorCode.conflict,
          message: '此路径已有文件，请更换文件名后重试。',
        );
        return;
      }
      h.server.handleRequest(req, t);
    };
    await pumpSheet(
      tester,
      h.container,
      const KbDistillSheet(threadId: 'test', runId: 'run', defaultTitle: '验收'),
    );
    final input = tester
        .widget<TextField>(keyed('kb-distill-body-input'))
        .controller!;
    final path = tester
        .widget<TextField>(keyed('kb-distill-relpath-input'))
        .controller!;
    final old = input.text;
    input.value = TextEditingValue(
      text: old,
      composing: const TextRange(start: 0, end: 1),
    );
    await tester.tap(keyed('kb-distill-refresh-preview'));
    await tester.pumpAndSettle();
    expect(input.value.composing, const TextRange(start: 0, end: 1));
    await tester.tap(keyed('kb-distill-commit-button'));
    await tester.pumpAndSettle();
    expect(saves, 0);
    input.text = '新的中文输入';
    await tester.tap(keyed('kb-distill-commit-button'));
    await tester.pumpAndSettle();
    expect(saves, 1);
    expect(input.text, '新的中文输入');
    expect(find.textContaining('更换文件名'), findsOneWidget);
    path.text = '归档/恢复.md';
    await tester.tap(keyed('kb-distill-commit-button'));
    await tester.pumpAndSettle();
    expect(saves, 2);
    expect(h.server.notesByKb['kb_arch']!['归档/恢复.md']!.rawContent, '新的中文输入');
  });

  testWidgets('旧主机未核对指定回答时禁止保存，普通消息不受影响', (tester) async {
    final h = await createWidgetHarness();
    addTearDown(h.container.dispose);
    await pumpSheet(
      tester,
      h.container,
      const KbDistillSheet(threadId: 'test', runId: 'run', selectedSeq: 4),
    );
    expect(find.textContaining('升级主机'), findsOneWidget);
    expect(
      tester.widget<FilledButton>(keyed('kb-distill-commit-button')).onPressed,
      isNull,
    );
    expect(
      h.server.invokedMethods,
      isNot(contains(RpcMethods.kbDistillCommit)),
    );
  });
}
