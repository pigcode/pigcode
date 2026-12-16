import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/providers.dart';
import '../thread/thread_page.dart';
import 'kb_editor_view.dart';
import 'kb_review_page.dart';

enum _Step { notes, sections, edit, diff, saved }

/// Separate from create-note distillation so an unavailable method, a late
/// preview, or a retry can never fall through to creating another file.
class KbManualPage extends ConsumerStatefulWidget {
  const KbManualPage({
    super.key,
    required this.library,
    required this.source,
    this.editedBody,
  });
  final KbSummary library;
  final KbNoteSource source;
  final String? editedBody;

  @override
  ConsumerState<KbManualPage> createState() => _KbManualPageState();
}

class _KbManualPageState extends ConsumerState<KbManualPage> {
  final _query = TextEditingController();
  final _filter = TextEditingController();
  final _body = TextEditingController();
  final _version = TextEditingController();
  final _evidence = TextEditingController();
  final _steps = TextEditingController();
  final _scroll = ScrollController();
  _Step _step = _Step.notes;
  KbManualTargetsResult? _page;
  KbManualOutline? _outline;
  KbManualSection? _section;
  KbManualAction _action = KbManualAction.append;
  KbManualReview? _review;
  KbManualReceipt? _saved;
  KbRpcClient? _reviewClient;
  String? _error, _busy, _suggestion;
  int _generation = 0;
  bool _seeded = false,
      _confirmed = false,
      _sending = false,
      _uncertain = false;
  bool _modified = false;
  bool _fromHistory = false;
  KbNoteSource get _source => widget.source;
  KbId get _kb => widget.library.id;
  HostId get _host => widget.library.hostId;
  KbRpcClient? get _client => ref.read(kbProvider.notifier).scopedClient(_host);
  bool get _composing => [
    _body,
    _query,
    _version,
    _evidence,
    _steps,
    _filter,
  ].any((c) => c.value.isComposingRangeValid && !c.value.composing.isCollapsed);
  bool _allowed(KbState s) =>
      s.canMention(_kb, _host, _source.projectId) &&
      s.isOnline &&
      _source.hostId == _host;
  bool _dirty(KbManualTarget target) {
    final state = ref.read(kbProvider);
    return state.openTabs.any(
          (tab) =>
              tab.kbId == _kb &&
              (tab.relPath == target.relPath ||
                  tab.note.summary.noteKey == target.noteKey) &&
              (tab.isDirty || tab.activeConflict != null),
        ) ||
        state.pendingDrafts.values.any(
          (item) => item.kbId == _kb && item.relPath == target.relPath,
        );
  }

  @override
  void initState() {
    super.initState();
    _body.text = widget.editedBody ?? '';
    _seeded = widget.editedBody != null;
    unawaited(Future<void>.microtask(_search));
  }

  void _top() {
    FocusScope.of(context).unfocus();
    if (_scroll.hasClients) _scroll.jumpTo(0);
  }

  Future<void> _release(KbRpcClient client, KbManualKey key) async {
    try {
      await client.manualRelease(key);
    } catch (_) {
      /* Host expires abandoned reviews. */
    }
  }

  void _dropReview() {
    final prior = _review;
    final client = _reviewClient;
    if (prior != null && client != null && !_sending && !_uncertain) {
      unawaited(_release(client, prior.key));
    }
    _review = null;
    _reviewClient = null;
    _uncertain = false;
  }

  @override
  void dispose() {
    ++_generation;
    _dropReview();
    for (final c in [_query, _filter, _body, _version, _evidence, _steps]) {
      c.dispose();
    }
    _scroll.dispose();
    super.dispose();
  }

  void _showError(String message) {
    setState(() => _error = message);
    _top();
  }

