import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/kb/kb_distill_sheet.dart';
import 'package:pigcode_transport/pigcode_transport.dart';
import 'kb_fake_host.dart';
import 'kb_widget_harness.dart';

Finder by(String key) => find.byKey(ValueKey(key));
Future<void> tap(WidgetTester t, String key) async {
  expect(by(key), findsOneWidget, reason: key);
  await t.ensureVisible(by(key));
  await t.pumpAndSettle();
  await t.tap(by(key).hitTestable());
  await t.pumpAndSettle();
}

const conclusion = '重连后保留两台设备的修改。';
const library = 'kb_arch';
const path = '手册/部署.md';

class Lab {
  final commits = <KbManualCommitParams>[];
  final releases = <String>[];
  final previews = <KbManualReviewParams>[];
  final record = FakeKbNoteRecord(
    kbId: library,
    relPath: path,
    title: '部署',
    rawContent: '# 手机\n## 验收\n旧手机。\n# 桌面\n## 验收\n旧桌面。',
  );
  late ProviderContainer container;
  late String host;
  late KbNoteSource source;
  int generation = 0;
  bool conflict = false, lose = false, old = false;
  KbManualTarget get target => KbManualTarget(
    kbId: library,
    noteKey: record.noteKey,
    revision: record.revision,
    contentSha256: record.toSummary().contentSha256!,
    relPath: path,
  );
  Future<void> launch(WidgetTester t, {double width = 390}) async {
    final h = await createWidgetHarness();
    host = h.hostId;
    container = h.container;
    addTearDown(container.dispose);
    source = KbNoteSource(
      hostId: host,
      threadId: 'thread',
      runId: 'run',
      projectId: 'proj_1',
      partial: false,
      selectedSeq: 2,
      finalSeq: 5,
      itemSeqs: const [5, 2],
    );
    h.server.notesByKb[library]![path] = record;
    t.view.devicePixelRatio = 1;
    t.view.physicalSize = Size(width, 766);
    addTearDown(t.view.reset);
    h.latestTransport().onRequest = (req, r) {
      final args = req.params;
      Map<String, Object?> data() => args as Map<String, Object?>;
      void send(Map<String, Object?> value) => r.respondSuccess(req.id, value);
      switch (req.method) {
        case RpcMethods.kbDistillPreview:
          send(
            KbDistillPreviewResult(
              draft: KbDistillDraft(
                kbId: library,
                suggestedRelPath: '收件箱/新笔记.md',
                title: '验收',
                body: '## 本次运行最后回复\n\n$conclusion',
                properties: const {},
                source: source,
                extraction: const KbDistillExtraction(
                  omittedItems: 0,
                  truncatedItems: 0,
                ),
              ),
            ).toJson(),
          );
        case RpcMethods.kbManualTargets:
          if (old) {
            r.respondFailure(
              req.id,
              code: ErrorCode.methodNotFound,
              message: 'unknown',
            );
            return;
          }
          final p = KbManualTargetsParams.fromJson(data());
          expect(p.source, source);
          expect(p.kbId, library);
          send(
            KbManualTargetsResult(
              kbId: library,
              page: KbSearchResult(
                totalCount: 1,
                hits: [
                  KbSearchHit(
                    kbId: library,
                    note: record.toSummary(),
                    score: 1,
                    snippet: '断网重连',
                  ),
                ],
              ),
              recent: const [],
              excerpts: const [
                KbManualExcerpt(seq: 5, text: conclusion, truncated: false),
                KbManualExcerpt(seq: 2, text: '最初猜测', truncated: false),
              ],
              model: const KbAskModel(
                state: KbAskModelState.ready,
                name: '本地只读模型',
                message: '',
                downloadedBytes: 1,
                totalBytes: 1,
              ),
            ).toJson(),
          );
        case RpcMethods.kbManualOutline:
          send(
            KbManualOutline(
              target: target,
              sections: [
                const KbManualSection(
                  id: 'one',
                  headings: ['手机', '验收'],
                  line: 2,
                  context: '旧手机。',
                ),
                KbManualSection(
                  id: 'two-${record.revision}',
                  headings: const ['桌面', '验收'],
                  line: 5,
                  context: record.revision == 1 ? '旧桌面。' : '外部更新。',
                ),
              ],
            ).toJson(),
          );
        case RpcMethods.kbManualReview:
        case RpcMethods.kbManualRevert:
          final undo = req.method == RpcMethods.kbManualRevert;
          if (!undo) previews.add(KbManualReviewParams.fromJson(data()));
          final key = KbManualKey(
            hostId: host,
            kbId: library,
            threadId: 'thread',
            reviewId: 'review-${++generation}',
          );
          send(
            KbManualReview(
              key: key,
              target: target,
              action: undo ? KbManualAction.revert : previews.last.action,
              headings: const ['桌面', '验收'],
              line: 5,
              unifiedDiff: undo
                  ? '@@ -5 +5 @@\n-$conclusion\n+旧桌面。'
                  : '@@ -5 +5 @@\n-旧桌面。\n+${previews.last.body}',
              addedLines: 1,
              removedLines: 1,
            ).toJson(),
          );
        case RpcMethods.kbManualCommit:
          final p = KbManualCommitParams.fromJson(data());
          commits.add(p);
          if (conflict) {
            conflict = false;
            record.revision++;
            r.respondFailure(
              req.id,
              code: ErrorCode.conflict,
              message: '原文有变化',
            );
            return;
          }
          if (lose) {
            lose = false;
            r.respondFailure(
              req.id,
              code: ErrorCode.internalError,
              message: '未收到回执',
              retryable: true,
            );
            return;
          }
          final undo =
              commits.length > 1 &&
              p.key != commits.first.key &&
              commits.first.key.reviewId == 'review-1' &&
              record.rawContent.contains(conclusion);
          record.revision++;
          record.rawContent = undo ? '旧桌面。' : conclusion;
          send(
            KbManualCommitResult(
              receipt: KbManualReceipt(
                reviewId: p.key.reviewId,
                target: target,
                snapshotId: 'snap',
                source: source,
                action: undo ? KbManualAction.revert : previews.last.action,
                headings: const ['桌面', '验收'],
                line: 5,
                current: true,
                createdAt: '2026-12-12T08:00:00Z',
              ),
              replayed: commits.length > 1 && p.key == commits.first.key,
            ).toJson(),
          );
        case RpcMethods.kbManualRelease:
          releases.add(KbManualKey.fromJson(data()).reviewId);
          send(const KbManualReleaseResult(released: true).toJson());
        case RpcMethods.kbManualRefine:
          send(const KbManualRefineResult(excerpt: conclusion).toJson());
        case RpcMethods.kbDistillCommit:
          fail('手册更新不能调用新建接口');
        default:
          h.server.handleRequest(req, r);
      }
    };
    await t.pumpWidget(
      UncontrolledProviderScope(
        container: container,
        child: MaterialApp(
          theme: PigcodeTheme.light(),
          home: const Scaffold(
            body: KbDistillSheet(
              threadId: 'thread',
              runId: 'run',
              selectedSeq: 2,
            ),
          ),
        ),
      ),
    );
    await t.pumpAndSettle();
    await tap(t, 'kb-distill-update');
  }

