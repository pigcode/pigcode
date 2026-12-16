import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';
import 'package:uuid/uuid.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/providers.dart';
import 'kb_editor_view.dart';

String kbReviewTitle(KbSummary library) {
  final pending = library.reviewCounts.fold(0, (n, r) => n + r.pending);
  final cases = library.reviewCounts.fold(0, (n, r) => n + r.openCases);
  if (pending > 0) return '知识复核 · $pending 待复核';
  return cases > 0 ? '知识复核 · $cases 个案例' : '知识复核';
}

String kbReviewHint(KbReviewHint hint) {
  final label = hint.version == null
      ? '请在关联项目中核对'
      : '上次验证 ${hint.version} · ${_date(hint.verifiedAt)}';
  if (hint.pending) return '待复核 · $label';
  if (hint.sourceChanged) return '原文已修改 · $label';
  return label;
}

String _date(String? time) {
  final date = DateTime.tryParse(time ?? '')?.toLocal();
  return date == null ? '' : date.toString().split(' ').first;
}

const _kinds = {
  KbReviewCategory.noResult: '没找到资料',
  KbReviewCategory.wrongCitation: '引用不对',
  KbReviewCategory.incorrect: '结论错误',
  KbReviewCategory.outdated: '版本过期',
  KbReviewCategory.writeFailure: '无法写回',
};

enum _Mode { queue, detail, pick, cases, report }

/// All unsubmitted fields live on this route. Going to the original note and
/// back keeps the draft and the exact revision that the user saw.
class KbReviewPage extends ConsumerStatefulWidget {
  const KbReviewPage({
    super.key,
    required this.library,
    this.projectId,
    this.noteKey,
    this.initialVersion,
    this.initialEvidence,
    this.report,
    this.caseTarget,
  });
  final KbSummary library;
  final ProjectId? projectId;
  final String? noteKey, initialVersion, initialEvidence;
  final KbReviewCategory? report;
  final KbManualTarget? caseTarget;

  static Future<void> open(
    BuildContext context,
    KbSummary library, {
    ProjectId? projectId,
    String? noteKey,
    String? version,
    String? evidence,
    KbReviewCategory? report,
    KbManualTarget? caseTarget,
  }) {
    FocusScope.of(context).unfocus();
    return Navigator.of(context).push<void>(
      MaterialPageRoute(
        builder: (_) => KbReviewPage(
          library: library,
          projectId: projectId,
          noteKey: noteKey,
          initialVersion: version,
          initialEvidence: evidence,
          report: report,
          caseTarget: caseTarget,
        ),
      ),
    );
  }

  @override
  ConsumerState<KbReviewPage> createState() => _KbReviewPageState();
}

class _KbReviewPageState extends ConsumerState<KbReviewPage> {
  final _version = TextEditingController(),
      _evidence = TextEditingController(),
      _paths = TextEditingController();
  final _file = TextEditingController(),
      _note = TextEditingController(),
      _label = TextEditingController();
  final _scroll = ScrollController();
  _Mode _mode = _Mode.queue;
  ProjectId? _project;
  KbReviewResult? _page;
  KbReviewLink? _link;
  KbManualTarget? _target;
  String? _key, _error, _notice, _caseId;
  bool _waiting = false, _attach = false, _refreshNeeded = false;
  int _generation = 0;
  KbReviewCategory _kind = KbReviewCategory.incorrect;
  KbReviewFilesResult? _found;
  KbSearchResult? _hits;
  KbId get _kb => widget.library.id;
  HostId get _host => widget.library.hostId;
  KbReviewScope get _scope =>
      KbReviewScope(hostId: _host, kbId: _kb, projectId: _project);
  KbRpcClient? get _client => ref.read(kbProvider.notifier).scopedClient(_host);

  Map<String, String> _projects(SidebarState sidebar) {
    final kb = widget.library;
    final projects = <String, String>{
      if (sidebar.hostId == _host)
        for (final p in sidebar.activeProjects)
          if (kb.globalEnabled ||
              kb.mountedProjects.any((m) => m.projectId == p.id))
            p.id: p.name,
    };
    for (final id in [
      widget.projectId,
      ...kb.mountedProjects.map((m) => m.projectId),
      ...kb.reviewCounts.map((c) => c.projectId),
    ]) {
      if (id != null) projects.putIfAbsent(id, () => id);
    }
    return projects;
  }