  Future<void> _run<T>(
    String label,
    Future<T> Function(KbRpcClient) call,
    void Function(T, KbRpcClient) success, {
    bool write = false,
  }) async {
    if (!mounted || _busy != null) return;
    if (_composing) {
      _showError('请先完成输入法选词。');
      return;
    }
    final client = _client;
    if (client == null || !_allowed(ref.read(kbProvider))) {
      _showError('请连接原主机并检查项目挂载。');
      return;
    }
    final gen = ++_generation;
    _top();
    setState(() {
      _busy = label;
      _sending = write;
      _error = null;
    });
    try {
      final result = await call(client);
      if (!mounted ||
          gen != _generation ||
          !identical(_client, client) ||
          !_allowed(ref.read(kbProvider))) {
        if (result is KbManualReview) unawaited(_release(client, result.key));
        if (mounted && gen == _generation) _interrupted();
        return;
      }
      setState(() {
        success(result, client);
        _busy = null;
        _sending = false;
      });
      _top();
    } catch (e) {
      if (!mounted || gen != _generation) return;
      final remote = e is RpcRemoteException ? e : null;
      final stale = remote?.code == ErrorCode.conflict;
      setState(() {
        _busy = null;
        _sending = false;
        _uncertain =
            write &&
            (remote == null ||
                remote.retryable ||
                remote.code == ErrorCode.internalError);
        _error = remote?.code == ErrorCode.methodNotFound
            ? '请升级主机以更新手册。返回后仍可新建笔记。'
            : _uncertain
            ? '暂未确认保存结果。重试将核对同一份回执，不会重复写入。'
            : stale
            ? '原手册已经变化，草稿已保留。请重新选择章节并核对差异。'
            : remote?.message ?? describeError(e);
        if (stale &&
            _outline != null &&
            _review?.action != KbManualAction.revert) {
          _dropReview();
          _step = _Step.edit;
        }
      });
      _top();
    }
  }

  void _interrupted() {
    ++_generation;
    setState(() {
      if (_sending) _uncertain = true;
      _sending = false;
      _busy = null;
      _error = _uncertain ? '连接中断。重连原主机后可重试同一提交。' : '连接已变化，草稿已保留。';
    });
  }

  Future<void> _search([String? cursor]) => _run(
    '查找手册…',
    (c) => c.manualTargets(
      KbManualTargetsParams(
        kbId: _kb,
        source: _source,
        query: _query.text.trim(),
        cursor: cursor,
      ),
    ),
    (p, _) {
      if (p.kbId != _kb || p.page.hits.any((h) => h.kbId != _kb)) {
        throw StateError('目标知识库已切换，请重新查找。');
      }
      _page = p;
      if (!_seeded) {
        if (p.excerpts.isNotEmpty) _body.text = p.excerpts.first.text;
        _seeded = true;
      }
    },
  );

  Future<void> _sections(String key) => _run(
    '核对原文…',
    (c) => c.manualOutline(
      KbManualOutlineParams(kbId: _kb, source: _source, noteKey: key),
    ),
    (o, _) {
      if (o.target.kbId != _kb || o.target.noteKey != key) {
        throw StateError('手册身份不一致，请重新查找。');
      }
      _dropReview();
      _filter.clear();
      _outline = o;
      _section = null;
      _step = _Step.sections;
    },
  );
  void _select(KbManualSection? section) {
    setState(() {
      _section = section;
      _action = section == null ? KbManualAction.end : KbManualAction.append;
      _step = _Step.edit;
      _error = null;
    });
    _top();
  }

  Future<void> _refine() async {
    final input = _body.text;
    await _run(
      '主机正在提炼…',
      (c) => c.manualRefine(
        KbManualRefineParams(kbId: _kb, source: _source, body: input),
      ),
      (result, _) {
        if (_body.text != input ||
            result.excerpt.trim().isEmpty ||
            !input.contains(result.excerpt)) {
          throw StateError('无法与原稿核对，已保留手工编辑。');
        }
        _suggestion = result.excerpt;
      },
    );
  }

  void _use(String text) {
    setState(() {
      _body.text = text;
      _modified = true;
      _suggestion = null;
      _confirmed = false;
    });
    _top();
  }

