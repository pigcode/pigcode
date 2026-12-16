import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/kb/kb_review_page.dart';
import 'package:pigcode_mobile/features/kb/kb_workspace_page.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import 'kb_fake_host.dart';
import 'kb_widget_harness.dart';

Finder by(String key) => find.byKey(ValueKey(key));
Future<void> tap(WidgetTester t, String key) async {
  final item = by(key);
  expect(item, findsOneWidget, reason: key);
  await t.ensureVisible(item);
  await t.pumpAndSettle();
  await t.tap(item.hitTestable());
  await t.pumpAndSettle();
}

const time = '2026-12-15T16:18:12Z';
const path = 'src/同步 文件.rs';

class ReviewLab {
  final writes = <KbReviewVerifyParams>[];
  final feedback = <KbReviewCaseParams>[];
  final cases = <KbReviewCase>[];
  final lists = <KbReviewListParams>[];
  bool multiple = false,
      changed = true,
      stale = false,
      removed = false,
      wrong = false,
      unsupported = false;
  late final KbManualTarget target;
  late final ProviderContainer container;
  late final FakeKbNoteRecord file;
  late final void Function() notifyReview;
  late final int Function() treeReads;
  Future<void> start(WidgetTester t, {bool search = false}) async {
    final h = await createWidgetHarness();
    container = h.container;
    addTearDown(container.dispose);
    t.view.devicePixelRatio = 1;
    t.view.physicalSize = const Size(360, 690);
    addTearDown(t.view.reset);
    file = FakeKbNoteRecord(
      kbId: 'kb_arch',
      relPath: '发布/离线恢复.md',
      title: '离线恢复',
      rawContent: '# 离线恢复\n\n保留原文。',
    );
    h.server.notesByKb['kb_arch']![file.relPath] = file;
    target = KbManualTarget(
      kbId: file.kbId,
      noteKey: file.noteKey,
      revision: file.toSummary().revision,
      relPath: file.relPath,
      contentSha256: file.toDetail().contentSha256,
    );
    treeReads = () =>
        h.server.invokedMethods.where((m) => m == RpcMethods.kbTree).length;
    notifyReview = () {
      final data = h.server.kbs.first.toJson();
      data['reviewCounts'] = [
        if (changed)
          const KbReviewCount(
            projectId: 'p1',
            pending: 1,
            openCases: 0,
          ).toJson(),
      ];
      h.server.kbs[0] = KbSummary.fromJson(data);
      h.latestTransport().deliverNotification(
        RpcNotifications.kbChanged,
        KbChangedParams(
          kbId: file.kbId,
          kind: KbChangeKind.updated,
          kb: h.server.kbs.first,
        ).toJson(),
      );
    };
    h.latestTransport().onRequest = (req, tx) {
      final data = req.params as Map<String, Object?>? ?? {};
      void respond(KbReviewScope scope, {String? focus}) {
        final v = writes.lastOrNull;
        final link = KbReviewLink(
          changeCount: changed ? 2 : 0,
          changedPaths: changed ? [path] : [],
          evidence: v?.evidence ?? '日志 27',
          noteKey: file.noteKey,
          paths: v?.paths ?? [path],
          relPath: file.relPath,
          sourceChanged: false,
          target: target,
          token: changed ? 'seen' : 'next',
          verifiedAt: time,
          version: v?.version ?? 'v2.4',
        );
        tx.respondSuccess(
          req.id,
          KbReviewResult(
            caseToken: 'all',
            cases: cases,
            links: removed ? [] : [link],
            openCases: cases.where((c) => c.resolvedAt == null).length,
            pending: changed && !removed ? 1 : 0,
            scope: wrong
                ? KbReviewScope(hostId: 'wrong', kbId: file.kbId)
                : scope,
            target: focus == null ? null : target,
            totalCases: cases.length,
            totalLinks: removed ? 0 : 1,
          ).toJson(),
        );
      }

      switch (req.method) {
        case RpcMethods.projectList:
          tx.respondSuccess(
            req.id,
            ProjectListResult(
              projects: [
                const ProjectSummary(createdAt: time, id: 'p1', name: '发布工程'),
                if (multiple)
                  const ProjectSummary(
                    createdAt: time,
                    id: 'p2',
                    name: '另一个工程',
                  ),
              ],
            ).toJson(),
          );
        case RpcMethods.kbReviewList:
          final p = KbReviewListParams.fromJson(data);
          lists.add(p);
          if (unsupported) {
            tx.respondFailure(
              req.id,
              code: ErrorCode.methodNotFound,
              message: 'unavailable',
            );
            return;
          }
          respond(p.scope, focus: p.noteKey);
        case RpcMethods.kbReviewFiles:
          final p = KbReviewFilesParams.fromJson(data);
          tx.respondSuccess(
            req.id,
            KbReviewFilesResult(
              scope: p.scope,
              paths: ['src/queue.rs'],
              more: false,
            ).toJson(),
          );
        case RpcMethods.kbReviewVerify:
          final p = KbReviewVerifyParams.fromJson(data);
          writes.add(p);
          if (stale) {
            tx.respondFailure(
              req.id,
              code: ErrorCode.conflict,
              message: '复核记录已变化，请刷新。',
            );
            return;
          }
          changed = false;
          removed = false;
          respond(p.scope);
        case RpcMethods.kbReviewRemove:
          final p = KbReviewRemoveParams.fromJson(data);
          expect(p.confirm, isTrue);
          removed = true;
          respond(p.scope);
        case RpcMethods.kbReviewCase:
          final p = KbReviewCaseParams.fromJson(data);
          feedback.add(p);
          if (p.action == KbReviewCaseAction.create) {
            cases.add(
              KbReviewCase(
                createdAt: time,
                id: p.id!,
                kind: p.kind!,
                label: p.label ?? '',
                token: 'a',
              ),
            );
          } else if (p.action == KbReviewCaseAction.clear) {
            expect(p.token, 'all');
            cases.clear();
          } else {
            final c = cases.removeAt(0);
            if (p.action != KbReviewCaseAction.delete) {
              cases.add(
                KbReviewCase(
                  createdAt: time,
                  id: c.id,
                  kind: c.kind,
                  label: c.label,
                  token: 'b',
                  resolvedAt: p.action == KbReviewCaseAction.resolve
                      ? time
                      : null,
                ),
              );
            }
          }
          respond(p.scope);
        case RpcMethods.kbNoteRead:
          tx.respondSuccess(
            req.id,
            KbNoteReadResult(note: file.toDetail()).toJson(),
          );
        default:
          h.server.handleRequest(req, tx);
      }
    };
    await container.read(sidebarProvider.notifier).refresh();
    await t.pumpWidget(
      UncontrolledProviderScope(
        container: container,
        child: MaterialApp(
          theme: PigcodeTheme.light(),
          home: const KbWorkspacePage(),
        ),
      ),
    );
    await t.pumpAndSettle();
    if (!search) await tap(t, 'kb-section-review');
  }
}