  @override
  void initState() {
    super.initState();
    final kb = widget.library;
    final options = _projects(ref.read(sidebarProvider));
    _project = widget.projectId;
    if (widget.report != null) {
      if (!kb.globalEnabled && _project == null && options.length == 1) {
        _project = options.keys.first;
      }
      _mode = _Mode.report;
      _kind = widget.report!;
      _caseId = const Uuid().v4();
    } else {
      // A library-wide badge may refer to a completely different note.
      if (widget.noteKey == null) {
        _project ??= kb.reviewCounts
            .where((c) => c.pending > 0)
            .firstOrNull
            ?.projectId;
      }
      final queue = kb.reviewCounts.where((c) => c.openCases > 0).firstOrNull;
      if (_project == null && widget.noteKey == null && queue != null) {
        _project = queue.projectId;
        _mode = _Mode.cases;
      } else if (_project == null && options.length == 1) {
        _project = options.keys.first;
      }
      _key = widget.noteKey;
      if (_key != null) _mode = _Mode.detail;
    }
    unawaited(
      Future<void>.microtask(() async {
        if (!mounted) return;
        if (_project == null &&
            (_mode == _Mode.detail || _mode == _Mode.queue) &&
            options.isEmpty) {
          await ref.read(sidebarProvider.notifier).refresh();
          if (!mounted) return;
          final choices = _projects(ref.read(sidebarProvider));
          if (choices.length == 1 &&
              _project == null &&
              _mode != _Mode.report) {
            setState(() => _project = choices.keys.first);
          }
        }
        if (mounted && _mode != _Mode.report) await _load();
      }),
    );
  }

  @override
  void dispose() {
    for (final c in [
      _version,
      _evidence,
      _paths,
      _file,
      _note,
      _label,
      _scroll,
    ]) {
      c.dispose();
    }
    super.dispose();
  }

  bool _allowed(KbState state) =>
      state.isOnline && state.canMention(_kb, _host, _project);
  bool _dirty(KbManualTarget t) {
    final s = ref.read(kbProvider);
    return s.openTabs.any(
          (tab) =>
              tab.kbId == _kb &&
              (tab.note.summary.noteKey == t.noteKey ||
                  tab.relPath == t.relPath) &&
              (tab.isDirty ||
                  tab.hasPendingRemoteUpdate ||
                  tab.activeConflict != null),
        ) ||
        s.pendingDrafts.values.any(
          (d) => d.kbId == _kb && d.relPath == t.relPath,
        );
  }

  void _top() {
    if (_scroll.hasClients) _scroll.jumpTo(0);
  }

  void _fail(String message) {
    setState(() {
      _error = message;
      _notice = null;
    });
    _top();
  }

  Future<void> _run<T>(
    Future<T> Function(KbRpcClient, KbReviewScope) send,
    void Function(T) done, {
    bool top = true,
  }) async {
    if (!mounted || _waiting) return;
    final client = _client;
    if (client == null || !_allowed(ref.read(kbProvider))) {
      _fail('请连接原主机并检查项目挂载。');
      return;
    }
    final scope = _scope;
    final gen = ++_generation;
    setState(() {
      _waiting = true;
      _error = null;
      _notice = null;
    });
    try {
      final r = await send(client, scope);
      if (!mounted || gen != _generation) return;
      if (!identical(_client, client) ||
          _scope != scope ||
          !_allowed(ref.read(kbProvider)) ||
          (r is KbReviewResult &&
              (r.scope != scope ||
                  r.links.any(
                    (l) => l.target != null && l.target!.kbId != _kb,
                  ) ||
                  (r.target != null && r.target!.kbId != _kb))) ||
          (r is KbReviewFilesResult && r.scope != scope)) {
        throw StateError('主机或项目已变化，请刷新后重新核对。');
      }
      setState(() {
        _waiting = false;
        done(r);
      });
      if (top) _top();
    } catch (e) {
      if (!mounted || gen != _generation) return;
      _waiting = false;
      final remote = e is RpcRemoteException ? e : null;
      if (_mode == _Mode.detail && remote?.code == ErrorCode.conflict) {
        _refreshNeeded = true;
      }
      _fail(
        remote?.code == ErrorCode.methodNotFound
            ? '请升级主机后再使用知识复核。'
            : remote?.message ??
                  (e is StateError ? e.message : describeError(e)),
      );
    }
  }

  Future<void> _load({
    int? offset,
    int? caseOffset,
    bool retain = false,
  }) async {
    if (!mounted || !_allowed(ref.read(kbProvider))) return;
    final key = _key;
    if (key != null && _project == null) return;
    await _run(
      (c, s) => c.reviewList(
        KbReviewListParams(
          scope: s,
          noteKey: key,
          offset: offset,
          caseOffset: caseOffset,
        ),
      ),
      (p) {
        if (key != null &&
            (p.links.any((l) => l.noteKey != key) ||
                p.target != null && p.target!.noteKey != key)) {
          throw StateError('原文标识不匹配，请刷新。');
        }
        _page = p;
        _refreshNeeded = false;
        if (_mode != _Mode.detail) return;
        _link = p.links.firstOrNull;
        _target = p.target;
        if (!retain) {
          final same = key == widget.noteKey;
          _version.text =
              _link?.version ?? (same ? widget.initialVersion : null) ?? '';
          _evidence.text =
              _link?.evidence ?? (same ? widget.initialEvidence : null) ?? '';
          _paths.text = _link?.paths.join('\n') ?? '';
        } else {
          _notice = '已刷新原文和提醒，保留你的输入。请核对最新变化后再确认。';
        }
      },
    );
  }