  void _acceptReview(
    KbManualReview result,
    KbRpcClient client,
    KbManualTarget target,
    KbManualAction action,
  ) {
    final key = result.key;
    if (key.hostId != _host ||
        key.kbId != _kb ||
        key.threadId != _source.threadId ||
        result.target != target ||
        result.action != action ||
        result.unifiedDiff.trim().isEmpty ||
        (action != KbManualAction.revert &&
            _section != null &&
            result.line != _section!.line)) {
      unawaited(_release(client, key));
      throw StateError('主机返回的差异不对应当前手册，请重新选择。');
    }
    _review = result;
    _reviewClient = client;
    _step = _Step.diff;
    _uncertain = false;
  }

  Future<void> _preview() async {
    final target = _outline!.target;
    if (_dirty(target)) {
      _showError('这篇手册有未保存的修改，请先处理草稿。');
      return;
    }
    if (_body.text.trim().isEmpty) {
      _showError('请先填写更新内容。');
      return;
    }
    final p = KbManualReviewParams(
      target: target,
      source: _source,
      action: _action,
      sectionId: _section?.id,
      body: _body.text,
      version: _version.text.trim(),
      evidence: _evidence.text.trim(),
      verification: _steps.text.trim(),
      confirmPartial: _confirmed,
    );
    await _run(
      '生成差异…',
      (c) => c.manualReview(p),
      (r, c) => _acceptReview(r, c, target, p.action),
    );
  }

  Future<void> _undo(KbManualReceipt receipt) async {
    if (!receipt.current ||
        receipt.target.kbId != _kb ||
        _dirty(receipt.target)) {
      _showError('手册有后续修改，请从历史中核对。');
      return;
    }
    await _run(
      '读取更新前的版本…',
      (c) => c.manualRevert(
        KbManualRevertParams(
          kbId: _kb,
          source: _source,
          reviewId: receipt.reviewId,
        ),
      ),
      (r, c) => _acceptReview(r, c, receipt.target, KbManualAction.revert),
    );
  }

  Future<void> _commit() async {
    final diff = _review;
    if (diff == null || _dirty(diff.target)) {
      _showError('手册有未保存的修改，请先处理草稿。');
      return;
    }
    await _run(
      '主机正在核对并保存…',
      (c) => c.manualCommit(KbManualCommitParams(key: diff.key, confirm: true)),
      (r, _) {
        final receipt = r.receipt;
        if (receipt.reviewId != diff.key.reviewId ||
            receipt.target.kbId != _kb ||
            receipt.target.noteKey != diff.target.noteKey ||
            receipt.target.relPath != diff.target.relPath ||
            receipt.target.revision != diff.target.revision + 1 ||
            receipt.action != diff.action) {
          throw StateError('回执与已确认的差异不符。');
        }
        _review = null;
        _reviewClient = null;
        _saved = receipt;
        _fromHistory = false;
        _uncertain = false;
        _step = _Step.saved;
        _modified = false;
      },
      write: true,
    );
  }

