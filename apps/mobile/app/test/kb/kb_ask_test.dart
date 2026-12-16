import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/app/theme.dart';
import 'package:pigcode_mobile/features/kb/kb_workspace_page.dart';
import 'package:pigcode_mobile/features/kb_poc/document_model.dart';
import 'package:pigcode_mobile/state/providers.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import 'kb_fake_host.dart';
import 'kb_widget_harness.dart';

Finder by(String key) => find.byKey(ValueKey(key));
Future<void> tap(WidgetTester tester, String key) async {
  final element = by(key);
  expect(element, findsOneWidget, reason: key);
  await tester.ensureVisible(element);
  await tester.pumpAndSettle();
  await tester.tap(element.hitTestable());
  await tester.pumpAndSettle();
}

const question = '离线草稿何时同步？';
const quote = '连接原主机后，再同步离线草稿。';
const fileName = 'engineering/离线恢复.md';

class Lab {
  final List<KbAskAnswerParams> answers = [];
  final List<KbAskPrepareParams> requests = [];
  final List<String> released = [];
  final List<void Function()> deferred = [];
  var pending = false,
      ready = true,
      changed = false,
      forge = false,
      clipped = false,
      delay = false,
      unavailable = false;
  late ProviderContainer container;
  late String host;
  KbAskModel get model => KbAskModel(
    downloadedBytes: 1,
    totalBytes: 1,
    message: ready ? '就绪' : '需要安装',
    name: '本地测试模型',
    state: ready ? KbAskModelState.ready : KbAskModelState.missing,
  );

  Future<void> launch(WidgetTester t, {bool search = false}) async {
    final h = await createWidgetHarness();
    host = h.hostId;
    container = h.container;
    addTearDown(container.dispose);
    t.view.devicePixelRatio = 1;
    t.view.physicalSize = const Size(390, 844);
    addTearDown(t.view.reset);
    final file = FakeKbNoteRecord(
      kbId: 'kb_arch',
      relPath: fileName,
      title: '离线恢复',
      rawContent: '# 连接\n\n${'背景信息\n\n' * 60}## 本地草稿\n\n$quote\n\n另一段',
    );
    h.server.notesByKb['kb_arch']![fileName] = file;
    final block = DocumentBuffer.fromMarkdown(
      file.rawContent,
    ).blocks.indexWhere((b) => b.source == quote);
    final source = KbAskSource(
      sourceId: 'source',
      kbName: '测试资料',
      excerpt: quote,
      version: 'v1',
      review: pending
          ? const KbReviewHint(
              version: 'v2.4',
              pending: true,
              sourceChanged: false,
              token: 'seen',
            )
          : null,
      hit: KbSearchHit(
        kbId: 'kb_arch',
        note: file.toSummary(),
        score: 18,
        snippet: '同步离线草稿',
        matchedAnchor: '^restore',
        passage: KbSearchPassage(
          blockIndex: block,
          blockSha256: kbSha256Utf8(quote),
          headings: const ['连接', '本地草稿'],
        ),
      ),
    );
    final second = KbAskSource(
      sourceId: 'another',
      truncated: clipped,
      kbName: '测试资料',
      excerpt: '旧版需手动操作',
      hit: source.hit,
      version: 'v0',
    );
    h.latestTransport().onRequest = (req, transport) {
      final params = req.params;
      Map<String, Object?> data() => params! as Map<String, Object?>;
      switch (req.method) {
        case RpcMethods.kbAskStatus:
          transport.respondSuccess(req.id, model.toJson());
        case RpcMethods.kbAskPrepare:
          final p = KbAskPrepareParams.fromJson(data());
          requests.add(p);
          transport.respondSuccess(
            req.id,
            KbAskPreview(
              askId: 'p-${requests.length}',
              model: model,
              notice: '先核对原文',
              question: p.question,
              scope: p.scope,
              sources: [source, second],
            ).toJson(),
          );
        case RpcMethods.kbAskAnswer:
          final p = KbAskAnswerParams.fromJson(data());
          answers.add(p);
          void reply() => transport.respondSuccess(
            req.id,
            KbAskResult(
              askId: p.askId,
              claims: [
                KbAskClaim(
                  sourceId: forge ? 'unknown' : 'source',
                  text: forge ? '虚构文字' : quote,
                ),
              ],
              notice: '已核对原文',
              status: KbAskStatus.answered,
              modelUsed: true,
            ).toJson(),
          );
          if (delay) {
            deferred.add(reply);
          } else {
            reply();
          }
        case RpcMethods.kbAskOpen:
          final p = KbAskOpenParams.fromJson(data());
          transport.respondSuccess(
            req.id,
            KbAskOpenResult(
              askId: p.askId,
              sourceId: p.sourceId,
              state: unavailable
                  ? KbAskSourceState.unavailable
                  : changed
                  ? KbAskSourceState.changed
                  : KbAskSourceState.current,
              note: changed ? null : file.toDetail(),
              notice: changed ? '原文已更新' : '',
              latest: changed
                  ? KbAskSource(
                      sourceId: 'source',
                      kbName: '测试资料',
                      excerpt: '新版需再次确认',
                      hit: source.hit,
                      version: 'v2',
                    )
                  : null,
            ).toJson(),
          );
        case RpcMethods.kbAskRelease:
          released.add(KbAskReleaseParams.fromJson(data()).askId);
          transport.respondSuccess(
            req.id,
            const KbAskReleaseResult(released: true).toJson(),
          );
        default:
          h.server.handleRequest(req, transport);
      }
    };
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
    if (search) {
      await tap(t, 'kb-browser-search-button');
      await t.enterText(by('kb-search-input'), question);
      await t.pump(const Duration(milliseconds: 300));
      await t.pumpAndSettle();
      await tap(t, 'kb-search-ask');
    } else {
      await tap(t, 'kb-section-ask');
      await t.enterText(by('kb-ask-input'), question);
      await t.pumpAndSettle();
    }
  }
}