  void _go(_Mode mode, {String? key}) {
    FocusScope.of(context).unfocus();
    setState(() {
      _generation++;
      _waiting = false;
      _mode = mode;
      _key = key;
      _target = null;
      _link = null;
      _found = null;
      _hits = null;
      _refreshNeeded = false;
      _notice = null;
      _error = null;
      _file.clear();
      _note.clear();
      if (mode == _Mode.report) {
        _kind = widget.report ?? KbReviewCategory.incorrect;
        _label.clear();
        _caseId = const Uuid().v4();
        _attach = false;
      }
    });
    _top();
    if (mode != _Mode.report && mode != _Mode.pick) unawaited(_load());
  }

  void _saved(KbReviewResult page, String message, {bool cases = false}) {
    _page = page;
    _mode = cases ? _Mode.cases : _Mode.queue;
    _key = null;
    _link = null;
    _target = null;
    _notice = message;
    _refreshNeeded = false;
    FocusScope.of(context).unfocus();
  }

  Future<void> _verify() async {
    final t = _target;
    if (t == null || _project == null || _refreshNeeded) return;
    if (_dirty(t)) {
      _fail('原文有未保存的修改，请先保存并刷新。');
      return;
    }
    if ([
      _version,
      _paths,
      _evidence,
    ].any((c) => !c.value.composing.isCollapsed)) {
      return;
    }
    final paths = _paths.text
        .split('\n')
        .map((v) => v.trim())
        .where((v) => v.isNotEmpty)
        .toSet()
        .toList();
    if (_version.text.trim().isEmpty || paths.isEmpty) {
      _fail('请填写已验证版本，并至少选择一个项目文件。');
      return;
    }
    await _run(
      (c, s) => c.reviewVerify(
        KbReviewVerifyParams(
          scope: s,
          target: t,
          expectedToken: _link?.token,
          version: _version.text.trim(),
          paths: paths,
          evidence: _evidence.text.trim(),
          confirm: true,
        ),
      ),
      (p) => _saved(p, '已记录验证结果，原文保持不变。'),
    );
  }

  Future<bool> _confirm(String title, String body, String button) async {
    return await showDialog<bool>(
          context: context,
          builder: (ctx) => AlertDialog(
            title: Text(title),
            content: Text(body),
            actions: [
              TextButton(
                onPressed: () => Navigator.pop(ctx, false),
                child: const Text('取消'),
              ),
              TextButton(
                key: const ValueKey('kb-review-confirm'),
                onPressed: () => Navigator.pop(ctx, true),
                child: Text(
                  button,
                  style: TextStyle(color: PigcodeColors.of(ctx).danger),
                ),
              ),
            ],
          ),
        ) ??
        false;
  }

  Future<void> _remove(KbReviewLink link) async {
    if (!await _confirm('解除文件关联？', '将清除这条验证记录和待复核提醒，保留原文及文件。', '解除关联') ||
        !mounted) {
      return;
    }
    await _run(
      (c, s) => c.reviewRemove(
        KbReviewRemoveParams(
          scope: s,
          noteKey: link.noteKey,
          token: link.token,
          confirm: true,
        ),
      ),
      (p) => _saved(p, '已解除关联。'),
    );
  }

  Future<void> _case(KbReviewCaseAction action, [KbReviewCase? item]) async {
    final seenToken = _page?.caseToken;
    if (action == KbReviewCaseAction.delete &&
        !await _confirm('删除案例？', '只删除本条案例。', '删除')) {
      return;
    }
    if (action == KbReviewCaseAction.clear &&
        !await _confirm(
          '清空本范围的案例？',
          '将清除全部 ${_page?.totalCases} 条案例，含已处理项。其他项目、关联文件和原文不受影响。',
          '清空',
        )) {
      return;
    }
    if (!mounted || !_label.value.composing.isCollapsed) return;
    final create = action == KbReviewCaseAction.create;
    await _run(
      (c, s) => c.reviewCase(
        KbReviewCaseParams(
          scope: s,
          action: action,
          confirm: true,
          id: create ? _caseId : item?.id,
          token: action == KbReviewCaseAction.clear ? seenToken : item?.token,
          kind: create ? _kind : null,
          label: create ? _label.text.trim() : null,
          target: create && _attach ? widget.caseTarget : null,
        ),
      ),
      (p) => _saved(p, create ? '已记录在当前主机。' : '已更新案例。', cases: true),
    );
  }