void main() {
  testWidgets('另一端的新提醒刷新列表但不重载目录，正在输入的依据不变', (t) async {
    final lab = ReviewLab()..changed = false;
    await lab.start(t);
    expect(find.text('暂无待复核笔记'), findsOneWidget);
    final before = lab.treeReads();
    lab.changed = true;
    lab.notifyReview();
    await t.pumpAndSettle();
    expect(find.text('1 篇待复核'), findsOneWidget);
    expect(lab.treeReads(), before);
    expect(lab.container.read(kbProvider).activeKb!.rootPath, isNull);
    await tap(t, 'kb-review-link-0');
    await t.enterText(by('kb-review-evidence'), '核对中');
    lab.changed = false;
    lab.notifyReview();
    await t.pumpAndSettle();
    expect(find.text('核对中'), findsOneWidget);
    expect(lab.writes, isEmpty);
  });

  testWidgets('从笔记进入多个可用项目时，由用户明确选择项目，其他项目提醒不能代选', (t) async {
    final lab = ReviewLab()..multiple = true;
    await lab.start(t, search: true);
    final kb = lab.container.read(kbProvider).activeKb!;
    final data = kb.toJson()
      ..['reviewCounts'] = [
        const KbReviewCount(pending: 1, openCases: 0, projectId: 'p1').toJson(),
      ];
    final context = t.element(by('kb-section-review'));
    unawaited(
      KbReviewPage.open(
        context,
        KbSummary.fromJson(data),
        noteKey: lab.target.noteKey,
      ),
    );
    await t.pumpAndSettle();
    expect(lab.lists, isEmpty);
    expect(by('kb-review-verify'), findsNothing);
    await tap(t, 'kb-review-project-global');
    await t.tap(find.text('另一个工程').last);
    await t.pumpAndSettle();
    expect(lab.lists.single.scope.projectId, 'p2');
    expect(lab.lists.single.noteKey, lab.target.noteKey);
    expect(by('kb-review-verify'), findsOneWidget);
  });

  testWidgets('回原文核对后返回，未提交的验证内容保持不变', (t) async {
    final lab = ReviewLab();
    await lab.start(t);
    await tap(t, 'kb-review-link-0');
    await t.enterText(by('kb-review-version'), 'v2.6');
    await tap(t, 'kb-review-open');
    expect(
      lab.container.read(kbProvider).activeTab?.note.summary.noteKey,
      lab.target.noteKey,
    );
    await tap(t, 'kb-editor-back');
    expect(find.text('v2.6'), findsOneWidget);
    expect(lab.writes, isEmpty);
  });
  testWidgets('主机返回不同范围时不展示文件或允许提交', (t) async {
    await (ReviewLab()..wrong = true).start(t);
    expect(find.textContaining('主机或项目已变化'), findsOneWidget);
    expect(by('kb-review-link-0'), findsNothing);
    expect(find.textContaining(path), findsNothing);
  });
  testWidgets('旧主机无需升级即可返回原来的知识库', (t) async {
    await (ReviewLab()..unsupported = true).start(t);
    expect(find.textContaining('请升级主机'), findsOneWidget);
    await t.pageBack();
    await t.pumpAndSettle();
    expect(by('kb-section-ask'), findsOneWidget);
  });

  testWidgets('项目复核，手动添加文件后明确确认，清除提醒再解除关联', (t) async {
    final lab = ReviewLab();
    await lab.start(t);
    expect(lab.lists.first.scope.projectId, 'p1');
    expect(find.textContaining('待复核'), findsWidgets);
    expect(lab.writes, isEmpty);
    await tap(t, 'kb-review-link-0');
    expect(find.textContaining(path), findsWidgets);
    await t.enterText(by('kb-review-version'), 'v2.5');
    await t.enterText(by('kb-review-file-query'), 'queue');
    await tap(t, 'kb-review-files');
    await tap(t, 'kb-review-pick-0');
    expect(lab.writes, isEmpty);
    await tap(t, 'kb-review-verify');
    final sent = lab.writes.single;
    expect(sent.expectedToken, 'seen');
    expect(sent.version, 'v2.5');
    expect(sent.target, lab.target);
    expect(sent.paths, containsAll([path, 'src/queue.rs']));
    expect(sent.confirm, isTrue);
    expect(find.textContaining('v2.5'), findsWidgets);
    await tap(t, 'kb-review-link-0');
    await tap(t, 'kb-review-remove');
    expect(lab.removed, isFalse);
    await tap(t, 'kb-review-confirm');
    expect(lab.removed, isTrue);
    expect(t.takeException(), isNull);
  });
  testWidgets('遇到过期的确认仍能看到未提交的依据，刷新前不覆盖', (t) async {
    final lab = ReviewLab()..stale = true;
    await lab.start(t);
    await tap(t, 'kb-review-link-0');
    await t.enterText(by('kb-review-evidence'), '复测草稿');
    await tap(t, 'kb-review-verify');
    expect(find.textContaining('已变化'), findsWidgets);
    expect(find.text('复测草稿'), findsOneWidget);
    expect(lab.writes.length, 1);
  });
  testWidgets('搜索空结果主动标记，默认不复制搜索词。可处理、重开和清空', (t) async {
    final lab = ReviewLab();
    await lab.start(t, search: true);
    await tap(t, 'kb-browser-search-button');
    await t.enterText(by('kb-search-input'), '机密查询词42');
    await t.pump(const Duration(milliseconds: 310));
    await t.pumpAndSettle();
    await tap(t, 'kb-review-no-result');
    expect(lab.feedback, isEmpty);
    await tap(t, 'kb-review-submit-case');
    final created = lab.feedback.single;
    expect(created.kind, KbReviewCategory.noResult);
    expect(created.toJson().toString(), isNot(contains('机密查询词42')));
    expect(created.target, isNull);
    await tap(t, 'kb-review-resolve-0');
    await tap(t, 'kb-review-reopen-0');
    await tap(t, 'kb-review-clear');
    expect(lab.cases, isNotEmpty);
    await tap(t, 'kb-review-confirm');
    expect(lab.cases, isEmpty);
    expect(t.takeException(), isNull);
  });
}