void main() {
  testWidgets('问答显示上次验证版本，标记问题时不带入问句和回答', (t) async {
    final lab = Lab()..pending = true;
    await lab.launch(t);
    await tap(t, 'kb-ask-find');
    expect(find.textContaining('待复核 · 上次验证 v2.4'), findsOneWidget);
    await tap(t, 'kb-ask-report');
    expect(
      t.widget<ChoiceChip>(by('kb-review-kind-outdated')).selected,
      isTrue,
    );
    expect(
      t.widget<TextField>(by('kb-review-label')).controller!.text,
      isEmpty,
    );
    expect(lab.answers, isEmpty);
  });

  testWidgets('先查资料，取消勾选后只提交对应证据标识，点引用回原段并能返回问题', (t) async {
    final lab = Lab();
    await lab.launch(t, search: true);
    expect(lab.requests, isEmpty);
    expect(lab.answers, isEmpty);
    await tap(t, 'kb-ask-find');
    expect(lab.requests.single.question, question);
    expect(lab.requests.single.scope.hostId, lab.host);
    expect(lab.requests.single.scope.kbIds, ['kb_arch']);
    expect(lab.answers, isEmpty);
    await tap(t, 'kb-ask-toggle-2');
    await tap(t, 'kb-ask-generate');
    expect(lab.answers.single.sourceIds, ['source']);
    expect(find.text('原文摘答'), findsOneWidget);
    await tap(t, 'kb-ask-cite-1');
    expect(lab.container.read(kbProvider).activeTab?.relPath, fileName);
    final scroll = find.descendant(
      of: by('kb-editor-scroll-kb_arch::$fileName'),
      matching: find.byType(Scrollable),
    );
    expect(
      t.state<ScrollableState>(scroll.first).position.pixels,
      greaterThan(500),
    );
    await tap(t, 'kb-editor-back');
    expect(by('kb-ask-answer'), findsOneWidget);
    expect(t.widget<TextField>(by('kb-ask-input')).controller!.text, question);
    await t.pageBack();
    await t.pumpAndSettle();
    expect(lab.released, contains('p-1'));
  });

  testWidgets('长段落节选可打开核对，不提交给模型', (t) async {
    final lab = Lab()..clipped = true;
    await lab.launch(t);
    await tap(t, 'kb-ask-find');
    expect(find.textContaining('长段落节选'), findsOneWidget);
    final clipped = t.widget<Checkbox>(by('kb-ask-toggle-2'));
    expect(clipped.value, isFalse);
    expect(clipped.onChanged, isNull);
    expect(by('kb-ask-open-2'), findsOneWidget);
    await tap(t, 'kb-ask-generate');
    expect(lab.answers.single.sourceIds, ['source']);
  });

  testWidgets('原文有变化时显示前后版本，不直接打开新位置', (t) async {
    final lab = Lab()..changed = true;
    await lab.launch(t);
    await tap(t, 'kb-ask-find');
    await tap(t, 'kb-ask-open-1');
    expect(find.text('原文已更新'), findsOneWidget);
    expect(find.text('新版需再次确认'), findsOneWidget);
    expect(by('kb-editor-back'), findsNothing);
    expect(by('kb-ask-generate'), findsNothing);
  });

  testWidgets('旧回答迟到、取消和错误引用都不能替换当前问题', (t) async {
    final lab = Lab()..delay = true;
    await lab.launch(t);
    await tap(t, 'kb-ask-find');
    await tap(t, 'kb-ask-generate');
    await tap(t, 'kb-ask-cancel');
    expect(lab.released, ['p-1']);
    await t.enterText(by('kb-ask-input'), '新的问题');
    await tap(t, 'kb-ask-find');
    lab.deferred.single();
    await t.pumpAndSettle();
    expect(by('kb-ask-answer'), findsNothing);
    lab.delay = false;
    lab.forge = true;
    await tap(t, 'kb-ask-generate');
    expect(find.text('虚构文字'), findsNothing);
    expect(find.textContaining('无法核对'), findsOneWidget);
  });

  testWidgets('模型缺失仍能查资料，不能让手机发起安装', (t) async {
    final lab = Lab()..ready = false;
    await lab.launch(t);
    await tap(t, 'kb-ask-find');
    expect(by('kb-ask-open-1'), findsOneWidget);
    expect(by('kb-ask-generate'), findsNothing);
    expect(lab.answers, isEmpty);
    expect(
      () => PigcodeKbRpcClient.assertMobileMethodAllowed(
        DesktopOnlyRpcMethods.kbAskInstall,
      ),
      throwsStateError,
    );
  });

  testWidgets('主机确认来源失效后隐藏旧答复和片段，保留问题', (t) async {
    final lab = Lab()..unavailable = true;
    await lab.launch(t);
    await tap(t, 'kb-ask-find');
    await tap(t, 'kb-ask-generate');
    await tap(t, 'kb-ask-cite-1');
    expect(find.textContaining('撤销访问'), findsOneWidget);
    expect(by('kb-ask-source-1'), findsNothing);
    expect(by('kb-ask-open-1'), findsNothing);
    expect(by('kb-ask-answer'), findsNothing);
    expect(t.widget<TextField>(by('kb-ask-input')).controller!.text, question);
    expect(lab.released, contains('p-1'));
  });
  testWidgets('超过十五分钟释放本次资料，用户可再次提问', (t) async {
    final lab = Lab();
    await lab.launch(t);
    await tap(t, 'kb-ask-find');
    await t.pump(const Duration(minutes: 16));
    await t.pumpAndSettle();
    expect(lab.released, ['p-1']);
    expect(by('kb-ask-generate'), findsNothing);
    await tap(t, 'kb-ask-find');
    expect(lab.requests, hasLength(2));
    await t.pageBack();
    await t.pumpAndSettle();
  });
}
