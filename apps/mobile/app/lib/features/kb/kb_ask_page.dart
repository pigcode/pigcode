import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/providers.dart';
import 'kb_editor_view.dart';
import 'kb_review_page.dart';

/// An ephemeral reader. It never creates a coding thread or writes a draft.
class KbAskPage extends ConsumerStatefulWidget {
  const KbAskPage({
    super.key,
    required this.library,
    this.initialQuestion = '',
    this.initialFolder,
  });
  final KbSummary library;
  final String initialQuestion;
  final String? initialFolder;

  @override
  ConsumerState<KbAskPage> createState() => _KbAskPageState();
}

class _KbAskPageState extends ConsumerState<KbAskPage> {
  static const _library = 'library',
      _projectScope = 'project',
      _noteScope = 'note';
  final _scroll = ScrollController();
  late final TextEditingController _question;
  late final KbOpenTab? _original;
  ProjectId? _project;
  String _range = _library;
  KbAskModel? _model;
  KbAskPreview? _preview;
  KbAskResult? _answer;
  KbAskOpenResult? _review;
  KbRpcClient? _session;
  Timer? _expiry;
  final _excluded = <String>{};
  final _expanded = <String>{};
  String? _busy, _error;
  int _generation = 0;

  HostId get _host => widget.library.hostId;
  KbRpcClient? get _client => ref.read(kbProvider.notifier).askClient(_host);
  List<String> get _selected => [
    for (final s in _preview?.sources ?? const <KbAskSource>[])
      if (!s.truncated && !_excluded.contains(s.sourceId)) s.sourceId,
  ];

  @override
  void initState() {
    super.initState();
    _question = TextEditingController(text: widget.initialQuestion.trim());
    final file = ref.read(kbProvider).activeTab;
    _original = file != null && file.kbId == widget.library.id && !file.isDirty
        ? file
        : null;
    final kb = widget.library;
    if (!kb.globalEnabled && kb.mountedProjects.length == 1) {
      _project = kb.mountedProjects.single.projectId;
    }
    if (widget.initialFolder case final folder?) {
      if (folder.isNotEmpty) _range = 'folder/$folder';
    }
    unawaited(Future<void>.microtask(_status));
  }

  Future<void> _status() async {
    if (!mounted) return;
    final client = _client;
    if (client == null) return;
    try {
      final model = await client.askStatus();
      if (mounted && identical(client, _client)) setState(() => _model = model);
    } catch (_) {
      if (mounted && identical(client, _client)) {
        setState(() => _error = '此主机尚未提供独立问答，请升级主机或返回普通搜索。');
      }
    }
  }

  Future<void> _release(KbRpcClient client, String id) async {
    try {
      await client.askRelease(KbAskReleaseParams(askId: id));
    } catch (_) {
      // The host also expires abandoned snapshots after disconnection.
    }
  }

  void _reset() {
    ++_generation;
    _expiry?.cancel();
    _expiry = null;
    final last = _preview;
    final client = _session;
    if (last != null && client != null) unawaited(_release(client, last.askId));
    _preview = null;
    _session = null;
    _answer = null;
    _review = null;
    _busy = null;
    _error = null;
    _excluded.clear();
    _expanded.clear();
  }

  @override
  void dispose() {
    _reset();
    _question.dispose();
    _scroll.dispose();
    super.dispose();
  }

  KbAskScope? _scope(KbState state) {
    final id = widget.library.id;
    final ids = _range == _projectScope
        ? [
            if (_project != null)
              for (final k in state.kbs)
                if (state.canMention(k.id, _host, _project)) k.id,
          ]
        : [if (state.canMention(id, _host, _project)) id];
    if (ids.isEmpty) return null;
    final note = _range == _noteScope ? _original : null;
    if (_range == _noteScope && note == null) return null;
    return KbAskScope(
      hostId: _host,
      projectId: _project,
      kbIds: ids,
      noteKey: note?.note.summary.noteKey,
      contentSha256: note?.note.contentSha256,
      folderPrefix: _range.startsWith('folder/') ? _range.substring(7) : null,
    );
  }