  Future<void> edit(WidgetTester t) async {
    await tap(t, 'kb-manual-note-0');
    expect(find.textContaining('桌面 › 验收'), findsOneWidget);
    expect(find.textContaining('旧手机。'), findsOneWidget);
    await tap(t, 'kb-manual-section-1');
  }
}

void main() {
  testWidgets('从回执追溯原会话时检查所属主机和项目，不接受缺失来源', (t) async {
    final lab = Lab();
    await lab.launch(t);
    await lab.edit(t);
    await tap(t, 'kb-manual-review');
    await tap(t, 'kb-manual-commit');
    await tap(t, 'kb-manual-origin');
    expect(find.textContaining('来源会话已不可用'), findsOneWidget);
    expect(by('kb-manual-done'), findsOneWidget);
  });
  testWidgets('外部编辑后保留全部手工内容，必须重新选章并看到新差异才能确认', (t) async {
    final lab = Lab()..conflict = true;
    await lab.launch(t, width: 340);
    await lab.edit(t);
    await t.enterText(by('kb-manual-body'), '我的复测结果');
    await t.enterText(by('kb-manual-steps'), '重连，核对两个版本');
    await tap(t, 'kb-manual-review');
    await tap(t, 'kb-manual-commit');
    expect(find.textContaining('草稿已保留'), findsOneWidget);
    expect(by('kb-manual-commit'), findsNothing);
    expect(
      t.widget<TextField>(by('kb-manual-body')).controller!.text,
      '我的复测结果',
    );
    await tap(t, 'kb-manual-reload');
    expect(find.textContaining('外部更新。'), findsOneWidget);
    await tap(t, 'kb-manual-section-1');
    await tap(t, 'kb-manual-review');
    expect(lab.previews.last.sectionId, 'two-2');
    expect(lab.previews.last.verification, '重连，核对两个版本');
    expect(lab.commits, hasLength(1));
    await tap(t, 'kb-manual-commit');
    expect(
      lab.commits.first.key.reviewId,
      isNot(lab.commits.last.key.reviewId),
    );
  });
  testWidgets('丢失回执只能重试同一份确认，不能重新生成提交', (t) async {
    final lab = Lab()..lose = true;
    await lab.launch(t);
    await lab.edit(t);
    await tap(t, 'kb-manual-review');
    await tap(t, 'kb-manual-commit');
    expect(find.text('重试同一提交'), findsOneWidget);
    expect(by('kb-manual-body'), findsNothing);
    await tap(t, 'kb-manual-commit');
    expect(lab.commits, hasLength(2));
    expect(lab.commits.first, lab.commits.last);
    expect(lab.previews, hasLength(1));
    expect(find.text('手册已更新'), findsOneWidget);
  });
  testWidgets('返回编辑释放原差异，提炼后需要明确采用才能替换草稿', (t) async {
    final lab = Lab();
    await lab.launch(t);
    await lab.edit(t);
    const input = '上午复测。$conclusion';
    await t.enterText(by('kb-manual-body'), input);
    await tap(t, 'kb-manual-refine');
    expect(t.widget<TextField>(by('kb-manual-body')).controller!.text, input);
    await tap(t, 'kb-manual-use');
    expect(
      t.widget<TextField>(by('kb-manual-body')).controller!.text,
      conclusion,
    );
    await tap(t, 'kb-manual-review');
    await tap(t, 'kb-manual-back');
    expect(lab.releases, ['review-1']);
    expect(lab.commits, isEmpty);
    expect(
      t.widget<TextField>(by('kb-manual-body')).controller!.text,
      conclusion,
    );
  });
  testWidgets('旧主机只提示升级，回到原来的沉淀草稿', (t) async {
    final lab = Lab()..old = true;
    await lab.launch(t);
    expect(find.textContaining('升级主机'), findsOneWidget);
    await tap(t, 'kb-manual-back');
    expect(by('kb-distill-commit-button'), findsOneWidget);
    expect(lab.commits, isEmpty);
    expect(lab.previews, isEmpty);
  });
  testWidgets('选中同名章节，核对替换差异，确认后从回执再次核对并撤销', (t) async {
    final lab = Lab();
    await lab.launch(t);
    await lab.edit(t);
    expect(
      t.widget<TextField>(by('kb-manual-body')).controller!.text,
      conclusion,
    );
    await tap(t, 'kb-manual-replace');
    await t.enterText(by('kb-manual-version'), 'v2.4');
    await t.enterText(by('kb-manual-evidence'), '日志 27');
    await t.enterText(by('kb-manual-steps'), '断网并重连');
    await tap(t, 'kb-manual-review');
    final p = lab.previews.single;
    expect(p.sectionId, 'two-1');
    expect(p.action, KbManualAction.replace);
    expect([p.version, p.evidence, p.verification], ['v2.4', '日志 27', '断网并重连']);
    expect(lab.commits, isEmpty);
    expect(find.textContaining('旧桌面。'), findsWidgets);
    await tap(t, 'kb-manual-commit');
    expect(lab.commits.single.confirm, isTrue);
    await tap(t, 'kb-manual-revert');
    expect(lab.commits, hasLength(1));
    await tap(t, 'kb-manual-commit');
    expect(
      lab.commits.last.key.reviewId,
      isNot(lab.commits.first.key.reviewId),
    );
    expect(find.textContaining('已撤销'), findsWidgets);
  });
}