  Future<void> _original(String key) async {
    final notifier = ref.read(kbProvider.notifier);
    await _run(
      (c, s) async {
        final latest = await c.reviewList(
          KbReviewListParams(scope: s, noteKey: key),
        );
        final t = latest.target;
        if (t == null ||
            latest.scope != s ||
            t.kbId != _kb ||
            t.noteKey != key ||
            !mounted ||
            !identical(c, _client)) {
          throw StateError('原文不可用，请刷新后再试。');
        }
        final detail = (await c.readNote(
          KbNoteReadParams(kbId: _kb, noteKey: key),
        )).note;
        if (!mounted ||
            !identical(c, _client) ||
            detail.summary.noteKey != t.noteKey ||
            detail.summary.relPath != t.relPath ||
            detail.contentSha256 != t.contentSha256 ||
            detail.summary.revision != t.revision) {
          throw StateError('原文已变化，请刷新。');
        }
        if (_dirty(t)) throw StateError('原文有未保存的草稿，请先回编辑器保存。');
        if (ref.read(kbProvider).activeKbId != _kb) {
          await notifier.selectKb(_kb);
        }
        if (!mounted ||
            !identical(c, _client) ||
            !_allowed(ref.read(kbProvider))) {
          throw StateError('项目不可用。');
        }
        final tab = await notifier.openNote(
          t.relPath,
          kbId: _kb,
          verifiedCitation: detail,
        );
        if (tab == null ||
            tab.note.contentSha256 != t.contentSha256 ||
            tab.note.summary.noteKey != key ||
            tab.isDirty) {
          throw StateError('原文已变化，请刷新后再试。');
        }
        return t;
      },
      (t) {
        unawaited(_showOriginal(t));
      },
      top: false,
    );
  }

  Future<void> _showOriginal(KbManualTarget t) async {
    await Navigator.of(
      context,
    ).push<void>(MaterialPageRoute(builder: (_) => const KbNoteEditorPage()));
    if (!mounted || !_allowed(ref.read(kbProvider))) return;
    if (_mode == _Mode.detail) {
      final tab = ref.read(kbProvider).findTab(_kb, t.relPath);
      if (_target != t ||
          tab?.note.contentSha256 != t.contentSha256 ||
          _dirty(t)) {
        _refreshNeeded = true;
        _fail('原文已变化，请保存后刷新复核信息。');
      }
    } else {
      await _load();
    }
  }

  Future<void> _search([String? cursor]) async {
    final query = _note.text.trim();
    if (query.isEmpty || !_note.value.composing.isCollapsed) return;
    await _run(
      (c, s) => ref
          .read(kbProvider.notifier)
          .searchMentionNotes(
            host: _host,
            project: _project,
            text: query,
            library: _kb,
            cursor: cursor,
          ),
      (v) => _hits = v,
    );
  }

  Future<void> _lookup() async {
    if (!_file.value.composing.isCollapsed) return;
    FocusScope.of(context).unfocus();
    await _run(
      (c, s) => c.reviewFiles(
        KbReviewFilesParams(scope: s, query: _file.text.trim()),
      ),
      (p) => _found = p,
      top: false,
    );
  }

  void _add(String path) {
    final all = {
      ..._paths.text
          .split('\n')
          .map((s) => s.trim())
          .where((s) => s.isNotEmpty),
      path,
    };
    setState(() {
      _paths.text = all.join('\n');
      _found = null;
      _file.clear();
    });
  }

  Widget _hint(String text, {Color? color}) => Text(
    text,
    style: TextStyle(
      color: color ?? PigcodeColors.of(context).textSecondary,
      fontSize: 13,
      height: 1.52,
    ),
  );
  Widget _heading(String text) => Padding(
    padding: const EdgeInsets.only(top: 18, bottom: 8),
    child: Text(
      text,
      style: const TextStyle(fontWeight: FontWeight.w600, fontSize: 16),
    ),
  );
  Widget _action(
    String key,
    String text,
    VoidCallback onTap, {
    bool danger = false,
  }) {
    return TextButton(
      key: ValueKey('kb-review-$key'),
      onPressed: _waiting ? null : onTap,
      child: Text(
        text,
        style: danger
            ? TextStyle(color: PigcodeColors.of(context).danger)
            : null,
      ),
    );
  }

