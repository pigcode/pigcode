import 'dart:async';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';
import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/kb.dart';
import 'kb_capture.dart';

class KbTasksPage extends ConsumerStatefulWidget {
  const KbTasksPage({super.key, required this.library, required this.onOpen});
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
  final _search = TextEditingController();
  final _scroll = ScrollController();
  Timer? _debounce;
  bool? _filter = false;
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
            query: _search.text,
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
          .applyTask(widget.library, params);
      if (!mounted) {
        return;
      }
      _undo = undoing ? null : undo;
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

  void _choose(bool? checked) {
    if (_filter == checked || _saving) {
      return;
    }
    _filter = checked;
    unawaited(_load(reset: true));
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
    Widget segment(String label, String key, bool? value, int? count) {
      final selected = _filter == value;
      return Flexible(
        child: Semantics(
          selected: selected,
          child: TextButton(
            key: ValueKey('kb-tasks-$key'),
            style: TextButton.styleFrom(
              minimumSize: const Size(0, 38),
              padding: const EdgeInsets.symmetric(horizontal: 9),
              foregroundColor: selected ? c.textPrimary : c.textSecondary,
              backgroundColor: selected ? c.selected : null,
              shape: RoundedRectangleBorder(
                borderRadius: BorderRadius.circular(9),
              ),
            ),
            onPressed: () => _choose(value),
            child: Text(
              count == null ? label : '$label $count',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(fontSize: 13, fontWeight: FontWeight.w500),
            ),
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
                  if (_undo != null && canWrite)
                    TextButton(
                      key: const ValueKey('kb-tasks-undo'),
                      onPressed: () => _toggle(_undo!, undoing: true),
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
                              _search.clear();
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
                  onChanged: (_) => _schedule(reset: true),
                  onSubmitted: (_) => unawaited(_load(reset: true)),
                  textInputAction: TextInputAction.search,
                  style: TextStyle(fontSize: 14.5, color: c.textPrimary),
                  decoration: InputDecoration(
                    isDense: true,
                    hintText: '搜索待办或来源笔记',
                    filled: true,
                    fillColor: c.field,
                    prefixIcon: const Icon(Icons.search, size: 19),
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
                              _search.clear();
                              unawaited(_load(reset: true));
                            },
                          ),
                  ),
                ),
              ),
              Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 12,
                  vertical: 4,
                ),
                child: Row(
                  children: [
                    segment('未完成', 'open', false, remaining),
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
                            _search.text.isNotEmpty
                                ? '没有匹配的待办'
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
                                          const SizedBox(width: 8),
                                          Icon(
                                            Icons.chevron_right_rounded,
                                            size: 18,
                                            color: c.textMuted,
                                          ),
                                          const SizedBox(width: 12),
                                        ],
                                      ),
                                    ),
                                  ),
                                ),
                              ),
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