  bool _valid(KbRpcClient client, int ticket) =>
      mounted && ticket == _generation && identical(_client, client);
  void _goTop() {
    if (_scroll.hasClients) _scroll.jumpTo(0);
  }

  void _fail(KbRpcClient client, int ticket, Object error) {
    if (_valid(client, ticket)) {
      setState(() {
        _busy = null;
        _error = describeError(error);
      });
      _goTop();
    }
  }

  Future<void> _prepare() async {
    if (!_question.value.composing.isCollapsed) return;
    FocusScope.of(context).unfocus();
    final question = _question.text.trim();
    final client = _client;
    final scope = _scope(ref.read(kbProvider));
    if (client == null || scope == null) return;
    if (question.isEmpty || question.runes.length > 240) {
      setState(() => _error = '请输入 1 至 240 字的问题。');
      return;
    }
    setState(() {
      _reset();
      _busy = '正在查找资料…';
    });
    final ticket = _generation;
    try {
      final response = await client.askPrepare(
        KbAskPrepareParams(question: question, scope: scope),
      );
      if (!_valid(client, ticket)) {
        unawaited(_release(client, response.askId));
        return;
      }
      final state = ref.read(kbProvider);
      if (response.scope != scope ||
          response.question != question ||
          response.sources.any(
            (s) =>
                !scope.kbIds.contains(s.hit.kbId) ||
                !state.canMention(s.hit.kbId, _host, _project),
          )) {
        unawaited(_release(client, response.askId));
        throw StateError('本次资料与所选范围不一致，请重新查找。');
      }
      setState(() {
        _session = client;
        _preview = response;
        _model = response.model;
        _busy = null;
        _expiry = Timer(const Duration(minutes: 15), () {
          if (mounted && _preview?.askId == response.askId) {
            setState(() {
              _reset();
              _error = '问答资料已过期，问题已保留，请重新查找。';
            });
          }
        });
      });
      _goTop();
    } catch (e) {
      _fail(client, ticket, e);
    }
  }

  Future<void> _generate() async {
    final p = _preview;
    final client = _session;
    if (p == null ||
        client == null ||
        _busy != null ||
        !identical(client, _client) ||
        _model?.state != KbAskModelState.ready ||
        _selected.isEmpty ||
        p.question != _question.text.trim() ||
        !_question.value.composing.isCollapsed) {
      return;
    }
    final selected = _selected;
    final ticket = ++_generation;
    setState(() {
      _busy = '主机正在阅读所选资料…';
      _answer = null;
      _review = null;
      _error = null;
    });
    try {
      final answer = await client.askAnswer(
        KbAskAnswerParams(askId: p.askId, sourceIds: selected),
      );
      if (!_valid(client, ticket)) return;
      if (answer.askId != p.askId ||
          (answer.status == KbAskStatus.answered && answer.claims.isEmpty) ||
          answer.claims.any(
            (c) =>
                !selected.contains(c.sourceId) ||
                !p.sources.any(
                  (s) => s.sourceId == c.sourceId && s.excerpt.contains(c.text),
                ),
          )) {
        throw StateError('主机返回的引用无法核对，请重新查找。');
      }
      setState(() {
        _answer = answer;
        _busy = null;
      });
      _goTop();
    } catch (e) {
      _fail(client, ticket, e);
    }
  }