  Widget _searchBox(
    String key,
    TextEditingController input,
    String label,
    VoidCallback onSearch,
  ) {
    return Row(
      children: [
        Expanded(
          child: TextField(
            key: ValueKey('kb-review-$key-query'),
            controller: input,
            textInputAction: TextInputAction.search,
            decoration: InputDecoration(hintText: label, isDense: true),
            onSubmitted: (_) => onSearch(),
            onChanged: (_) => setState(() {
              if (key == 'file') {
                _found = null;
              } else {
                _hits = null;
              }
            }),
          ),
        ),
        _action('${key}s', '查找', onSearch),
      ],
    );
  }

  List<Widget> _notes() {
    return [
      _heading('选择笔记'),
      _searchBox('note', _note, '笔记名或正文关键词', _search),
      if (_hits case final hits?) ...[
        if (hits.hits.isEmpty) _hint('没有匹配的笔记，试试标题的一部分。'),
        for (final (i, h) in hits.hits.indexed)
          ListTile(
            contentPadding: EdgeInsets.zero,
            key: ValueKey('kb-review-note-$i'),
            title: Text(h.note.title),
            subtitle: Text(h.note.relPath),
            trailing: const Icon(Icons.chevron_right_rounded),
            onTap: _waiting
                ? null
                : () => _go(_Mode.detail, key: h.note.noteKey),
          ),
        if (hits.nextCursor != null)
          _action('more-notes', '下一页', () => _search(hits.nextCursor)),
      ],
    ];
  }

