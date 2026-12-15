import 'dart:async';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';
import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/kb.dart';
import '../../state/providers.dart' show clockProvider;
import 'kb_capture.dart';
import 'kb_deadline.dart';
import 'kb_query_controller.dart';
import 'kb_saved_search.dart';

class KbTasksPage extends ConsumerStatefulWidget {
  const KbTasksPage({
    super.key,
    required this.library,
    required this.onOpen,
    this.initial,
  });
  final KbSavedSearch? initial;
  final Future<void> Function(KbTaskItem item) onOpen;
  final KbSummary library;
  @override
  ConsumerState<KbTasksPage> createState() => _KbTasksPageState();
}

String _display(String source) {
  final text = source.replaceAll(RegExp(r'\s+\^[\w-]+$'), '').replaceAllMapped(
    RegExp(r'!?\[\[([^\]]+)\]\]'),
    (m) {
      final link = m[1]!.split('|');
      return link.length > 1
          ? link.last
          : kbFilenameStem(link.first.split('#').first);
    },
  ).trim();
  return text.isEmpty ? '未命名待办' : text;
}

class _KbTasksPageState extends ConsumerState<KbTasksPage> {
  late final _search = KbQueryController((_) => _schedule(reset: true));
  final _scroll = ScrollController();
  Timer? _debounce;
  bool? _filter = false;
  String? _due, _folder;
  String get _query => _folder == null
      ? _search.query.trim()
      : 'path:"$_folder/" ${_search.query.trim()}'.trimRight();
  ({String? value})? _undoDate;
  KbTaskListResult? _page;
  String? _error;
  bool _loading = true;
  bool _saving = false;
  bool _opening = false;
  int _generation = 0;

  KbTaskSetCheckedParams? _undo;

  @override
  void initState() {
    super.initState();
    if (widget.initial case final value?) {
      _filter = value.checked;
      _search.reset(value.text);
      _due = value.due;
      _folder = value.folder;
    }
    unawaited(_load());
  }

  @override
  void dispose() {
    _debounce?.cancel();
    _scroll.dispose();
    _search.dispose();
    super.dispose();
  }

  bool _bound(KbState s) =>
      s.activeKbId == widget.library.id &&
      s.activeKb?.hostId == widget.library.hostId;
  String _message(Object err) {
    if (err is StateError) {
      return err.message;
    }
    if (err is RpcRemoteException && err.code == ErrorCode.methodNotFound) {
      return '当前主机尚不支持待办汇总，请升级主机。';
    }
    return describeError(err);
  }

  Future<void> _load({bool more = false, bool reset = false}) async {
    if (!mounted) {
      return;
    }
    if (_saving) {
      return;
    }
    _debounce?.cancel();
    final before = more ? _page : null;
    final generation = ++_generation;
    if (reset && _scroll.hasClients) {
      _scroll.jumpTo(0);
    }
    setState(() {
      _loading = true;
      _error = null;
      if (reset) {
        _page = null;
      }
    });
    try {
      final next = await ref
          .read(kbProvider.notifier)
          .queryTasks(
            widget.library,
            checked: _filter,
            due: _due,
            query: _query,
            offset: before?.nextOffset ?? 0,
          );
      if (!mounted || _generation != generation) {
        return;
      }
      final seen = <(String, int)>{};
      final items = [
        ...?before?.items,
        ...next.items,
      ].where((e) => seen.add((e.relPath, e.blockIndex))).toList();
      final advances =
          next.nextOffset != null &&
          next.nextOffset! > (before?.nextOffset ?? 0);
      setState(() {
        _page = KbTaskListResult(
          kbId: next.kbId,
          total: next.total,
          dueToday: next.dueToday,
          overdue: next.overdue,
          remaining: next.remaining,
          items: items,
          nextOffset: advances ? next.nextOffset : null,
        );
        final last = _undo;
        if (last != null &&
            items.any(
              (i) =>
                  i.relPath == last.relPath && i.revision != last.baseRevision,
            )) {
          _undo = null;
        }
      });
    } catch (err) {
      if (mounted && _generation == generation) {
        setState(() => _error = _message(err));
      }
    } finally {
      if (mounted && _generation == generation) {
        setState(() => _loading = false);
      }
    }
  }