  Future<void> _open(KbAskSource source) async {
    final p = _preview;
    final client = _session;
    if (p == null ||
        client == null ||
        !identical(client, _client) ||
        _busy != null) {
      return;
    }
    final ticket = ++_generation;
    setState(() {
      _error = null;
      _busy = '正在核对原文…';
    });
    try {
      final result = await client.askOpen(
        KbAskOpenParams(askId: p.askId, sourceId: source.sourceId),
      );
      if (!_valid(client, ticket)) return;
      if (result.askId != p.askId || result.sourceId != source.sourceId) {
        throw StateError('引用与本次问答不匹配。');
      }
      final note = result.note;
      if (result.state == KbAskSourceState.unavailable ||
          result.state == KbAskSourceState.unknown) {
        setState(() {
          _reset();
          _error = '原文不可用或已撤销访问，请重新查找资料。';
        });
        _goTop();
        return;
      }
      if (result.state != KbAskSourceState.current || note == null) {
        setState(() {
          _busy = null;
          _review = result;
          _expanded.add(source.sourceId);
        });
        _goTop();
        return;
      }
      final tab = await ref
          .read(kbProvider.notifier)
          .openAskCitation(source, note, p.scope, client);
      if (!_valid(client, ticket)) return;
      if (tab == null) {
        throw StateError('原文已变化或有未保存的修改，请重新核对。');
      }
      setState(() {
        _busy = null;
      });
      if (!mounted) return;
      await Navigator.of(
        context,
      ).push<void>(MaterialPageRoute(builder: (_) => const KbNoteEditorPage()));
    } catch (e) {
      _fail(client, ticket, e);
    }
  }

  Future<void> _report(KbAskPreview p) async {
    final hits = p.sources.where(
      (s) => s.hit.kbId == widget.library.id && _selected.contains(s.sourceId),
    );
    final n = hits.length == 1 ? hits.single.hit.note : null;
    await KbReviewPage.open(
      context,
      widget.library,
      projectId: p.scope.projectId,
      report: p.sources.isEmpty || _answer?.status == KbAskStatus.insufficient
          ? KbReviewCategory.noResult
          : hits.any((s) => s.review?.pending == true)
          ? KbReviewCategory.outdated
          : KbReviewCategory.incorrect,
      caseTarget: n?.contentSha256 == null
          ? null
          : KbManualTarget(
              kbId: widget.library.id,
              noteKey: n!.noteKey,
              relPath: n.relPath,
              revision: n.revision,
              contentSha256: n.contentSha256!,
            ),
    );
  }