  List<Widget> _queue(KbReviewResult p, PigcodeColors c) {
    final canBind = _project != null;
    return [
      if (canBind) ...[
        Padding(
          padding: const EdgeInsets.only(top: 18, bottom: 6),
          child: Row(
            children: [
              Expanded(
                child: Text(
                  p.pending > 0 ? '${p.pending} 篇待复核' : '暂无待复核笔记',
                  style: const TextStyle(
                    fontSize: 17,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
              OutlinedButton.icon(
                key: const ValueKey('kb-review-add'),
                icon: const Icon(Icons.add, size: 17),
                onPressed: _waiting ? null : () => _go(_Mode.pick),
                label: const Text('关联笔记'),
              ),
            ],
          ),
        ),
        if (p.totalLinks == 0)
          _hint('选择一篇笔记，记录已验证的版本和相关代码文件。一次运行修改这些文件后，这里会显示提醒。'),
        for (final (i, l) in p.links.indexed) ...[
          if (l.changeCount == 0 && (i == 0 || p.links[i - 1].changeCount > 0))
            _heading('已关联'),
          const PigcodeHairline(),
          InkWell(
            key: ValueKey('kb-review-link-$i'),
            onTap: _waiting ? null : () => _go(_Mode.detail, key: l.noteKey),
            child: Padding(
              padding: const EdgeInsets.symmetric(vertical: 15),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Icon(
                    l.changeCount > 0
                        ? Icons.history_rounded
                        : Icons.check_circle_outline_rounded,
                    size: 20,
                    color: l.changeCount > 0 ? c.warning : c.success,
                  ),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          kbFilenameStem(l.relPath),
                          style: const TextStyle(
                            fontSize: 16,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                        const SizedBox(height: 3),
                        _hint(l.relPath),
                        _hint('${l.version} · ${_date(l.verifiedAt)} 验证'),
                        if (l.changeCount > 0) ...[
                          const SizedBox(height: 5),
                          _hint(
                            '${l.changeCount} 次运行修改了 ${l.changedPaths.length} 个关联文件',
                            color: c.warning,
                          ),
                          Text(
                            l.changedPaths.firstOrNull ?? '',
                            maxLines: 2,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(fontSize: 13, color: c.textBody),
                          ),
                        ],
                        if (l.target == null)
                          _hint('原文不可用', color: c.danger)
                        else if (l.sourceChanged)
                          _hint('验证后原文有修改', color: c.warning),
                      ],
                    ),
                  ),
                  Icon(
                    Icons.chevron_right_rounded,
                    size: 18,
                    color: c.textMuted,
                  ),
                ],
              ),
            ),
          ),
        ],
        _paging(p.nextOffset, false),
        const SizedBox(height: 16),
        _hint('仅在能比较 Pigcode 运行前后的 Git 变化时提醒。不会自动改写笔记。'),
      ] else ...[
        _heading('选择项目后关联文件'),
        _hint('每个项目单独记录验证结果。若项目还没有添加，请先在桌面端打开。'),
      ],
    ];
  }

  Widget _paging(int? next, bool cases) {
    final total = cases ? _page!.totalCases : _page!.totalLinks;
    final visible = cases ? _page!.cases.length : _page!.links.length;
    final first = (next ?? total) - visible;
    if (first == 0 && next == null) return const SizedBox.shrink();
    return Wrap(
      crossAxisAlignment: WrapCrossAlignment.center,
      children: [
        if (first > 0) _action('first', '首页', _load),
        _hint('${first + 1}–${first + visible} / $total'),
        if (next != null)
          _action(
            'next',
            '下一页',
            () => cases ? _load(caseOffset: next) : _load(offset: next),
          ),
      ],
    );
  }

  List<Widget> _detail(PigcodeColors c) {
    final l = _link;
    final t = _target;
    if (_project == null) {
      return [_heading('选择项目以记录验证版本'), _hint('关联文件使用项目根目录下的相对路径。')];
    }
    if (_waiting && t == null && l == null) return [];
    return [
      _heading(t?.relPath ?? l?.relPath ?? '原文不可用'),
      if (t != null)
        Row(
          children: [
            Expanded(child: _hint('原文修订 ${t.revision}')),
            _action('open', '打开原文', () => _original(t.noteKey)),
          ],
        ),
      if (l != null) ...[
        _hint('上次验证 ${l.version} · ${_date(l.verifiedAt)}'),
        if (l.evidence.isNotEmpty) _hint('验证依据 · ${l.evidence}'),
        if (l.changeCount > 0) ...[
          _heading('待复核 · ${l.changeCount} 次运行'),
          _hint('最近变化 · ${_date(l.changedAt)}', color: c.warning),
          for (final file in l.changedPaths)
            Padding(
              padding: const EdgeInsets.only(top: 5),
              child: SelectableText(
                file,
                style: TextStyle(
                  color: c.textBody,
                  fontFamily: 'monospace',
                  fontSize: 13,
                ),
              ),
            ),
        ],
        if (l.sourceChanged && t != null)
          _hint('验证后原文有修改，请先打开核对。', color: c.warning),
      ],
      if (t != null) ...[
        const SizedBox(height: 22),
        TextField(
          key: const ValueKey('kb-review-version'),
          controller: _version,
          maxLength: 96,
          decoration: const InputDecoration(
            labelText: '已验证版本或提交号',
            hintText: '如 v2.5',
            counterText: '',
          ),
        ),
        const SizedBox(height: 16),
        TextField(
          key: const ValueKey('kb-review-evidence'),
          controller: _evidence,
          minLines: 1,
          maxLines: 4,
          maxLength: 512,
          decoration: const InputDecoration(
            labelText: '验证依据（选填）',
            hintText: '复测步骤或结果',
            counterText: '',
          ),
        ),
        _heading('关联文件'),
        _searchBox('file', _file, '查找 Git 中的文件名', _lookup),
        if (_found case final found?) ...[
          if (found.paths.isEmpty) _hint('未找到，可以在下方直接填写相对路径。'),
          for (final (i, path) in found.paths.indexed)
            ListTile(
              key: ValueKey('kb-review-pick-$i'),
              dense: true,
              contentPadding: EdgeInsets.zero,
              title: Text(path),
              trailing: const Icon(Icons.add, size: 18),
              onTap: () => _add(path),
            ),
          if (found.more) _hint('只显示部分匹配，请输入更具体的路径。'),
        ],
        const SizedBox(height: 12),
        TextField(
          key: const ValueKey('kb-review-paths'),
          controller: _paths,
          minLines: 2,
          maxLines: 8,
          autocorrect: false,
          enableSuggestions: false,
          decoration: const InputDecoration(
            labelText: '项目相对路径，每行一个',
            hintText: 'src/sync.rs',
            alignLabelWithHint: true,
          ),
        ),
        const SizedBox(height: 12),
        _hint('确认后记录当前原文版本，清除已核对的提醒。验证信息只保存在这台主机，不会写入笔记。'),
      ] else
        _hint('请检查原文位置。不会自动关联同名笔记。', color: c.warning),
      if (l != null)
        Align(
          alignment: Alignment.centerLeft,
          child: _action('remove', '解除关联', () => _remove(l), danger: true),
        ),
    ];
  }

  List<Widget> _reports(KbReviewResult p) {
    return [
      Row(
        children: [
          Expanded(child: _heading('未处理 ${p.openCases} · 共 ${p.totalCases}')),
          OutlinedButton.icon(
            key: const ValueKey('kb-review-new-case'),
            icon: const Icon(Icons.add, size: 17),
            onPressed: _waiting ? null : () => _go(_Mode.report),
            label: const Text('记案例'),
          ),
        ],
      ),
      const SizedBox(height: 8),
      if (p.cases.isEmpty) _hint('查找资料或使用问答时，可以主动记录没找到或不准确的地方。'),
      for (final (i, item) in p.cases.indexed) ...[
        const PigcodeHairline(),
        _heading(
          '${_kinds[item.kind] ?? '其他'} · ${item.resolvedAt == null ? '待处理' : '已处理'}',
        ),
        _hint(_date(item.createdAt)),
        if (item.label.isNotEmpty) Text(item.label),
        if (item.relPath != null) _hint(item.relPath!),
        Wrap(
          children: [
            if (item.noteKey != null)
              _action('case-open-$i', '打开原文', () => _original(item.noteKey!)),
            if (item.resolvedAt == null)
              _action(
                'resolve-$i',
                '标为已处理',
                () => _case(KbReviewCaseAction.resolve, item),
              )
            else
              _action(
                'reopen-$i',
                '重新打开',
                () => _case(KbReviewCaseAction.reopen, item),
              ),
            _action(
              'delete-$i',
              '删除',
              () => _case(KbReviewCaseAction.delete, item),
              danger: true,
            ),
          ],
        ),
      ],
      _paging(p.nextCaseOffset, true),
      const PigcodeHairline(),
      const SizedBox(height: 12),
      _hint('记录保存在当前主机，已配对设备可查看。清空只影响所选知识库和范围。'),
      if (p.totalCases > 0)
        Align(
          alignment: Alignment.centerLeft,
          child: _action(
            'clear',
            '清空案例',
            () => _case(KbReviewCaseAction.clear),
            danger: true,
          ),
        ),
    ];
  }

  List<Widget> _report() {
    return [
      _heading('遇到了什么问题？'),
      Wrap(
        spacing: 8,
        runSpacing: 2,
        children: [
          for (final e in _kinds.entries)
            ChoiceChip(
              key: ValueKey('kb-review-kind-${e.key.wireValue}'),
              label: Text(e.value),
              selected: e.key == _kind,
              onSelected: (_) => setState(() => _kind = e.key),
            ),
        ],
      ),
      const SizedBox(height: 16),
      TextField(
        key: const ValueKey('kb-review-label'),
        controller: _label,
        maxLength: 160,
        decoration: const InputDecoration(
          labelText: '简短说明（选填）',
          hintText: '请勿填写密钥或私密内容',
        ),
      ),
      if (widget.caseTarget case final t?)
        CheckboxListTile(
          contentPadding: EdgeInsets.zero,
          value: _attach,
          onChanged: (v) => setState(() => _attach = v ?? false),
          title: const Text('附上原文位置'),
          subtitle: Text(t.relPath),
        ),
      _hint('仅记录分类、时间和主动填写的内容。不会自动保存搜索词、问句、回答或原文。当前主机和已配对设备可查看，可随时删除。'),
    ];
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final state = ref.watch(kbProvider);
    ref.listen(kbProvider, (before, after) {
      if (before == null ||
          identical(before.kbs, after.kbs) ||
          !after.isOnline ||
          !_allowed(after) ||
          _waiting ||
          _page == null ||
          (_mode != _Mode.queue && _mode != _Mode.cases) ||
          ModalRoute.of(context)?.isCurrent != true) {
        return;
      }
      KbSummary? summary(KbState state) =>
          state.kbs.where((k) => k.hostId == _host && k.id == _kb).firstOrNull;
      if (!identical(summary(before), summary(after))) {
        unawaited(_load());
      }
    });
    final allowed =
        _allowed(state) && ref.watch(connectionProvider).activeHostId == _host;
    final projects = _projects(ref.watch(sidebarProvider));
    final library =
        state.kbs.where((k) => k.id == _kb && k.hostId == _host).firstOrNull ??
        widget.library;
    final global = library.globalEnabled;
    String choice(String? id, String name) {
      final count = library.reviewCounts
          .where((c) => c.projectId == id)
          .firstOrNull;
      if (count == null) return name;
      final pending = count.pending > 0 ? ' · ${count.pending} 待复核' : '';
      final cases = count.openCases > 0 ? ' · ${count.openCases} 个案例' : '';
      return '$name$pending$cases';
    }

    final p = _page;
    final detail = _mode == _Mode.detail;
    final report = _mode == _Mode.report;
    final cases = _mode == _Mode.cases;
    final pinned = (detail || _mode == _Mode.pick) && _project != null;
    final sub = detail || report || _mode == _Mode.pick;
    final backToList =
        sub &&
        !(detail && widget.noteKey != null) &&
        !(report && widget.report != null);
    void back() => _go(report ? _Mode.cases : _Mode.queue);
    final controls =
        allowed && (report || detail && _target != null && _project != null);
    return PopScope(
      canPop: !backToList,
      onPopInvokedWithResult: (popped, _) {
        if (!popped && backToList) back();
      },
      child: Scaffold(
        appBar: AppBar(
          leading: backToList ? BackButton(onPressed: back) : null,
          title: Text(
            report
                ? '记录案例'
                : detail
                ? '核对笔记'
                : _mode == _Mode.pick
                ? '关联笔记'
                : '知识复核',
          ),
          actions: [
            if (!report && _mode != _Mode.pick)
              IconButton(
                tooltip: '刷新',
                key: const ValueKey('kb-review-refresh'),
                onPressed: _waiting || !allowed
                    ? null
                    : () => _load(retain: detail && _target != null),
                icon: const Icon(Icons.refresh_rounded),
              ),
          ],
        ),
        body: SafeArea(
          child: Column(
            children: [
              if (_waiting) const LinearProgressIndicator(minHeight: 2),
              Expanded(
                child: SingleChildScrollView(
                  controller: _scroll,
                  padding: const EdgeInsets.fromLTRB(20, 14, 20, 30),
                  keyboardDismissBehavior:
                      ScrollViewKeyboardDismissBehavior.onDrag,
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      _hint(
                        pinned
                            ? '${library.name} · ${projects[_project] ?? _project}'
                            : library.name,
                      ),
                      const SizedBox(height: 10),
                      if (state.hostId != _host || !state.isOnline)
                        _hint('请连接原主机后继续。', color: c.warning)
                      else ...[
                        if (!pinned)
                          DropdownButtonFormField<String>(
                            isExpanded: true,
                            initialValue: _project ?? '',
                            decoration: const InputDecoration(
                              labelText: '项目范围',
                              isDense: true,
                            ),
                            key: ValueKey(
                              'kb-review-project-${_project ?? 'global'}',
                            ),
                            items: [
                              if (global || _project == null)
                                DropdownMenuItem(
                                  value: '',
                                  child: Text(
                                    global && !detail
                                        ? choice(null, '仅本库 · 未选项目')
                                        : '选择项目',
                                  ),
                                ),
                              for (final e in projects.entries)
                                DropdownMenuItem(
                                  value: e.key,
                                  child: Text(
                                    choice(e.key, e.value),
                                    overflow: TextOverflow.ellipsis,
                                  ),
                                ),
                            ],
                            onChanged: _waiting
                                ? null
                                : (v) {
                                    if (v == null || v == (_project ?? '')) {
                                      return;
                                    }
                                    setState(() {
                                      _project = v.isEmpty ? null : v;
                                      _page = null;
                                      _error = null;
                                      _notice = null;
                                    });
                                    if (!report) unawaited(_load());
                                  },
                          ),
                        if (!allowed)
                          Padding(
                            padding: const EdgeInsets.only(top: 16),
                            child: _hint('请检查所选项目及知识库挂载。', color: c.warning),
                          )
                        else ...[
                          if (!sub) ...[
                            const SizedBox(height: 16),
                            SegmentedButton<bool>(
                              showSelectedIcon: false,
                              segments: [
                                const ButtonSegment(
                                  value: false,
                                  label: Text('关联笔记'),
                                ),
                                ButtonSegment(
                                  value: true,
                                  label: Text(
                                    (p?.openCases ?? 0) > 0
                                        ? '问题案例 · ${p!.openCases}'
                                        : '问题案例',
                                  ),
                                ),
                              ],
                              selected: {cases},
                              onSelectionChanged: _waiting
                                  ? null
                                  : (v) => _go(
                                      v.first ? _Mode.cases : _Mode.queue,
                                    ),
                            ),
                          ],
                          if (_error != null || _notice != null)
                            Padding(
                              padding: const EdgeInsets.only(top: 14),
                              child: _hint(
                                _error ?? _notice!,
                                color: _error == null ? c.success : c.danger,
                              ),
                            ),
                          if (report)
                            ..._report()
                          else if (detail)
                            ..._detail(c)
                          else if (_mode == _Mode.pick)
                            ..._notes()
                          else if (p != null && p.scope == _scope)
                            ...(cases ? _reports(p) : _queue(p, c)),
                        ],
                      ],
                    ],
                  ),
                ),
              ),
              if (controls) ...[
                const PigcodeHairline(),
                Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 18,
                    vertical: 10,
                  ),
                  child: SizedBox(
                    width: double.infinity,
                    child: FilledButton(
                      key: ValueKey(
                        report ? 'kb-review-submit-case' : 'kb-review-verify',
                      ),
                      onPressed: _waiting
                          ? null
                          : report
                          ? () => _case(KbReviewCaseAction.create)
                          : _refreshNeeded
                          ? () => _load(retain: true)
                          : _verify,
                      child: Text(
                        report
                            ? '记录案例'
                            : _refreshNeeded
                            ? '刷新后重新核对'
                            : _link == null
                            ? '确认关联并记录验证'
                            : _link!.changeCount > 0
                            ? '确认仍有效'
                            : '保存验证结果',
                      ),
                    ),
                  ),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}