  void _schedule({bool reset = false}) {
    _debounce?.cancel();
    _generation++;
    if (reset) {
      setState(() {
        _loading = true;
        _error = null;
      });
    }
    _debounce = Timer(
      const Duration(milliseconds: 180),
      () => unawaited(_load(reset: reset)),
    );
  }

  Future<void> _toggle(
    KbTaskSetCheckedParams params, {
    bool undoing = false,
    KbDateChoice? deadline,
    KbDateChoice? previous,
  }) async {
    if (_saving || _loading || !_bound(ref.read(kbProvider))) {
      return;
    }
    setState(() {
      _saving = true;
      _error = null;
    });
    String? notice;
    try {
      final undo = await ref
          .read(kbProvider.notifier)
          .applyTask(widget.library, params, deadline: deadline);
      if (!mounted) {
        return;
      }
      _undo = undoing ? null : undo;
      _undoDate = undoing ? null : previous;
    } catch (err) {
      _undo = null;
      notice = _message(err);
    } finally {
      if (mounted) {
        setState(() => _saving = false);

        await _load();
        if (mounted && notice != null) {
          setState(() => _error = notice);
        }
      }
    }
  }

  Future<void> _open(KbTaskItem item) async {
    if (_opening || _saving) {
      return;
    }
    _opening = true;
    FocusScope.of(context).unfocus();
    try {
      await widget.onOpen(item);
      if (mounted &&
          MediaQuery.sizeOf(context).width >= 760 &&
          ref.read(kbProvider).activeTab?.relPath == item.relPath) {
        // A tablet already has an editor alongside its tree.
        Navigator.pop(context);
      }
    } finally {
      _opening = false;
    }
  }

  void _choose(bool? checked, String? due) {
    if ((_filter == checked && due == _due) || _saving) {
      return;
    }
    _filter = checked;
    _due = due;
    unawaited(_load(reset: true));
  }