  String _sourceTitle(KbAskSource s) =>
      [s.hit.note.title, ...?s.hit.passage?.headings].join(' › ');
  String _info(KbAskSource s) => [
    s.kbName,
    s.hit.note.relPath,
    ?s.version,
    '修订 ${s.hit.note.revision}',
    if (s.truncated) '长段落节选',
  ].join(' · ');
  Widget _source(KbAskSource s, int n, PigcodeColors c) {
    final selected = !s.truncated && !_excluded.contains(s.sourceId);
    final expanded = _expanded.contains(s.sourceId);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Row(
          children: [
            Checkbox(
              key: ValueKey('kb-ask-toggle-$n'),
              value: selected,
              semanticLabel: s.truncated ? '资料 $n 为长段落节选，仅供查看' : '选择资料 $n',
              onChanged: !s.truncated && _busy == null
                  ? (_) => setState(() {
                      if (!_excluded.remove(s.sourceId)) {
                        _excluded.add(s.sourceId);
                      }
                      _answer = null;
                      _review = null;
                    })
                  : null,
            ),
            Expanded(
              child: InkWell(
                key: ValueKey('kb-ask-expand-$n'),
                onTap: () => setState(() {
                  if (!_expanded.remove(s.sourceId)) _expanded.add(s.sourceId);
                }),
                child: Row(
                  children: [
                    Expanded(
                      child: Text(
                        '$n  ${_sourceTitle(s)}',
                        maxLines: 2,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(fontWeight: FontWeight.w600),
                      ),
                    ),
                    Icon(
                      expanded ? Icons.expand_less : Icons.expand_more,
                      size: 18,
                    ),
                  ],
                ),
              ),
            ),
            TextButton(
              key: ValueKey('kb-ask-open-$n'),
              onPressed: _busy == null ? () => _open(s) : null,
              child: const Text('原文'),
            ),
          ],
        ),
        Text(_info(s), style: TextStyle(fontSize: 12, color: c.textMuted)),
        if (s.review case final hint?)
          Text(
            kbReviewHint(hint),
            key: ValueKey('kb-ask-review-$n'),
            style: TextStyle(
              fontSize: 13,
              color: hint.pending || hint.sourceChanged ? c.warning : c.success,
            ),
          ),
        const SizedBox(height: 5),
        Text(
          expanded ? s.excerpt : s.hit.snippet ?? s.excerpt,
          style: TextStyle(color: c.textSecondary, height: 1.55),
          maxLines: expanded ? null : 3,
          overflow: expanded ? null : TextOverflow.ellipsis,
        ),
        const SizedBox(height: 12),
        const PigcodeHairline(),
      ],
    );
  }

  Widget _answerView(
    KbAskResult result,
    KbAskPreview preview,
    PigcodeColors c,
  ) {
    final title = switch (result.status) {
      KbAskStatus.answered => '原文摘答',
      KbAskStatus.insufficient => '资料不足',
      KbAskStatus.conflict => '资料冲突',
      _ => '请核对资料',
    };
    return Container(
      key: const ValueKey('kb-ask-answer'),
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: c.field,
        borderRadius: BorderRadius.circular(12),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(
            title,
            style: TextStyle(
              fontSize: 15,
              fontWeight: FontWeight.w600,
              color: c.textPrimary,
            ),
          ),
          for (final claim in result.claims)
            Builder(
              builder: (_) {
                final i = preview.sources.indexWhere(
                  (s) => s.sourceId == claim.sourceId,
                );
                if (i < 0) return const SizedBox.shrink();
                final source = preview.sources[i];
                return Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    const SizedBox(height: 8),
                    SelectableText(
                      claim.text,
                      style: TextStyle(
                        fontSize: 15,
                        height: 1.6,
                        color: c.textBody,
                      ),
                    ),
                    TextButton.icon(
                      key: ValueKey('kb-ask-cite-${i + 1}'),
                      icon: const Icon(Icons.open_in_new, size: 14),
                      label: Text(
                        '引用 ${i + 1} · ${result.status == KbAskStatus.conflict ? _info(source) : source.hit.note.title}',
                        maxLines: 3,
                        overflow: TextOverflow.ellipsis,
                      ),
                      onPressed: _busy == null ? () => _open(source) : null,
                    ),
                  ],
                );
              },
            ),
          const SizedBox(height: 5),
          Text(
            result.notice,
            style: TextStyle(color: c.textSecondary, fontSize: 12, height: 1.5),
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final state = ref.watch(kbProvider);
    final conn = ref.watch(connectionProvider);
    final sidebar = ref.watch(sidebarProvider);
    final allowed =
        state.isOnline && state.hostId == _host && conn.activeHostId == _host;
    final projects = <String, String>{
      if (sidebar.hostId == _host)
        for (final p in sidebar.activeProjects) p.id: p.name,
      if (_project != null &&
          (sidebar.hostId != _host ||
              !sidebar.activeProjects.any((p) => p.id == _project)))
        _project!: _project!,
    };
    final ranges = {
      _library: '当前知识库',
      if (_project != null) _projectScope: '项目可见的全部知识库',
      if (_original != null) _noteScope: '当前笔记 · ${_original.title}',
      if (state.activeKbId == widget.library.id)
        for (final folder in state.folderPaths)
          'folder/$folder': '目录 · $folder',
      if (_range.startsWith('folder/')) _range: '目录 · ${_range.substring(7)}',
    };
    final scope = _scope(state);
    final current = _preview;
    final valid =
        current == null ||
        current.scope.kbIds.every(
          (id) => state.canMention(id, _host, _project),
        );
    final preview = allowed && valid ? current : null;
    final model = _model;
    final answer = _answer;
    final review = _review;
    ref.listen(connectionProvider.select((s) => s.rpcSessionId), (_, next) {
      if (mounted) {
        setState(() {
          _reset();
          _model = null;
        });
        unawaited(_status());
      }
    });
    ref.listen(kbProvider.select((s) => s.kbs), (_, next) {
      if (mounted &&
          _preview?.scope.kbIds.any(
                (id) => !ref.read(kbProvider).canMention(id, _host, _project),
              ) ==
              true) {
        setState(() {
          _reset();
          _error = '项目可见范围已变化，请重新查找。';
        });
      }
    });
    Widget selector(
      String key,
      String label,
      String value,
      Map<String, String> items,
      ValueChanged<String> onChoose,
    ) {
      return DropdownButtonFormField<String>(
        key: ValueKey(key),
        isExpanded: true,
        initialValue: value,
        decoration: InputDecoration(labelText: label, isDense: true),
        items: [
          for (final entry in items.entries)
            DropdownMenuItem(
              value: entry.key,
              child: Text(entry.value, overflow: TextOverflow.ellipsis),
            ),
        ],
        onChanged: (v) {
          if (v != null && v != value) {
            setState(() {
              _reset();
              onChoose(v);
            });
          }
        },
      );
    }

    return Scaffold(
      appBar: AppBar(
        title: const Text('问当前库'),
        actions: [
          IconButton(
            tooltip: '刷新主机状态',
            onPressed: allowed ? _status : null,
            icon: const Icon(Icons.refresh_rounded),
          ),
        ],
      ),
      body: SafeArea(
        top: false,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Expanded(
              child: ListView(
                key: const ValueKey('kb-ask-list'),
                controller: _scroll,
                keyboardDismissBehavior:
                    ScrollViewKeyboardDismissBehavior.onDrag,
                padding: const EdgeInsets.fromLTRB(18, 8, 18, 16),
                children: [
                  Text(
                    '${allowed ? (conn.activeHostName ?? "当前主机") : "原主机离线"} · ${widget.library.name}',
                    style: TextStyle(fontSize: 13, color: c.textSecondary),
                  ),
                  const SizedBox(height: 14),
                  selector(
                    'kb-ask-project',
                    '项目',
                    _project ?? '',
                    {'': '仅全局启用的库', ...projects},
                    (v) {
                      _project = v.isEmpty ? null : v;
                      if (_range == _projectScope && _project == null) {
                        _range = _library;
                      }
                    },
                  ),
                  const SizedBox(height: 10),
                  selector(
                    'kb-ask-range',
                    '资料范围',
                    _range,
                    ranges,
                    (v) => _range = v,
                  ),
                  if (scope != null && scope.kbIds.length > 1)
                    Padding(
                      padding: const EdgeInsets.only(top: 7),
                      child: Text(
                        state.kbs
                            .where((k) => scope.kbIds.contains(k.id))
                            .map((k) => k.name)
                            .join('、'),
                        style: TextStyle(fontSize: 12, color: c.textSecondary),
                      ),
                    ),
                  const SizedBox(height: 10),
                  TextField(
                    key: const ValueKey('kb-ask-input'),
                    controller: _question,
                    textInputAction: TextInputAction.search,
                    minLines: 1,
                    maxLines: 4,
                    decoration: const InputDecoration(
                      labelText: '问题',
                      hintText: '输入问题，先查看可用原文',
                      isDense: true,
                    ),
                    onChanged: (_) => setState(_reset),
                    onSubmitted: (_) => _prepare(),
                  ),
                  Align(
                    alignment: Alignment.centerRight,
                    child: TextButton.icon(
                      key: const ValueKey('kb-ask-find'),
                      onPressed: allowed && scope != null && _busy == null
                          ? _prepare
                          : null,
                      icon: const Icon(Icons.search, size: 18),
                      label: const Text('查找资料'),
                    ),
                  ),
                  if (!allowed)
                    Text(
                      '请连接原主机。离线时可以返回笔记搜索。',
                      style: TextStyle(color: c.textSecondary),
                    )
                  else if (scope == null)
                    Text(
                      '当前项目无法使用此库。请更换项目或在桌面端关联知识库。',
                      style: TextStyle(color: c.textSecondary),
                    ),
                  if (_error case final error?)
                    Padding(
                      padding: const EdgeInsets.symmetric(vertical: 10),
                      child: Text(error, style: TextStyle(color: c.danger)),
                    ),
                  if (preview != null) ...[
                    if (review != null)
                      Container(
                        padding: const EdgeInsets.all(12),
                        color: c.field,
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            Text(
                              review.notice,
                              style: TextStyle(color: c.danger),
                            ),
                            if (review.latest case final latest?) ...[
                              const SizedBox(height: 6),
                              Text(
                                '回答时的原文',
                                style: TextStyle(
                                  fontSize: 12,
                                  color: c.textMuted,
                                ),
                              ),
                              Text(
                                preview.sources
                                    .firstWhere(
                                      (s) => s.sourceId == review.sourceId,
                                    )
                                    .excerpt,
                              ),
                              const SizedBox(height: 8),
                              Text(
                                '当前版本 · ${_info(latest)}',
                                style: TextStyle(
                                  fontSize: 12,
                                  color: c.textMuted,
                                ),
                              ),
                              Text(latest.excerpt),
                            ],
                          ],
                        ),
                      ),
                    if (answer != null) _answerView(answer, preview, c),
                    if (preview.scope.kbIds.contains(widget.library.id))
                      Align(
                        alignment: Alignment.centerLeft,
                        child: TextButton.icon(
                          key: const ValueKey('kb-ask-report'),
                          icon: const Icon(Icons.flag_outlined, size: 16),
                          onPressed: _busy == null
                              ? () => _report(preview)
                              : null,
                          label: Text(
                            preview.sources.isEmpty ? '记录没找到的资料' : '记录问题案例',
                          ),
                        ),
                      ),
                    const SizedBox(height: 16),
                    Text(
                      '备选资料 · 已选 ${_selected.length} / ${preview.sources.length}',
                      style: const TextStyle(fontWeight: FontWeight.w600),
                    ),
                    const SizedBox(height: 4),
                    Text(
                      preview.notice,
                      style: TextStyle(
                        fontSize: 12,
                        height: 1.5,
                        color: c.textSecondary,
                      ),
                    ),
                    const SizedBox(height: 8),
                    const PigcodeHairline(),
                    for (final (i, s) in preview.sources.indexed)
                      _source(s, i + 1, c),
                  ] else if (allowed && scope != null && _busy == null)
                    Text(
                      '先核对原文，再生成回答。不会读取旧会话或写入笔记。',
                      style: TextStyle(color: c.textMuted),
                    ),
                ],
              ),
            ),
            const PigcodeHairline(),
            Padding(
              padding: const EdgeInsets.fromLTRB(18, 10, 18, 12),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  if (model != null && allowed)
                    Text(
                      switch (model.state) {
                        KbAskModelState.ready =>
                          '${model.name} · 主机本地推理，不向外部模型发送原文',
                        KbAskModelState.missing || KbAskModelState.failed =>
                          '${model.message} 可在主机桌面端准备本地模型。',
                        _ => model.message,
                      },
                      style: TextStyle(
                        color: c.textSecondary,
                        fontSize: 12,
                        height: 1.45,
                      ),
                    ),
                  if (_busy != null)
                    Row(
                      children: [
                        Expanded(child: Text(_busy!)),
                        TextButton(
                          key: const ValueKey('kb-ask-cancel'),
                          onPressed: () => setState(_reset),
                          child: const Text('取消'),
                        ),
                      ],
                    )
                  else if (preview != null &&
                      preview.sources.isNotEmpty &&
                      model?.state == KbAskModelState.ready &&
                      review == null) ...[
                    const SizedBox(height: 8),
                    FilledButton(
                      key: const ValueKey('kb-ask-generate'),
                      onPressed: _selected.isEmpty ? null : _generate,
                      child: Text(answer == null ? '生成回答' : '重新回答'),
                    ),
                  ],
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}