  Future<void> _open(KbManualReceipt receipt) async {
    final target = receipt.target;
    if (_dirty(target)) {
      _showError('这篇手册有未保存的修改，请先处理草稿。');
      return;
    }
    await _run(
      '读取手册…',
      (c) async {
        final notifier = ref.read(kbProvider.notifier);
        final note = (await c.readNote(
          KbNoteReadParams(kbId: _kb, noteKey: target.noteKey),
        )).note;
        if (!mounted ||
            !identical(c, _client) ||
            note.summary.noteKey != target.noteKey ||
            note.summary.relPath != target.relPath ||
            note.contentSha256 != target.contentSha256 ||
            note.summary.revision != target.revision) {
          throw StateError('手册已变化，请在历史中核对。');
        }
        if (ref.read(kbProvider).activeKbId != _kb) {
          await notifier.selectKb(_kb);
        }
        if (!mounted ||
            !identical(c, _client) ||
            _dirty(target) ||
            !_allowed(ref.read(kbProvider))) {
          throw StateError('原文不可用。');
        }
        return notifier.openNote(
          target.relPath,
          kbId: _kb,
          verifiedCitation: note,
        );
      },
      (tab, _) {
        if (tab == null ||
            tab.isDirty ||
            tab.note.contentSha256 != target.contentSha256) {
          throw StateError('原文不可用，请重新核对。');
        }
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) {
            unawaited(
              Navigator.of(context).push<void>(
                MaterialPageRoute(builder: (_) => const KbNoteEditorPage()),
              ),
            );
          }
        });
      },
    );
  }

  Future<void> _openOrigin(KbNoteSource origin) async {
    final threadId = origin.threadId;
    final client = _client;
    if (threadId == null || client == null || _busy != null) return;
    final ticket = ++_generation;
    final previous = ref.read(threadProvider);
    var summary = ref.read(sidebarProvider).findThread(threadId);
    if (summary == null) {
      setState(() {
        _busy = '核对来源会话…';
        _error = null;
      });
      await ref.read(sidebarProvider.notifier).refresh();
      if (!mounted || _generation != ticket) return;
      setState(() => _busy = null);
      summary = ref.read(sidebarProvider).findThread(threadId);
    }
    final verified = summary;
    if (!identical(client, _client) ||
        origin.hostId != _host ||
        ref.read(connectionProvider).activeHostId != _host ||
        origin.projectId != _source.projectId ||
        verified == null ||
        verified.hostId != _host ||
        verified.projectId != origin.projectId) {
      _showError('来源会话已不可用，请在原主机和项目中核对。');
      return;
    }
    await Navigator.of(context).push<void>(
      MaterialPageRoute(
        builder: (_) => ThreadPage(
          threadId: threadId,
          initialSummary: verified,
          verifyThreadState: true,
        ),
      ),
    );
    // The regular conversation page uses one active subscription. Returning
    // from a historical source must not redirect its composer's next message.
    if (!mounted ||
        !identical(client, _client) ||
        ref.read(threadProvider).threadId != threadId) {
      return;
    }
    if (previous.threadId != null && previous.threadId != threadId) {
      await ref
          .read(threadProvider.notifier)
          .openThread(
            previous.threadId!,
            initialSummary: previous.summary,
            verifyThreadState: true,
          );
    }
  }

  Future<void> _back() async {
    if (_sending) return;
    if (_step == _Step.notes && _modified || _uncertain) {
      final leave = await showDialog<bool>(
        context: context,
        builder: (context) => AlertDialog(
          title: Text(_uncertain ? '保存结果尚未核实' : '放弃本次编辑？'),
          content: Text(
            _uncertain
                ? '可留在本页重试同一提交。若已经保存，重新打开更新手册时可以从最近更新核对。'
                : '将保留进入更新手册前的摘录，放弃本页的修改。',
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(context, false),
              child: const Text('留下'),
            ),
            TextButton(
              onPressed: () => Navigator.pop(context, true),
              child: const Text('离开'),
            ),
          ],
        ),
      );
      if (!mounted || leave != true) return;
      Navigator.pop(context, _saved != null);
      return;
    }
    if (_step == _Step.saved && _fromHistory) {
      setState(() {
        _step = _Step.notes;
        _saved = null;
        _fromHistory = false;
        _error = null;
      });
      _top();
      return;
    }
    if (_step == _Step.notes || _step == _Step.saved) {
      Navigator.pop(context, _saved != null);
      return;
    }
    setState(() {
      _generation++;
      _busy = null;
      _suggestion = null;
      _error = null;
      _step = switch (_step) {
        _Step.diff =>
          _review?.action == KbManualAction.revert
              ? (_saved == null ? _Step.notes : _Step.saved)
              : _Step.edit,
        _Step.edit => _Step.sections,
        _ => _Step.notes,
      };
      _dropReview();
    });
    _top();
  }

  Widget _hint(String text, {bool warning = false}) {
    final c = PigcodeColors.of(context);
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 6),
      child: Text(
        text,
        style: TextStyle(
          fontSize: 13,
          height: 1.5,
          color: warning ? c.warning : c.textSecondary,
        ),
      ),
    );
  }

  Widget _title(String text) => Padding(
    padding: const EdgeInsets.only(top: 14, bottom: 8),
    child: Text(
      text,
      style: const TextStyle(fontWeight: FontWeight.w600, fontSize: 16),
    ),
  );
  Widget _tile(
    String key,
    String title,
    String subtitle,
    VoidCallback action,
  ) => Column(
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      ListTile(
        key: ValueKey(key),
        contentPadding: EdgeInsets.zero,
        enabled: _busy == null,
        title: Text(
          title,
          style: const TextStyle(fontWeight: FontWeight.w500, fontSize: 15),
        ),
        subtitle: Text(
          subtitle,
          maxLines: 4,
          overflow: TextOverflow.ellipsis,
          style: const TextStyle(height: 1.45),
        ),
        trailing: const Icon(Icons.chevron_right, size: 18),
        onTap: action,
      ),
      const PigcodeHairline(),
    ],
  );

  List<Widget> _notes() {
    final p = _page;
    return [
      TextField(
        key: const ValueKey('kb-manual-search'),
        controller: _query,
        textInputAction: TextInputAction.search,
        onSubmitted: (_) => _search(),
        enabled: _busy == null,
        decoration: InputDecoration(
          hintText: '搜索手册名称、路径或正文',
          suffixIcon: IconButton(
            key: const ValueKey('kb-manual-search-button'),
            tooltip: '查找手册',
            onPressed: _search,
            icon: const Icon(Icons.search),
          ),
        ),
      ),
      if (p != null) ...[
        if (p.recent.isNotEmpty && _query.text.trim().isEmpty) ...[
          _title('本设备最近更新'),
          for (final (index, item) in p.recent.indexed)
            _tile(
              'kb-manual-recent-$index',
              item.target.relPath,
              '${_location(item.headings, item.line)} · 修订 ${item.target.revision} · ${item.current ? "可核对旧版" : "已有后续修改"}',
              () {
                setState(() {
                  _step = _Step.saved;
                  _saved = item;
                  _fromHistory = true;
                });
                _top();
              },
            ),
        ],
        _title('选择手册 · ${p.page.totalCount}'),
        if (p.page.hits.isEmpty) _hint('未找到手册，请更换关键词或返回沉淀页切换知识库。'),
        for (final (i, hit) in p.page.hits.indexed)
          _tile(
            'kb-manual-note-$i',
            hit.note.title,
            [hit.note.relPath, ?hit.snippet].join('\n'),
            () => _sections(hit.note.noteKey),
          ),
        if (p.page.nextCursor case final cursor?)
          TextButton(
            key: const ValueKey('kb-manual-next'),
            onPressed: () => _search(cursor),
            child: const Text('下一页'),
          ),
      ] else if (_busy == null)
        TextButton(onPressed: _search, child: const Text('重新查找')),
    ];
  }

  String _location(List<String> headings, int line) =>
      headings.isEmpty ? '文末' : '${headings.join(" › ")} · 第 $line 行';
  List<Widget> _sectionsView() {
    final o = _outline!;
    final query = _filter.text.trim().toLowerCase();
    final sections = o.sections.indexed.where(
      (p) => [
        ...p.$2.headings,
        p.$2.context,
      ].join(' ').toLowerCase().contains(query),
    );
    return [
      _title(o.target.relPath),
      _hint('修订 ${o.target.revision} · 请用标题层级、行号和上下文确定位置。'),
      if (o.sections.isNotEmpty)
        TextField(
          key: const ValueKey('kb-manual-filter'),
          controller: _filter,
          decoration: const InputDecoration(
            hintText: '筛选章节或上下文',
            prefixIcon: Icon(Icons.filter_list),
          ),
          onChanged: (_) => setState(() {}),
        ),
      if (sections.isEmpty)
        _hint(o.sections.isEmpty ? '这篇手册没有章节，可在文末追加。' : '没有匹配的章节。'),
      for (final (i, s) in sections)
        _tile(
          'kb-manual-section-$i',
          _location(s.headings, s.line),
          s.context.isEmpty ? '该标题下暂无正文' : s.context,
          () => _select(s),
        ),
      if (query.isEmpty)
        _tile('kb-manual-end', '追加到文末', '保留全部内容，不新增章节标题。', () => _select(null)),
    ];
  }

  Widget _field(
    String key,
    TextEditingController controller,
    String label, {
    int lines = 1,
    int? max,
    String? hint,
  }) => Padding(
    padding: const EdgeInsets.only(top: 14),
    child: TextField(
      key: ValueKey('kb-manual-$key'),
      controller: controller,
      onChanged: (_) {
        _modified = true;
        if (_suggestion != null) setState(() => _suggestion = null);
      },
      readOnly: _busy != null,
      minLines: lines,
      maxLines: max ?? lines,
      decoration: InputDecoration(
        labelText: label,
        hintText: hint,
        alignLabelWithHint: true,
        isDense: true,
      ),
    ),
  );

  List<Widget> _editor() {
    final where = _section;
    final page = _page;
    final model = page?.model;
    return [
      _title(_outline!.target.relPath),
      Text(where == null ? '文末' : _location(where.headings, where.line)),
      if (where != null)
        _hint(where.context.isEmpty ? '该标题下暂无正文' : where.context),
      Wrap(
        spacing: 8,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: [
          if (where != null) ...[
            ChoiceChip(
              key: const ValueKey('kb-manual-append'),
              label: const Text('追加'),
              selected: _action == KbManualAction.append,
              onSelected: _busy == null
                  ? (_) => setState(() => _action = KbManualAction.append)
                  : null,
            ),
            ChoiceChip(
              key: const ValueKey('kb-manual-replace'),
              label: const Text('替换正文'),
              selected: _action == KbManualAction.replace,
              onSelected: _busy == null
                  ? (_) => setState(() => _action = KbManualAction.replace)
                  : null,
            ),
          ],
          TextButton(
            key: const ValueKey('kb-manual-reload'),
            onPressed: _busy == null
                ? () => _sections(_outline!.target.noteKey)
                : null,
            child: const Text('重新选择章节'),
          ),
        ],
      ),
      if (where != null)
        _hint(
          _action == KbManualAction.replace
              ? '仅替换该标题下的正文，标题和下级章节会保留。'
              : '追加到该标题下已有正文之后、下级章节之前。',
          warning: _action == KbManualAction.replace,
        ),
      if (page != null && page.excerpts.isNotEmpty) ...[
        Wrap(
          spacing: 6,
          children: [
            for (final (i, e) in page.excerpts.indexed)
              ActionChip(
                key: ValueKey('kb-manual-excerpt-$i'),
                label: Text(
                  '${e.seq == _source.finalSeq ? "最后回复" : "所选回复"} #${e.seq}${e.truncated ? " · 节选" : ""}',
                ),
                onPressed: _busy == null
                    ? () => setState(() => _suggestion = e.text)
                    : null,
              ),
          ],
        ),
      ],
      _field('body', _body, '更新正文', lines: 4, max: 14, hint: '填写已核实的结论'),
      if (model?.state == KbAskModelState.ready) ...[
        Row(
          children: [
            Expanded(child: _hint('仅从当前正文选取结论原句，采用前不会替换。')),
            TextButton(
              key: const ValueKey('kb-manual-refine'),
              onPressed: _busy == null ? _refine : null,
              child: const Text('本机提炼'),
            ),
          ],
        ),
      ] else
        _hint('主机暂未启用本地模型，可直接编辑。'),
      if (_suggestion case final candidate?)
        Container(
          padding: const EdgeInsets.all(12),
          color: PigcodeColors.of(context).field,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              const Text('候选原文', style: TextStyle(fontWeight: FontWeight.w600)),
              const SizedBox(height: 6),
              SelectableText(candidate),
              Wrap(
                alignment: WrapAlignment.end,
                children: [
                  TextButton(
                    onPressed: () => setState(() => _suggestion = null),
                    child: const Text('保留原稿'),
                  ),
                  TextButton(
                    key: const ValueKey('kb-manual-use'),
                    onPressed: () => _use(candidate),
                    child: const Text('采用并替换正文'),
                  ),
                ],
              ),
            ],
          ),
        ),
      _field('version', _version, '适用版本（可选）'),
      _field('evidence', _evidence, '依据（可选）', max: 4, hint: '日志编号、提交或原文链接'),
      _field('steps', _steps, '复测步骤（可选）', lines: 2, max: 6),
      if (_needsConfirmation)
        CheckboxListTile(
          key: const ValueKey('kb-manual-partial'),
          value: _confirmed,
          onChanged: (v) => setState(() => _confirmed = v ?? false),
          title: const Text('摘录有省略，已核对并仅使用当前内容。'),
        ),
      _hint('会话标识仅在主机留存。以上填写的内容会写入手册，请先核对敏感信息。'),
    ];
  }

  bool get _needsConfirmation =>
      _source.partial == true ||
      (_page?.excerpts.any((e) => e.truncated) ?? false);

  String _actionName(KbManualAction action) => switch (action) {
    KbManualAction.append => '章节追加',
    KbManualAction.replace => '替换正文',
    KbManualAction.end => '文末追加',
    KbManualAction.revert => '撤销更新',
    _ => '本次更新',
  };

  List<Widget> _diff(PigcodeColors c) {
    final r = _review!;
    return [
      _title(r.target.relPath),
      Text(_location(r.headings, r.line)),
      _hint(
        '${_actionName(r.action)} · 修订 ${r.target.revision} · 新增 ${r.addedLines} 行，删除 ${r.removedLines} 行',
      ),
      const SizedBox(height: 8),
      for (final (i, line) in r.unifiedDiff.split('\n').indexed)
        Container(
          color: i < 2
              ? c.field
              : line.startsWith('+')
              ? c.successTint
              : line.startsWith('-')
              ? c.dangerTint
              : c.field,
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 3),
          child: Text(
            line.isEmpty ? ' ' : line,
            style: TextStyle(
              height: 1.4,
              fontSize: 13,
              color: i < 2
                  ? c.textSecondary
                  : line.startsWith('+')
                  ? c.success
                  : line.startsWith('-')
                  ? c.danger
                  : line.startsWith('@@')
                  ? c.textSecondary
                  : c.textBody,
            ),
          ),
        ),
      _hint('仅改这一篇手册。主机会再次检查原文，保存前保留历史版本。'),
    ];
  }

  List<Widget> _result() {
    final r = _saved!;
    return [
      _title(r.action == KbManualAction.revert ? '已撤销本次更新' : '手册已更新'),
      Text(r.target.relPath),
      _hint(_location(r.headings, r.line)),
      _hint(
        '${_actionName(r.action)} · 修订 ${r.target.revision} · ${r.createdAt.split("T").first}',
      ),
      if (r.source.threadId != null)
        Align(
          alignment: Alignment.centerLeft,
          child: TextButton.icon(
            key: const ValueKey('kb-manual-origin'),
            icon: const Icon(Icons.link_rounded, size: 16),
            onPressed: _busy == null ? () => _openOrigin(r.source) : null,
            label: Text(
              r.source.finalSeq == null
                  ? '查看来源会话'
                  : '查看来源会话 · 最后回复 #${r.source.finalSeq}',
            ),
          ),
        ),
      const PigcodeHairline(),
      if (!r.current)
        _hint('手册已有后续变化，请在历史中对比版本。', warning: true)
      else ...[
        _hint('已保留更新前的历史版本。撤销也需要核对差异。'),
        OutlinedButton.icon(
          key: const ValueKey('kb-manual-open'),
          icon: const Icon(Icons.open_in_new, size: 16),
          onPressed: _busy == null ? () => _open(r) : null,
          label: const Text('打开手册'),
        ),
        if (r.action != KbManualAction.revert)
          OutlinedButton.icon(
            key: const ValueKey('kb-manual-link-code'),
            icon: const Icon(Icons.account_tree_outlined, size: 16),
            onPressed: _busy != null
                ? null
                : () => KbReviewPage.open(
                    context,
                    widget.library,
                    projectId: r.source.projectId,
                    noteKey: r.target.noteKey,
                    version: _version.text,
                    evidence: _evidence.text,
                  ),
            label: const Text('关联代码文件'),
          ),
        if (r.action != KbManualAction.revert)
          TextButton(
            key: const ValueKey('kb-manual-revert'),
            onPressed: _busy == null ? () => _undo(r) : null,
            child: const Text('查看撤销差异'),
          ),
      ],
    ];
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(kbProvider);
    ref.watch(sidebarProvider.select((s) => s.hostId));
    final c = PigcodeColors.of(context);
    final allowed = _allowed(state) && _client != null;
    final online = state.hostId == _host && state.isOnline;
    ref.listen(connectionProvider.select((s) => s.rpcSessionId), (_, next) {
      if (mounted) _interrupted();
    });
    final title = switch (_step) {
      _Step.notes => '更新手册',
      _Step.sections => '选择章节',
      _Step.edit => '编辑更新',
      _Step.diff => '核对差异',
      _Step.saved => '更新记录',
    };
    final bool undo = _review?.action == KbManualAction.revert;
    return PopScope<bool>(
      canPop: false,
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop) unawaited(_back());
      },
      child: Scaffold(
        appBar: AppBar(
          title: Text(title),
          leading: IconButton(
            key: const ValueKey('kb-manual-back'),
            icon: const Icon(Icons.arrow_back_rounded),
            onPressed: _sending ? null : _back,
            tooltip: '返回',
          ),
        ),
        body: SafeArea(
          top: false,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              if (_busy != null) const LinearProgressIndicator(),
              Expanded(
                child: ListView(
                  controller: _scroll,
                  key: ValueKey('kb-manual-${_step.name}'),
                  padding: const EdgeInsets.fromLTRB(18, 6, 18, 24),
                  keyboardDismissBehavior:
                      ScrollViewKeyboardDismissBehavior.onDrag,
                  children: [
                    _hint(
                      '${ref.watch(connectionProvider).activeHostName ?? "当前主机"} · ${widget.library.name}',
                    ),
                    if (_error case final msg?)
                      Padding(
                        padding: const EdgeInsets.symmetric(vertical: 8),
                        child: Text(msg, style: TextStyle(color: c.danger)),
                      ),
                    if (_error != null &&
                        allowed &&
                        _busy == null &&
                        _outline != null)
                      TextButton.icon(
                        key: const ValueKey('kb-manual-report'),
                        icon: const Icon(Icons.flag_outlined, size: 16),
                        onPressed: () => KbReviewPage.open(
                          context,
                          widget.library,
                          projectId: _source.projectId,
                          report: KbReviewCategory.writeFailure,
                          caseTarget: _outline?.target,
                        ),
                        label: const Text('记录无法写回的案例'),
                      ),
                    if (!allowed)
                      _hint(
                        online ? '项目挂载已变化，请返回检查权限。' : '请重连原主机，输入内容仍保留在此页。',
                        warning: true,
                      )
                    else
                      ...switch (_step) {
                        _Step.notes => _notes(),
                        _Step.sections => _sectionsView(),
                        _Step.edit => _editor(),
                        _Step.diff => _diff(c),
                        _Step.saved => _result(),
                      },
                  ],
                ),
              ),
              const PigcodeHairline(),
              Padding(
                padding: const EdgeInsets.fromLTRB(18, 10, 18, 12),
                child: _busy != null
                    ? Text(_busy!, textAlign: TextAlign.center)
                    : !allowed
                    ? TextButton(onPressed: _back, child: const Text('返回'))
                    : switch (_step) {
                        _Step.edit => FilledButton(
                          key: const ValueKey('kb-manual-review'),
                          onPressed: _needsConfirmation && !_confirmed
                              ? null
                              : _preview,
                          child: const Text('查看差异'),
                        ),
                        _Step.diff => FilledButton(
                          key: const ValueKey('kb-manual-commit'),
                          onPressed: _commit,
                          child: Text(
                            _uncertain
                                ? '重试同一提交'
                                : undo
                                ? '确认撤销'
                                : '确认更新',
                          ),
                        ),
                        _Step.saved => FilledButton(
                          key: const ValueKey('kb-manual-done'),
                          onPressed: _back,
                          child: const Text('完成'),
                        ),
                        _ => Text(
                          '先选择位置，核对差异后再写入',
                          style: TextStyle(
                            fontSize: 13,
                            color: c.textSecondary,
                          ),
                          textAlign: TextAlign.center,
                        ),
                      },
              ),
            ],
          ),
        ),
      ),
    );
  }
}