  Future<void> _chooseFolder(KbState state) async {
    FocusScope.of(context).unfocus();
    final colors = PigcodeColors.of(context);
    final sources = ['', ...state.folderPaths.where((s) => !s.contains('"'))];
    final name = await showModalBottomSheet<String>(
      context: context,
      backgroundColor: colors.canvas,
      builder: (context) => SafeArea(
        top: false,
        child: ListView.builder(
          shrinkWrap: true,
          itemCount: sources.length,
          itemBuilder: (context, i) {
            final path = sources[i];
            return ListTile(
              key: ValueKey('kb-tasks-from-$path'),
              leading: Icon(
                Icons.folder_outlined,
                size: 18,
                color: colors.textSecondary,
              ),
              title: Text(
                path.isEmpty ? '全部目录' : path,
                style: TextStyle(fontSize: 15, color: colors.textPrimary),
              ),
              trailing: (_folder ?? '') == path
                  ? const Icon(Icons.check_rounded, size: 16)
                  : null,
              onTap: () => Navigator.pop(context, path),
            );
          },
        ),
      ),
    );
    if (!mounted || name == null) return;
    _folder = name.isEmpty ? null : name;
    await _load(reset: true);
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final state = ref.watch(kbProvider);
    final online = state.isOnline;
    final here = _bound(state);
    ref.listen<KbState>(kbProvider, (before, after) {
      if (!_bound(after)) {
        _generation++;
        return;
      }
      if (before?.isOnline != after.isOnline ||
          !identical(before?.treeNodes, after.treeNodes)) {
        if (!_saving) {
          _schedule();
        }
      }
    });
    final page = _page;
    final items = page?.items ?? const <KbTaskItem>[];
    final waiting = _loading || _saving;
    final canWrite = online && here && !waiting;
    final remaining = page?.remaining;
    final total = page?.total;
    final completed = page == null ? null : page.total - page.remaining;
    final now = ref.read(clockProvider)();
    final reminder = ref.watch(
      kbPersonalProvider.select((book) => book.reminds(widget.library)),
    );
    Widget segment(
      String label,
      String key,
      bool? value,
      int? count, {
      String? due,
    }) {
      final selected = _filter == value && _due == due;
      return Semantics(
        selected: selected,
        child: TextButton(
          key: ValueKey('kb-tasks-$key'),
          style: TextButton.styleFrom(
            minimumSize: const Size(0, 38),
            padding: const EdgeInsets.symmetric(horizontal: 7),
            foregroundColor: selected ? c.textPrimary : c.textSecondary,
            backgroundColor: selected ? c.selected : null,
            shape: RoundedRectangleBorder(
              borderRadius: BorderRadius.circular(9),
            ),
          ),
          onPressed: () => _choose(value, due),
          child: Text(
            count == null ? label : '$label $count',
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: const TextStyle(fontSize: 13, fontWeight: FontWeight.w500),
          ),
        ),
      );
    }

    return Scaffold(
      key: const ValueKey('kb-tasks-page'),
      backgroundColor: c.canvas,
      body: SafeArea(
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            SizedBox(
              height: 46,
              child: Row(
                children: [
                  IconButton(
                    tooltip: '返回知识库',
                    key: const ValueKey('kb-tasks-back'),
                    onPressed: () => Navigator.maybePop(context),
                    icon: const Icon(Icons.chevron_left_rounded),
                  ),
                  Expanded(
                    child: Text(
                      '待办事项',
                      style: TextStyle(
                        fontSize: 16,
                        fontWeight: FontWeight.w600,
                        color: c.textPrimary,
                      ),
                    ),
                  ),
                  if (here)
                    KbPinSearch(
                      search: KbSavedSearch(
                        host: widget.library.hostId,
                        kb: widget.library.id,
                        tasks: true,
                        text: _search.query.trim(),
                        checked: _filter,
                        due: _due,
                        folder: _folder,
                      ),
                    ),
                  if (here)
                    IconButton(
                      key: const ValueKey('kb-tasks-reminder'),
                      tooltip: reminder ? '关闭本机到期提醒' : '在知识库中提醒今天与逾期的待办',
                      icon: Icon(
                        reminder
                            ? Icons.notifications_rounded
                            : Icons.notifications_none,
                        size: 19,
                      ),
                      onPressed: () async {
                        final ok = await ref
                            .read(kbPersonalProvider)
                            .toggleReminder(widget.library);
                        if (!context.mounted) return;
                        final messenger = ScaffoldMessenger.maybeOf(context);
                        messenger?.hideCurrentSnackBar();
                        messenger?.showSnackBar(
                          SnackBar(
                            content: Text(
                              !ok
                                  ? '提醒设置未保存，请检查设备空间。'
                                  : reminder
                                  ? '已关闭本库到期提醒'
                                  : '已开启提醒。可在知识库目录查看今天和逾期的待办。',
                            ),
                            duration: const Duration(seconds: 2),
                          ),
                        );
                      },
                    ),
                  if (_undo != null && canWrite)
                    TextButton(
                      key: const ValueKey('kb-tasks-undo'),
                      onPressed: () =>
                          _toggle(_undo!, undoing: true, deadline: _undoDate),
                      child: const Text('撤销'),
                    ),
                  IconButton(
                    tooltip: '刷新待办',
                    onPressed: waiting || !here ? null : _load,
                    icon: const Icon(Icons.refresh_rounded, size: 20),
                  ),
                  IconButton(
                    tooltip: '快速添加待办',
                    key: const ValueKey('kb-tasks-new'),
                    icon: const Icon(Icons.add_rounded),
                    onPressed: !here || _saving
                        ? null
                        : () async {
                            final saved = await showKbCapture(
                              context,
                              ref,
                              tasks: true,
                            );
                            if (saved && mounted) {
                              _filter = false;
                              _due = null;
                              _folder = null;
                              _search.reset();
                              await _load(reset: true);
                            }
                          },
                  ),
                ],
              ),
            ),
            const PigcodeHairline(),
            if (!here)
              const Expanded(child: Center(child: Text('知识库已切换，请返回后重新打开。')))
            else ...[
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 12, 16, 0),
                child: TextField(
                  key: const ValueKey('kb-tasks-query'),
                  controller: _search,
                  maxLines: 1,
                  onSubmitted: (_) {
                    if (!_search.composing) unawaited(_load(reset: true));
                  },
                  textInputAction: TextInputAction.search,
                  style: TextStyle(fontSize: 14.5, color: c.textPrimary),
                  decoration: InputDecoration(
                    isDense: true,
                    hintText: '搜索待办或来源笔记',
                    filled: true,
                    fillColor: c.field,
                    prefixIcon: IconButton(
                      key: const ValueKey('kb-tasks-folder'),
                      tooltip: '筛选来源目录',
                      icon: Icon(
                        _folder == null ? Icons.folder_outlined : Icons.folder,
                        size: 19,
                        color: c.textSecondary,
                      ),
                      onPressed: _saving ? null : () => _chooseFolder(state),
                    ),
                    border: OutlineInputBorder(
                      borderSide: BorderSide.none,
                      borderRadius: BorderRadius.circular(10),
                    ),
                    suffixIcon: _search.text.isEmpty
                        ? null
                        : IconButton(
                            tooltip: '清除搜索',
                            icon: const Icon(Icons.cancel_outlined, size: 18),
                            onPressed: () {
                              _search.reset();
                              unawaited(_load(reset: true));
                            },
                          ),
                  ),
                ),
              ),
              if (_folder case final path?)
                Padding(
                  padding: const EdgeInsets.only(left: 18, right: 12),
                  child: Row(
                    children: [
                      Expanded(
                        child: Text(
                          '来源 · $path',
                          style: TextStyle(
                            fontSize: 13,
                            color: c.textSecondary,
                          ),
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                      IconButton(
                        onPressed: () {
                          _folder = null;
                          unawaited(_load(reset: true));
                        },
                        tooltip: '清除来源目录',
                        icon: const Icon(Icons.close_rounded, size: 16),
                      ),
                    ],
                  ),
                ),
              Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 12,
                  vertical: 4,
                ),
                child: Wrap(
                  children: [
                    segment('未完成', 'open', false, remaining),
                    segment('今天', 'today', false, page?.dueToday, due: 'today'),
                    segment(
                      '逾期',
                      'overdue',
                      false,
                      page?.overdue,
                      due: 'overdue',
                    ),
                    segment('已完成', 'done', true, completed),
                    segment('全部', 'all', null, total),
                  ],
                ),
              ),
              SizedBox(
                height: 1.5,
                child: waiting
                    ? LinearProgressIndicator(
                        color: c.textMuted,
                        backgroundColor: c.hairline,
                      )
                    : null,
              ),
              if (!online)
                Padding(
                  padding: const EdgeInsets.fromLTRB(16, 8, 16, 6),
                  child: Text(
                    '离线 · 仅显示这台设备已缓存的笔记，连接后可勾选。',
                    style: TextStyle(color: c.textSecondary, fontSize: 13),
                  ),
                ),
              if (_error != null)
                Padding(
                  padding: const EdgeInsets.all(16),
                  child: Text(
                    _error!,
                    style: TextStyle(color: c.danger, fontSize: 13),
                  ),
                ),
              Expanded(
                child: RefreshIndicator(
                  onRefresh: _load,
                  child: ListView.builder(
                    controller: _scroll,
                    keyboardDismissBehavior:
                        ScrollViewKeyboardDismissBehavior.onDrag,
                    physics: const AlwaysScrollableScrollPhysics(),
                    padding: const EdgeInsets.only(bottom: 30),
                    itemCount: items.length + 1,
                    itemBuilder: (context, i) {
                      if (i == items.length) {
                        if (page?.nextOffset != null) {
                          return TextButton(
                            key: const ValueKey('kb-tasks-more'),
                            onPressed: waiting ? null : () => _load(more: true),
                            child: const Text('加载更多'),
                          );
                        }
                        if (items.isNotEmpty || _loading || _error != null) {
                          return const SizedBox.shrink();
                        }
                        return Padding(
                          padding: const EdgeInsets.symmetric(
                            horizontal: 20,
                            vertical: 48,
                          ),
                          child: Text(
                            _query.isNotEmpty
                                ? '没有匹配的待办'
                                : _due == 'today'
                                ? '今天没有到期的待办'
                                : _due == 'overdue'
                                ? '没有逾期的待办'
                                : total == 0
                                ? '在笔记中输入「- [ ] 任务内容」，保存后即可在这里查看。'
                                : _filter == false
                                ? '待办已全部完成'
                                : '还没有完成的待办',
                            textAlign: TextAlign.center,
                            style: TextStyle(color: c.textSecondary),
                          ),
                        );
                      }
                      final item = items[i];
                      final first =
                          i == 0 || items[i - 1].relPath != item.relPath;
                      final label = _display(item.label);
                      return Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          if (first)
                            Padding(
                              padding: const EdgeInsets.fromLTRB(18, 16, 14, 9),
                              child: Row(
                                children: [
                                  Icon(
                                    Icons.description_outlined,
                                    size: 16,
                                    color: c.textMuted,
                                  ),
                                  const SizedBox(width: 7),
                                  Expanded(
                                    child: Text(
                                      item.relPath
                                          .replaceFirst(
                                            RegExp(
                                              r'\.md$',
                                              caseSensitive: false,
                                            ),
                                            '',
                                          )
                                          .replaceAll('/', ' / '),
                                      maxLines: 2,
                                      overflow: TextOverflow.ellipsis,
                                      style: TextStyle(
                                        fontSize: 13,
                                        fontWeight: FontWeight.w500,
                                        color: c.textSecondary,
                                      ),
                                    ),
                                  ),
                                ],
                              ),
                            ),
                          const PigcodeHairline(indent: 16),
                          Row(
                            children: [
                              Checkbox(
                                key: ValueKey('kb-tasks-box-$i'),
                                semanticLabel: item.checked
                                    ? '重新打开，$label'
                                    : '标为完成，$label',
                                value: item.checked,
                                activeColor: c.primaryBg,
                                checkColor: c.primaryFg,
                                shape: RoundedRectangleBorder(
                                  borderRadius: BorderRadius.circular(5),
                                ),
                                onChanged: canWrite
                                    ? (_) => _toggle(
                                        KbTaskSetCheckedParams(
                                          kbId: widget.library.id,
                                          relPath: item.relPath,
                                          blockIndex: item.blockIndex,
                                          expectedSha256: item.contentSha256,
                                          baseRevision: item.revision,
                                          checked: !item.checked,
                                        ),
                                      )
                                    : null,
                              ),
                              Expanded(
                                child: InkWell(
                                  key: ValueKey('kb-tasks-source-$i'),
                                  onTap: waiting ? null : () => _open(item),
                                  child: ConstrainedBox(
                                    constraints: const BoxConstraints(
                                      minHeight: 48,
                                    ),
                                    child: Padding(
                                      padding: const EdgeInsets.symmetric(
                                        vertical: 10,
                                      ),
                                      child: Row(
                                        children: [
                                          Expanded(
                                            child: Text(
                                              label,
                                              style: TextStyle(
                                                height: 1.5,
                                                fontSize: 15,
                                                color: item.checked
                                                    ? c.textSecondary
                                                    : c.textPrimary,
                                              ),
                                            ),
                                          ),
                                          const SizedBox(width: 4),
                                        ],
                                      ),
                                    ),
                                  ),
                                ),
                              ),
                              if (page?.dueToday != null)
                                TextButton(
                                  key: ValueKey('kb-tasks-date-$i'),
                                  style: TextButton.styleFrom(
                                    minimumSize: const Size(44, 44),
                                    foregroundColor:
                                        !item.checked &&
                                            item.dueDate != null &&
                                            item.dueDate!.compareTo(
                                                  kbIsoDay(now),
                                                ) <
                                                0
                                        ? c.danger
                                        : c.textSecondary,
                                  ),
                                  onPressed: canWrite
                                      ? () async {
                                          final pick = await kbChooseDeadline(
                                            context,
                                            now,
                                            item.dueDate,
                                          );
                                          if (pick == null ||
                                              !mounted ||
                                              pick.value == item.dueDate) {
                                            return;
                                          }
                                          await _toggle(
                                            KbTaskSetCheckedParams(
                                              kbId: widget.library.id,
                                              relPath: item.relPath,
                                              blockIndex: item.blockIndex,
                                              expectedSha256:
                                                  item.contentSha256,
                                              baseRevision: item.revision,
                                              checked: item.checked,
                                            ),
                                            deadline: pick,
                                            previous: (value: item.dueDate),
                                          );
                                        }
                                      : null,
                                  child: item.dueDate == null
                                      ? const Icon(
                                          Icons.calendar_today_outlined,
                                          size: 16,
                                          semanticLabel: '设置到期日',
                                        )
                                      : Text(
                                          kbDayLabel(item.dueDate!, now),
                                          style: const TextStyle(fontSize: 13),
                                        ),
                                ),
                              const SizedBox(width: 8),
                            ],
                          ),
                        ],
                      );
                    },
                  ),
                ),
              ),
            ],
          ],
        ),
      ),
    );
  }
}
