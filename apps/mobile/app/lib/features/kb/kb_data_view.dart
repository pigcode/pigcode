import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';
import 'package:pigcode_transport/pigcode_transport.dart'
    show RpcRemoteException;

import '../../app/theme.dart';
import '../../state/kb.dart';
import 'kb_editor_view.dart';
import 'kb_property_value.dart';

part 'kb_board_window.dart';

/// Builds a default ad-hoc Data View displaying all notes in the active KB.
KbDataView buildDefaultAllNotesView({
  List<KbNoteType> noteTypes = const <KbNoteType>[],
}) {
  String? defaultGroupBy;
  final cols = <String>[];
  for (final t in noteTypes) {
    for (final f in t.fields) {
      if (!cols.contains(f.key) && cols.length < 4) {
        cols.add(f.key);
      }
      if (defaultGroupBy == null && f.kind == KbFieldKind.select) {
        defaultGroupBy = f.key;
      }
    }
  }
  return KbDataView(
    slug: '_all',
    name: '所有笔记',
    schemaVersion: 1,
    layout: KbViewLayout.table,
    source: const KbViewSource(),
    columns: cols,
    groupBy: defaultGroupBy ?? r'$folder',
    sort: const <KbSortRule>[
      KbSortRule(field: r'$updated_at', dir: KbSortDirection.desc),
    ],
  );
}

/// Only change the fields offered by this editor. In particular, editing
/// a type's name must not flatten its select labels or reset its template.
KbNoteType kbEditedNoteType({
  required KbNoteType? initial,
  required String slug,
  required String name,
  required String fieldKey,
  required KbFieldKind fieldKind,
  required String optionsText,
}) {
  final fields = List<KbFieldDef>.of(initial?.fields ?? const []);
  if (fieldKey.isNotEmpty) {
    final old = fields.where((f) => f.key == fieldKey).firstOrNull;
    final options = <KbSelectOption>[];
    if (fieldKind == KbFieldKind.select ||
        fieldKind == KbFieldKind.multiSelect) {
      final choices = optionsText
          .split(RegExp('[,，]'))
          .map((s) => s.trim())
          .where((s) => s.isNotEmpty)
          .toSet();
      for (final value in choices) {
        options.add(
          old?.options.where((o) => o.value == value).firstOrNull ??
              KbSelectOption(label: value, value: value),
        );
      }
    }
    final next = KbFieldDef(
      key: fieldKey,
      kind: fieldKind,
      label: old?.label ?? fieldKey,
      options: options,
      required: old?.required ?? false,
      multiple: old?.multiple ?? (fieldKind == KbFieldKind.multiSelect),
      description: old?.description,
      targetTypes: old?.targetTypes ?? const [],
      defaultValue: old?.defaultValue,
    );
    if (old == null) {
      fields.add(next);
    } else {
      fields[fields.indexOf(old)] = next;
    }
  }
  return KbNoteType(
    slug: initial?.slug ?? slug,
    name: name,
    schemaVersion: initial?.schemaVersion ?? 1,
    fields: fields,
    icon: initial?.icon,
    color: initial?.color,
    defaultFolder: initial?.defaultFolder,
    defaultTemplate: initial?.defaultTemplate,
  );
}

/// Full-screen 3-layout Declarative Data View page (`表格` / `卡片` / `看板`)
/// preserving Obsidian Mobile Simplicity with a single `44pt` top bar and live
/// `kb.view.query` + `kb.note.update` persistence.
class KbDataViewPage extends ConsumerStatefulWidget {
  const KbDataViewPage({
    super.key,
    required this.initialView,
    this.isSavedView = true,
    this.onNavigateToHosts,
    this.onNavigateToThreads,
  });

  final KbDataView initialView;
  final bool isSavedView;
  final VoidCallback? onNavigateToHosts;
  final VoidCallback? onNavigateToThreads;

  @override
  ConsumerState<KbDataViewPage> createState() => _KbDataViewPageState();
}

class _KbDataViewPageState extends ConsumerState<KbDataViewPage> {
  late KbDataView _view;
  late bool _isSavedView;
  KbDataView? _savedDefinition;
  KbViewQueryResult? _result;
  bool _loading = true;
  bool _loadFailed = false;
  int _generation = 0;
  late final KbId? _kbId;
  String? _mutatingNotePath;

  @override
  void initState() {
    super.initState();
    _kbId = ref.read(kbProvider).activeKbId;
    _host = ref.read(kbProvider).hostId;
    _view = widget.initialView;
    _isSavedView = widget.isSavedView;
    _savedDefinition = _isSavedView ? _view : null;
    Future<void>.microtask(_runQuery);
  }

  late final HostId? _host;
  final _keyword = TextEditingController();
  Timer? _pending;
  _BoardWindow? _window;
  bool _legacy = false;
  bool get _board => _view.layout == KbViewLayout.board;
  KbRpcClient? get _client =>
      _host == null ? null : ref.read(kbProvider.notifier).scopedClient(_host);

  @override
  void dispose() {
    _pending?.cancel();
    _keyword.dispose();
    super.dispose();
  }

  void _filterChanged(String _) {
    _pending?.cancel();
    if (!_keyword.value.composing.isCollapsed) return;
    setState(() {
      _generation++;
      _loading = true;
      _window = null;
      _result = null;
      _loadFailed = false;
    });
    _pending = Timer(
      const Duration(milliseconds: 200),
      () => unawaited(_runQuery()),
    );
  }

  Future<void> _runQuery() async {
    if (!mounted) return;
    _pending?.cancel();
    final generation = ++_generation;
    final kbId = _kbId;
    final client = _client;
    bool current() =>
        mounted &&
        generation == _generation &&
        identical(client, _client) &&
        ref.read(kbProvider).hostId == _host;
    setState(() {
      _loading = true;
      _loadFailed = false;
      _window = null;
      _result = null;
    });
    if (kbId == null || client == null) {
      setState(() {
        _loading = false;
        _loadFailed = true;
      });
      return;
    }
    if (_board && !_legacy) {
      // Older saved definitions can omit groupBy. Pin the inferred field to
      // this cursor series without modifying the definition on disk.
      final field = _resolveBoardGroupField(ref.read(kbProvider));
      final request = _view.groupBy == field
          ? _view
          : KbDataView.fromJson({..._view.toJson(), 'groupBy': field});
      final query = _BoardWindow(client, kbId, request, _keyword.text.trim());
      try {
        await query.first();
        if (!current()) return;
        setState(() {
          _result = query.result;
          _window = query;
          _loading = false;
        });
        return;
      } catch (error) {
        if (!current()) return;
        if (error is RpcRemoteException &&
            error.code == ErrorCode.methodNotFound) {
          _legacy = true;
        } else {
          setState(() {
            _loading = false;
            _loadFailed = true;
          });
          return;
        }
      }
    }
    final res = await ref
        .read(kbProvider.notifier)
        .queryCompleteDataView(kbId: kbId, view: _view, current: current);
    if (!current()) return;
    setState(() {
      _result = res;
      _loading = false;
      _loadFailed = res == null;
    });
  }

  Future<void> _more(_BoardWindow page, String? key) async {
    if (!mounted ||
        _window != page ||
        page.busy.contains(key) ||
        !page.hasNext(key) ||
        !identical(page.client, _client)) {
      return;
    }
    final fetch = page.more(key);
    setState(() {});
    await fetch;
    if (!mounted || _window != page || !identical(page.client, _client)) return;
    setState(() => _result = page.result);
  }

  Widget _boardFilter(PigcodeColors colors) {
    final page = _window;
    return Padding(
      padding: const EdgeInsets.fromLTRB(14, 8, 10, 0),
      child: Row(
        children: [
          Expanded(
            child: TextField(
              controller: _keyword,
              key: const ValueKey('kb-board-search'),
              textInputAction: TextInputAction.search,
              onChanged: _filterChanged,
              onSubmitted: (_) => unawaited(_runQuery()),
              decoration: InputDecoration(
                isDense: true,
                hintText: '筛选全部卡片',
                prefixIcon: const Icon(Icons.search, size: 18),
                suffixIcon: _keyword.text.isEmpty
                    ? null
                    : IconButton(
                        tooltip: '清除筛选',
                        onPressed: () {
                          _keyword.clear();
                          unawaited(_runQuery());
                        },
                        icon: const Icon(Icons.close, size: 16),
                      ),
              ),
            ),
          ),
          if (page != null) ...[
            const SizedBox(width: 10),
            Text(
              page.text.isEmpty
                  ? '共 ${page.total} 张'
                  : '${page.total} / ${page.sourceCount}',
              style: TextStyle(fontSize: 12, color: colors.textSecondary),
            ),
          ],
          IconButton(
            key: const ValueKey('kb-board-refresh'),
            tooltip: '刷新看板',
            onPressed: _runQuery,
            icon: Icon(Icons.refresh, size: 18, color: colors.textSecondary),
          ),
        ],
      ),
    );
  }

  Widget _moreButton(_BoardWindow page, String? key) {
    final stale = page.expired.contains(key);
    if (page.busy.contains(key)) {
      return const Center(
        child: Padding(
          padding: EdgeInsets.all(12),
          child: SizedBox.square(
            dimension: 16,
            child: CircularProgressIndicator(strokeWidth: 2),
          ),
        ),
      );
    }
    return TextButton(
      key: ValueKey('kb-board-more-$key'),
      onPressed: stale ? _runQuery : () => _more(page, key),
      child: Text(
        stale
            ? '内容已变化，刷新看板'
            : page.failed.contains(key)
            ? '加载失败，重试本列'
            : '加载更多',
      ),
    );
  }

  String _resolveBoardGroupField(KbState kbState) {
    final existing = _view.groupBy?.trim();
    if (existing != null && existing.isNotEmpty) {
      return existing;
    }
    final matchingTypes = _view.source.noteTypes.isNotEmpty
        ? kbState.noteTypes.where(
            (t) => _view.source.noteTypes.contains(t.slug),
          )
        : kbState.noteTypes;
    for (final t in matchingTypes) {
      for (final f in t.fields) {
        if (f.kind == KbFieldKind.select) {
          return f.key;
        }
      }
    }
    return r'$folder';
  }

  KbFieldDef? _findFieldDef(KbState kbState, String fieldKey) {
    final preferredTypes = _view.source.noteTypes;
    if (preferredTypes.isNotEmpty) {
      for (final t in kbState.noteTypes) {
        if (preferredTypes.contains(t.slug)) {
          for (final f in t.fields) {
            if (f.key == fieldKey) {
              return f;
            }
          }
        }
      }
    }
    for (final t in kbState.noteTypes) {
      for (final f in t.fields) {
        if (f.key == fieldKey) {
          return f;
        }
      }
    }
    return null;
  }

  List<String> _resolveVisibleColumns(KbState kbState) {
    final cols = <String>[];
    final sourceCols = _view.columns.isNotEmpty
        ? _view.columns
        : (_result?.columns ?? const <String>[]);
    for (final c in sourceCols) {
      if (c != 'title' &&
          c != r'$title' &&
          c != 'relPath' &&
          !cols.contains(c)) {
        cols.add(c);
      }
    }
    if (cols.isEmpty) {
      final matchingTypes = _view.source.noteTypes.isNotEmpty
          ? kbState.noteTypes.where(
              (t) => _view.source.noteTypes.contains(t.slug),
            )
          : kbState.noteTypes;
      for (final t in matchingTypes) {
        for (final f in t.fields) {
          if (!cols.contains(f.key) && cols.length < 4) {
            cols.add(f.key);
          }
        }
      }
    }
    if (cols.isEmpty) {
      cols.addAll(const <String>[r'$folder', r'$tags']);
    }
    return cols;
  }

  Map<String, Object?> _rowValuesMap(KbViewRow row) {
    final raw = row.values;
    if (raw is Map<String, Object?>) {
      return raw;
    }
    if (raw is Map<Object?, Object?>) {
      return raw.cast<String, Object?>();
    }
    return const <String, Object?>{};
  }

  Object? _cellValue(KbViewRow row, String col) {
    if (col == r'$folder' || col == 'folder') {
      return row.note.folder;
    }
    if (col == r'$tags' || col == 'tags') {
      return row.note.tags;
    }
    if (col == r'$type' || col == 'type') {
      return row.note.noteType;
    }
    if (col == r'$updated_at') {
      return row.note.updatedAt;
    }
    return _rowValuesMap(row)[col];
  }

  String _formatCellValue(Object? value, KbFieldDef? def) {
    if (value == null) {
      return '—';
    }
    if (value is bool) {
      return value ? '是' : '否';
    }
    if (value is List) {
      if (value.isEmpty) {
        return '—';
      }
      return value.map((e) => e.toString()).join(', ');
    }
    final rawStr = value.toString();
    if (def != null && def.kind == KbFieldKind.select) {
      for (final opt in def.options) {
        if (opt.value == rawStr) {
          return opt.label;
        }
      }
    }
    return rawStr.isEmpty ? '—' : rawStr;
  }

  String _columnLabel(KbState kbState, String col) {
    return switch (col) {
      r'$folder' || 'folder' => '目录',
      r'$tags' || 'tags' => '标签',
      r'$type' || 'type' => '类型',
      r'$updated_at' => '更新时间',
      r'$created_at' => '创建时间',
      _ => _findFieldDef(kbState, col)?.label ?? col,
    };
  }

  void _switchLayout(KbViewLayout next, KbState kbState) {
    if (_view.layout == next) {
      return;
    }
    final groupBy = next == KbViewLayout.board
        ? _resolveBoardGroupField(kbState)
        : _view.groupBy;
    setState(() {
      _view = KbDataView(
        slug: _view.slug,
        name: _view.name,
        schemaVersion: _view.schemaVersion,
        layout: next,
        source: _view.source,
        columns: _view.columns,
        filter: _view.filter,
        groupBy: groupBy,
        sort: _view.sort,
      );
    });
    unawaited(_runQuery());
  }

  void _toggleSortColumn(String col) {
    final current = _view.sort.isNotEmpty ? _view.sort.first : null;
    final nextDir =
        current != null &&
            current.field == col &&
            current.dir == KbSortDirection.asc
        ? KbSortDirection.desc
        : KbSortDirection.asc;
    setState(() {
      _view = KbDataView(
        slug: _view.slug,
        name: _view.name,
        schemaVersion: _view.schemaVersion,
        layout: _view.layout,
        source: _view.source,
        columns: _view.columns,
        filter: _view.filter,
        groupBy: _view.groupBy,
        sort: <KbSortRule>[KbSortRule(field: col, dir: nextDir)],
      );
    });
    unawaited(_runQuery());
  }

  Future<void> _openNotePath(String relPath) async {
    final tab = await ref
        .read(kbProvider.notifier)
        .openNote(relPath, kbId: _kbId);
    if (tab != null && mounted) {
      await Navigator.of(context).push<void>(
        MaterialPageRoute<void>(
          builder: (_) => KbNoteEditorPage(
            onNavigateToHosts: widget.onNavigateToHosts,
            onNavigateToThreads: widget.onNavigateToThreads == null
                ? null
                : () {
                    Navigator.of(context).popUntil((route) => route.isFirst);
                    widget.onNavigateToThreads!();
                  },
          ),
        ),
      );
      if (mounted) {
        unawaited(_runQuery());
      }
    }
  }

  Future<void> _createMatchingNote() async {
    final notifier = ref.read(kbProvider.notifier);
    if (_kbId == null) return;
    if (ref.read(kbProvider).activeKbId != _kbId) {
      await notifier.selectKb(_kbId);
    }
    if (!mounted || ref.read(kbProvider).activeKbId != _kbId) return;
    final folder = _view.source.folderPrefix;
    final noteType = _view.source.noteTypes.isNotEmpty
        ? _view.source.noteTypes.first
        : null;
    final tags = _view.source.tags;

    final tab = await notifier.createBlankNote(
      folderPrefix: folder,
      noteType: noteType,
      tags: tags,
    );
    if (tab != null && mounted) {
      await Navigator.of(context).push<void>(
        MaterialPageRoute<void>(
          builder: (_) => KbNoteEditorPage(
            autofocusInlineTitle: true,
            onNavigateToHosts: widget.onNavigateToHosts,
            onNavigateToThreads: widget.onNavigateToThreads == null
                ? null
                : () {
                    Navigator.of(context).popUntil((route) => route.isFirst);
                    widget.onNavigateToThreads!();
                  },
          ),
        ),
      );
      if (mounted) {
        unawaited(_runQuery());
      }
    }
  }

  Future<void> _editCell(KbViewRow row, String col, KbFieldDef? def) async {
    if (col.startsWith(r'$')) {
      return;
    }
    final currentVal = _cellValue(row, col);
    final notifier = ref.read(kbProvider.notifier);

    if (def?.kind == KbFieldKind.boolean) {
      final nextBool = !(currentVal == true || currentVal == 'true');
      setState(() => _mutatingNotePath = row.note.relPath);
      await notifier.updateNotePropertiesByPath(
        kbId: _kbId,
        relPath: row.note.relPath,
        baseRevision: row.note.revision,
        propertiesPatch: <String, Object?>{col: nextBool},
      );
      if (mounted) {
        setState(() => _mutatingNotePath = null);
        await _runQuery();
      }
      return;
    }

    if (def != null &&
        def.kind == KbFieldKind.select &&
        def.options.isNotEmpty) {
      final colors = PigcodeColors.of(context);
      final chosen = await showModalBottomSheet<String?>(
        context: context,
        builder: (sheetCtx) => SafeArea(
          top: false,
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Padding(
                padding: const EdgeInsets.fromLTRB(20, 14, 20, 10),
                child: Text(
                  '${kbFilenameStem(row.note.relPath)} · ${def.label}',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: 15,
                    fontWeight: FontWeight.w600,
                    color: colors.textPrimary,
                  ),
                ),
              ),
              const PigcodeHairline(),
              for (final opt in def.options) ...<Widget>[
                ListTile(
                  key: ValueKey<String>('kb-cell-option-${opt.value}'),
                  dense: true,
                  title: Text(opt.label),
                  trailing: currentVal?.toString() == opt.value
                      ? Icon(
                          Icons.check_rounded,
                          size: 18,
                          color: colors.textPrimary,
                        )
                      : null,
                  onTap: () => Navigator.of(sheetCtx).pop(opt.value),
                ),
                const PigcodeHairline(indent: 16),
              ],
              ListTile(
                key: const ValueKey<String>('kb-cell-option-clear'),
                dense: true,
                title: Text('清除属性', style: TextStyle(color: colors.textMuted)),
                onTap: () => Navigator.of(sheetCtx).pop(''),
              ),
              const SizedBox(height: 8),
            ],
          ),
        ),
      );
      if (chosen == null || !mounted) {
        return;
      }
      setState(() => _mutatingNotePath = row.note.relPath);
      await notifier.updateNotePropertiesByPath(
        kbId: _kbId,
        relPath: row.note.relPath,
        baseRevision: row.note.revision,
        propertiesPatch: <String, Object?>{col: chosen.isEmpty ? null : chosen},
      );
      if (mounted) {
        setState(() => _mutatingNotePath = null);
        await _runQuery();
      }
      return;
    }

    // Generic text / number / date / url inline dialog editor.
    final ctrl = TextEditingController(text: kbPropertyText(currentVal));
    final submitted = await showDialog<String?>(
      context: context,
      builder: (dlgCtx) => AlertDialog(
        title: Text('编辑 ${def?.label ?? col}'),
        content: TextField(
          key: const ValueKey<String>('kb-cell-edit-input'),
          controller: ctrl,
          autofocus: true,
          keyboardType: def?.kind == KbFieldKind.number
              ? const TextInputType.numberWithOptions(decimal: true)
              : TextInputType.text,
          decoration: InputDecoration(
            hintText: def?.kind == KbFieldKind.date
                ? 'YYYY-MM-DD'
                : '输入新值（留空清除）',
          ),
        ),
        actions: <Widget>[
          TextButton(
            onPressed: () => Navigator.of(dlgCtx).pop(),
            child: const Text('取消'),
          ),
          FilledButton(
            key: const ValueKey<String>('kb-cell-edit-save'),
            onPressed: () => Navigator.of(dlgCtx).pop(ctrl.text.trim()),
            child: const Text('保存'),
          ),
        ],
      ),
    );
    ctrl.dispose();
    if (submitted == null || !mounted) {
      return;
    }
    if (submitted == kbPropertyText(currentVal)) return;
    Object? parsedValue;
    try {
      parsedValue = kbPropertyFromText(
        col,
        submitted,
        original: currentVal,
        field: def,
      );
    } on FormatException catch (err) {
      ScaffoldMessenger.maybeOf(
        context,
      )?.showSnackBar(SnackBar(content: Text(err.message)));
      return;
    }
    setState(() => _mutatingNotePath = row.note.relPath);
    await notifier.updateNotePropertiesByPath(
      kbId: _kbId,
      relPath: row.note.relPath,
      baseRevision: row.note.revision,
      propertiesPatch: <String, Object?>{col: parsedValue},
    );
    if (mounted) {
      setState(() => _mutatingNotePath = null);
      await _runQuery();
    }
  }

  Future<void> _moveBoardCard({
    required KbViewRow row,
    required String groupField,
    required String? targetKey,
  }) async {
    final notifier = ref.read(kbProvider.notifier);
    setState(() => _mutatingNotePath = row.note.relPath);
    try {
      if (groupField == r'$folder' || groupField == 'folder') {
        final fileName = row.note.relPath.split('/').last;
        final destFolder = (targetKey ?? '').trim().replaceAll(
          RegExp(r'^/+|/+$'),
          '',
        );
        final nextPath = destFolder.isEmpty
            ? fileName
            : '$destFolder/$fileName';
        if (nextPath != row.note.relPath) {
          await notifier.renameNote(
            sourceKbId: _kbId,
            fromRelPath: row.note.relPath,
            toRelPath: nextPath,
          );
        }
      } else {
        await notifier.updateNotePropertiesByPath(
          kbId: _kbId,
          relPath: row.note.relPath,
          baseRevision: row.note.revision,
          propertiesPatch: <String, Object?>{
            groupField: (targetKey == null || targetKey.isEmpty)
                ? null
                : targetKey,
          },
        );
      }
    } finally {
      if (mounted) {
        setState(() => _mutatingNotePath = null);
        await _runQuery();
      }
    }
  }

  Future<void> _showBoardMoveSheet({
    required KbViewRow row,
    required String groupField,
    required List<({String? key, String label})> columns,
    required String? currentColumnKey,
  }) async {
    final colors = PigcodeColors.of(context);
    final chosen = await showModalBottomSheet<({bool picked, String? key})>(
      context: context,
      builder: (sheetCtx) => SafeArea(
        top: false,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Padding(
              padding: const EdgeInsets.fromLTRB(20, 14, 20, 10),
              child: Text(
                '移动「${kbFilenameStem(row.note.relPath)}」到…',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  fontSize: 15,
                  fontWeight: FontWeight.w600,
                  color: colors.textPrimary,
                ),
              ),
            ),
            const PigcodeHairline(),
            for (final col in columns) ...<Widget>[
              ListTile(
                key: ValueKey<String>(
                  'kb-board-move-target-${col.key ?? 'none'}',
                ),
                dense: true,
                title: Text(col.label),
                trailing: col.key == currentColumnKey
                    ? Icon(
                        Icons.check_rounded,
                        size: 18,
                        color: colors.textPrimary,
                      )
                    : null,
                onTap: () =>
                    Navigator.of(sheetCtx).pop((picked: true, key: col.key)),
              ),
              const PigcodeHairline(indent: 16),
            ],
            const SizedBox(height: 8),
          ],
        ),
      ),
    );
    if (chosen != null && chosen.picked && chosen.key != currentColumnKey) {
      await _moveBoardCard(
        row: row,
        groupField: groupField,
        targetKey: chosen.key,
      );
    }
  }

  Future<void> _showFilterConfigSheet(KbState kbState) async {
    final colors = PigcodeColors.of(context);
    var selectedType = _view.source.noteTypes.isNotEmpty
        ? _view.source.noteTypes.first
        : null;
    final initialType = selectedType;
    var selectedFolder = _view.source.folderPrefix;
    var selectedGroupBy = _resolveBoardGroupField(kbState);
    final nameCtrl = TextEditingController(text: _view.name);

    final candidateGroupFields = <String>{
      r'$folder',
      for (final t in kbState.noteTypes)
        for (final f in t.fields)
          if (f.kind == KbFieldKind.select || f.kind == KbFieldKind.text) f.key,
    }.toList(growable: false);

    final action = await showModalBottomSheet<String>(
      context: context,
      isScrollControlled: true,
      builder: (sheetCtx) => StatefulBuilder(
        builder: (sheetCtx, setSheetState) => SafeArea(
          top: false,
          child: Padding(
            key: const ValueKey<String>('kb-view-config-sheet'),
            padding: EdgeInsets.fromLTRB(
              20,
              14,
              20,
              MediaQuery.viewInsetsOf(sheetCtx).bottom + 16,
            ),
            child: SingleChildScrollView(
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  Text(
                    '视图筛选与分组',
                    style: TextStyle(
                      fontSize: 16,
                      fontWeight: FontWeight.w600,
                      color: colors.textPrimary,
                    ),
                  ),
                  const SizedBox(height: 12),
                  TextField(
                    key: const ValueKey<String>('kb-view-name-input'),
                    controller: nameCtrl,
                    decoration: const InputDecoration(
                      labelText: '视图名称',
                      isDense: true,
                    ),
                  ),
                  if (kbState.noteTypes.isNotEmpty) ...<Widget>[
                    const SizedBox(height: 12),
                    Text(
                      '限定笔记类型',
                      style: TextStyle(fontSize: 12, color: colors.textMuted),
                    ),
                    const SizedBox(height: 6),
                    Wrap(
                      spacing: 6,
                      runSpacing: 6,
                      children: <Widget>[
                        ChoiceChip(
                          label: const Text(
                            '全部',
                            style: TextStyle(fontSize: 12),
                          ),
                          selected: selectedType == null,
                          onSelected: (_) =>
                              setSheetState(() => selectedType = null),
                        ),
                        for (final t in kbState.noteTypes)
                          ChoiceChip(
                            label: Text(
                              t.name,
                              style: const TextStyle(fontSize: 12),
                            ),
                            selected: selectedType == t.slug,
                            onSelected: (sel) => setSheetState(
                              () => selectedType = sel ? t.slug : null,
                            ),
                          ),
                      ],
                    ),
                  ],
                  if (kbState.folderPaths.isNotEmpty) ...<Widget>[
                    const SizedBox(height: 12),
                    Text(
                      '限定目录',
                      style: TextStyle(fontSize: 12, color: colors.textMuted),
                    ),
                    const SizedBox(height: 6),
                    Wrap(
                      spacing: 6,
                      runSpacing: 6,
                      children: <Widget>[
                        ChoiceChip(
                          label: const Text(
                            '全部',
                            style: TextStyle(fontSize: 12),
                          ),
                          selected: selectedFolder == null,
                          onSelected: (_) =>
                              setSheetState(() => selectedFolder = null),
                        ),
                        for (final f in kbState.folderPaths.take(10))
                          ChoiceChip(
                            label: Text(
                              f,
                              style: const TextStyle(fontSize: 12),
                            ),
                            selected: selectedFolder == f,
                            onSelected: (sel) => setSheetState(
                              () => selectedFolder = sel ? f : null,
                            ),
                          ),
                      ],
                    ),
                  ],
                  const SizedBox(height: 12),
                  Text(
                    '看板分组字段',
                    style: TextStyle(fontSize: 12, color: colors.textMuted),
                  ),
                  const SizedBox(height: 6),
                  Wrap(
                    spacing: 6,
                    runSpacing: 6,
                    children: <Widget>[
                      for (final field in candidateGroupFields)
                        ChoiceChip(
                          label: Text(
                            _columnLabel(kbState, field),
                            style: const TextStyle(fontSize: 12),
                          ),
                          selected: selectedGroupBy == field,
                          onSelected: (_) =>
                              setSheetState(() => selectedGroupBy = field),
                        ),
                    ],
                  ),
                  const SizedBox(height: 16),
                  Row(
                    children: <Widget>[
                      Expanded(
                        child: OutlinedButton(
                          key: const ValueKey<String>('kb-view-config-apply'),
                          onPressed: () => Navigator.of(sheetCtx).pop('apply'),
                          child: const Text('应用预览'),
                        ),
                      ),
                      const SizedBox(width: 8),
                      Expanded(
                        child: FilledButton(
                          key: const ValueKey<String>('kb-view-config-save'),
                          onPressed: () => Navigator.of(sheetCtx).pop('save'),
                          child: const Text('保存视图'),
                        ),
                      ),
                    ],
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
    final updatedName = nameCtrl.text.trim().isEmpty
        ? _view.name
        : nameCtrl.text.trim();
    nameCtrl.dispose();
    if (action == null || !mounted) {
      return;
    }

    final nextSlug = _isSavedView ? _view.slug : _slugifyViewName(updatedName);
    final nextView = KbDataView(
      slug: nextSlug,
      name: updatedName,
      schemaVersion: _view.schemaVersion,
      layout: _view.layout,
      source: KbViewSource(
        folderPrefix: selectedFolder,
        noteTypes: selectedType == initialType
            ? _view.source.noteTypes
            : selectedType != null
            ? <String>[selectedType!]
            : const <String>[],
        tags: _view.source.tags,
      ),
      columns: _view.columns,
      filter: _view.filter,
      groupBy: selectedGroupBy,
      sort: _view.sort,
    );
    setState(() => _view = nextView);
    if (action == 'save' && _kbId != null) {
      final saved = await ref
          .read(kbProvider.notifier)
          .upsertDataView(
            nextView,
            kbId: _kbId,
            expectedView: _savedDefinition,
            createOnly: !_isSavedView,
          );
      if (!mounted) return;
      if (saved != null) {
        setState(() {
          _view = saved;
          _savedDefinition = saved;
          _isSavedView = true;
        });
      } else {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text(
              ref.read(kbProvider).errorMessage ?? '视图尚未保存，当前保留预览设置。',
            ),
          ),
        );
      }
    }
    await _runQuery();
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final kbState = ref.watch(kbProvider);
    final result = _result;
    ref.listen(kbProvider.select((s) => (s.hostId, s.isOnline)), (
      before,
      after,
    ) {
      if (!mounted || !_board) return;
      if (after.$1 != _host || !after.$2) {
        setState(() {
          _generation++;
          _pending?.cancel();
          _loading = false;
          _window = null;
          _result = null;
          _loadFailed = true;
        });
      } else if (before != after) {
        _legacy = false;
        unawaited(_runQuery());
      }
    });
    return Scaffold(
      key: const ValueKey<String>('kb-data-view-page'),
      backgroundColor: colors.canvas,
      body: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          SafeArea(
            bottom: false,
            child: Container(
              height: 44,
              decoration: BoxDecoration(
                color: colors.canvas,
                border: Border(
                  bottom: BorderSide(color: colors.hairline, width: 0.5),
                ),
              ),
              padding: const EdgeInsets.symmetric(horizontal: 4),
              child: Row(
                children: <Widget>[
                  IconButton(
                    key: const ValueKey<String>('kb-view-back'),
                    tooltip: '返回知识库',
                    onPressed: () => Navigator.of(context).maybePop(),
                    icon: Icon(
                      Icons.chevron_left_rounded,
                      size: 24,
                      color: colors.textPrimary,
                    ),
                    visualDensity: VisualDensity.compact,
                  ),
                  Expanded(
                    child: Text(
                      _view.name,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 15.5,
                        fontWeight: FontWeight.w600,
                        color: colors.textPrimary,
                      ),
                    ),
                  ),
                  _LayoutIconButton(
                    key: const ValueKey<String>('kb-view-layout-table'),
                    tooltip: '表格',
                    icon: Icons.table_rows_outlined,
                    selected: _view.layout == KbViewLayout.table,
                    onTap: () => _switchLayout(KbViewLayout.table, kbState),
                  ),
                  _LayoutIconButton(
                    key: const ValueKey<String>('kb-view-layout-card'),
                    tooltip: '卡片',
                    icon: Icons.grid_view_outlined,
                    selected: _view.layout == KbViewLayout.card,
                    onTap: () => _switchLayout(KbViewLayout.card, kbState),
                  ),
                  _LayoutIconButton(
                    key: const ValueKey<String>('kb-view-layout-board'),
                    tooltip: '看板',
                    icon: Icons.view_kanban_outlined,
                    selected: _view.layout == KbViewLayout.board,
                    onTap: () => _switchLayout(KbViewLayout.board, kbState),
                  ),
                  IconButton(
                    key: const ValueKey<String>('kb-view-filter-button'),
                    tooltip: '筛选与分组',
                    onPressed: () => unawaited(_showFilterConfigSheet(kbState)),
                    icon: Icon(
                      Icons.tune_rounded,
                      size: 19,
                      color: colors.textSecondary,
                    ),
                    visualDensity: VisualDensity.compact,
                  ),
                  IconButton(
                    key: const ValueKey<String>('kb-view-add-note-button'),
                    tooltip: '新建匹配笔记',
                    onPressed: kbState.isOnline
                        ? () => unawaited(_createMatchingNote())
                        : null,
                    icon: Icon(
                      Icons.add_rounded,
                      size: 21,
                      color: colors.textSecondary,
                    ),
                    visualDensity: VisualDensity.compact,
                  ),
                ],
              ),
            ),
          ),
          if (_board && !_legacy) _boardFilter(colors),
          Expanded(
            child: _loading && result == null
                ? const Center(child: CircularProgressIndicator(strokeWidth: 2))
                : _loadFailed
                ? Center(
                    child: TextButton.icon(
                      onPressed: _runQuery,
                      icon: const Icon(Icons.refresh_rounded),
                      label: const Text('加载失败，点击重试'),
                    ),
                  )
                : result == null
                ? Center(
                    child: Text(
                      '暂无视图数据',
                      style: TextStyle(fontSize: 13.5, color: colors.textMuted),
                    ),
                  )
                : switch (_view.layout) {
                    KbViewLayout.table => _buildTable(colors, kbState, result),
                    KbViewLayout.card => _buildCards(colors, kbState, result),
                    KbViewLayout.board => _buildBoard(colors, kbState, result),
                    KbViewLayout.unknown => _buildTable(
                      colors,
                      kbState,
                      result,
                    ),
                  },
          ),
        ],
      ),
    );
  }

  List<KbViewRow> _flattenRows(KbViewQueryResult result) {
    if (result.rows.isNotEmpty) {
      return result.rows;
    }
    return <KbViewRow>[for (final g in result.groups) ...g.rows];
  }

  Widget _buildTable(
    PigcodeColors colors,
    KbState kbState,
    KbViewQueryResult result,
  ) {
    final rows = _flattenRows(result);
    final cols = _resolveVisibleColumns(kbState);
    if (rows.isEmpty) {
      return Center(
        child: Text(
          '当前视图暂无匹配笔记',
          style: TextStyle(fontSize: 13.5, color: colors.textMuted),
        ),
      );
    }

    final activeSort = _view.sort.isNotEmpty ? _view.sort.first : null;
    const titleColWidth = 176.0;
    const propColWidth = 128.0;
    final totalWidth = titleColWidth + cols.length * propColWidth + 32;

    return RefreshIndicator(
      onRefresh: _runQuery,
      child: SingleChildScrollView(
        key: const ValueKey<String>('kb-data-view-table'),
        scrollDirection: Axis.horizontal,
        child: SizedBox(
          width: totalWidth,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Container(
                height: 36,
                decoration: BoxDecoration(
                  color: colors.field,
                  border: Border(
                    bottom: BorderSide(color: colors.hairline, width: 0.5),
                  ),
                ),
                padding: const EdgeInsets.symmetric(horizontal: 16),
                child: Row(
                  children: <Widget>[
                    SizedBox(
                      width: titleColWidth,
                      child: InkWell(
                        key: const ValueKey<String>('kb-view-col-header-title'),
                        onTap: () => _toggleSortColumn(r'$title'),
                        child: Row(
                          children: <Widget>[
                            Text(
                              '标题',
                              style: TextStyle(
                                fontSize: 12,
                                fontWeight: FontWeight.w500,
                                color: colors.textSecondary,
                              ),
                            ),
                            if (activeSort?.field == r'$title')
                              Icon(
                                activeSort!.dir == KbSortDirection.asc
                                    ? Icons.arrow_upward_rounded
                                    : Icons.arrow_downward_rounded,
                                size: 13,
                                color: colors.textMuted,
                              ),
                          ],
                        ),
                      ),
                    ),
                    for (final col in cols)
                      SizedBox(
                        width: propColWidth,
                        child: InkWell(
                          key: ValueKey<String>('kb-view-col-header-$col'),
                          onTap: () => _toggleSortColumn(col),
                          child: Row(
                            children: <Widget>[
                              Flexible(
                                child: Text(
                                  _columnLabel(kbState, col),
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: TextStyle(
                                    fontSize: 12,
                                    fontWeight: FontWeight.w500,
                                    color: colors.textSecondary,
                                  ),
                                ),
                              ),
                              if (activeSort?.field == col)
                                Icon(
                                  activeSort!.dir == KbSortDirection.asc
                                      ? Icons.arrow_upward_rounded
                                      : Icons.arrow_downward_rounded,
                                  size: 13,
                                  color: colors.textMuted,
                                ),
                            ],
                          ),
                        ),
                      ),
                  ],
                ),
              ),
              Expanded(
                child: ListView.separated(
                  itemCount: rows.length,
                  separatorBuilder: (_, _) => const PigcodeHairline(),
                  itemBuilder: (_, index) {
                    final row = rows[index];
                    final stem = kbFilenameStem(row.note.relPath);
                    final isMutating = _mutatingNotePath == row.note.relPath;
                    return Container(
                      height: 44,
                      padding: const EdgeInsets.symmetric(horizontal: 16),
                      child: Row(
                        children: <Widget>[
                          SizedBox(
                            width: titleColWidth,
                            child: InkWell(
                              key: ValueKey<String>(
                                'kb-view-row-title-${row.note.relPath}',
                              ),
                              onTap: () =>
                                  unawaited(_openNotePath(row.note.relPath)),
                              child: Padding(
                                padding: const EdgeInsets.only(right: 10),
                                child: Text(
                                  stem,
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: TextStyle(
                                    fontSize: 14,
                                    fontWeight: FontWeight.w500,
                                    color: colors.textPrimary,
                                  ),
                                ),
                              ),
                            ),
                          ),
                          for (final col in cols)
                            SizedBox(
                              width: propColWidth,
                              child: Builder(
                                builder: (_) {
                                  final def = _findFieldDef(kbState, col);
                                  final val = _cellValue(row, col);
                                  final editable = !col.startsWith(r'$');
                                  return InkWell(
                                    key: ValueKey<String>(
                                      'kb-view-cell-${row.note.relPath}-$col',
                                    ),
                                    onTap: editable && !isMutating
                                        ? () => unawaited(
                                            _editCell(row, col, def),
                                          )
                                        : null,
                                    borderRadius: BorderRadius.circular(6),
                                    child: Padding(
                                      padding: const EdgeInsets.symmetric(
                                        horizontal: 4,
                                        vertical: 8,
                                      ),
                                      child: Text(
                                        _formatCellValue(val, def),
                                        maxLines: 1,
                                        overflow: TextOverflow.ellipsis,
                                        style: TextStyle(
                                          fontSize: 13,
                                          color: editable
                                              ? colors.textSecondary
                                              : colors.textMuted,
                                        ),
                                      ),
                                    ),
                                  );
                                },
                              ),
                            ),
                        ],
                      ),
                    );
                  },
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildCards(
    PigcodeColors colors,
    KbState kbState,
    KbViewQueryResult result,
  ) {
    final rows = _flattenRows(result);
    final cols = _resolveVisibleColumns(kbState);
    if (rows.isEmpty) {
      return Center(
        child: Text(
          '当前视图暂无匹配笔记',
          style: TextStyle(fontSize: 13.5, color: colors.textMuted),
        ),
      );
    }

    return LayoutBuilder(
      builder: (context, constraints) {
        final crossCount = constraints.maxWidth >= 560 ? 2 : 1;
        return RefreshIndicator(
          onRefresh: _runQuery,
          child: GridView.builder(
            key: const ValueKey<String>('kb-data-view-cards'),
            padding: const EdgeInsets.fromLTRB(16, 12, 16, 28),
            gridDelegate: SliverGridDelegateWithFixedCrossAxisCount(
              crossAxisCount: crossCount,
              crossAxisSpacing: 12,
              mainAxisSpacing: 10,
              mainAxisExtent: 112,
            ),
            itemCount: rows.length,
            itemBuilder: (_, index) {
              final row = rows[index];
              final stem = kbFilenameStem(row.note.relPath);
              final chips = <String>[];
              for (final col in cols.take(3)) {
                final def = _findFieldDef(kbState, col);
                final formatted = _formatCellValue(_cellValue(row, col), def);
                if (formatted != '—') {
                  chips.add('${_columnLabel(kbState, col)}: $formatted');
                }
              }
              return InkWell(
                key: ValueKey<String>('kb-view-card-${row.note.relPath}'),
                borderRadius: BorderRadius.circular(12),
                onTap: () => unawaited(_openNotePath(row.note.relPath)),
                child: Container(
                  padding: const EdgeInsets.all(14),
                  decoration: BoxDecoration(
                    color: colors.canvas,
                    borderRadius: BorderRadius.circular(12),
                    border: Border.all(color: colors.hairline, width: 0.5),
                  ),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: <Widget>[
                      Text(
                        stem,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 15,
                          fontWeight: FontWeight.w600,
                          color: colors.textPrimary,
                        ),
                      ),
                      const SizedBox(height: 4),
                      Text(
                        row.note.folder.isEmpty ? '根目录' : row.note.folder,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(fontSize: 12, color: colors.textMuted),
                      ),
                      const Spacer(),
                      if (chips.isNotEmpty)
                        Text(
                          chips.join(' · '),
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontSize: 12,
                            color: colors.textSecondary,
                          ),
                        ),
                    ],
                  ),
                ),
              );
            },
          ),
        );
      },
    );
  }

  Widget _buildBoard(
    PigcodeColors colors,
    KbState kbState,
    KbViewQueryResult result,
  ) {
    final groupField =
        _window?.view.groupBy ?? _resolveBoardGroupField(kbState);
    final def = _findFieldDef(kbState, groupField);

    // Build ordered column buckets: include declared select options even when
    // empty so users can always drag or move cards into any status column.
    final buckets = <String?, List<KbViewRow>>{};
    final labels = <String?, String>{};
    if (def != null && def.kind == KbFieldKind.select) {
      for (final opt in def.options) {
        buckets[opt.value] = <KbViewRow>[];
        labels[opt.value] = opt.label;
      }
    }
    if (result.groups.isNotEmpty) {
      for (final group in result.groups) {
        final key = (group.key == null || group.key!.isEmpty)
            ? null
            : group.key;
        buckets.putIfAbsent(key, () => <KbViewRow>[]).addAll(group.rows);
        labels.putIfAbsent(
          key,
          () => group.label.isNotEmpty ? group.label : (key ?? '未分类'),
        );
      }
    } else {
      for (final row in result.rows) {
        final raw = _cellValue(row, groupField);
        final key = (raw == null || raw.toString().isEmpty)
            ? null
            : raw.toString();
        buckets.putIfAbsent(key, () => <KbViewRow>[]).add(row);
        labels.putIfAbsent(
          key,
          () => key == null ? '未分类' : _formatCellValue(key, def),
        );
      }
    }
    if (buckets.isEmpty) {
      buckets[null] = <KbViewRow>[];
      labels[null] = '未分类';
    }

    final orderedColumns =
        <({String? key, String label, List<KbViewRow> rows})>[
          for (final entry in buckets.entries)
            (
              key: entry.key,
              label: labels[entry.key] ?? entry.key ?? '未分类',
              rows: entry.value,
            ),
        ];
    final moveTargets = <({String? key, String label})>[
      for (final col in orderedColumns) (key: col.key, label: col.label),
    ];

    return ListView.separated(
      key: const ValueKey<String>('kb-data-view-board'),
      scrollDirection: Axis.horizontal,
      padding: const EdgeInsets.fromLTRB(16, 12, 16, 20),
      itemCount: orderedColumns.length,
      separatorBuilder: (_, _) => const SizedBox(width: 12),
      itemBuilder: (context, colIdx) {
        final col = orderedColumns[colIdx];
        final window = _window;
        final more = window != null && window.hasNext(col.key);
        final total = window?.count(col.key) ?? col.rows.length;
        return DragTarget<KbViewRow>(
          onWillAcceptWithDetails: (details) => true,
          onAcceptWithDetails: (details) => unawaited(
            _moveBoardCard(
              row: details.data,
              groupField: groupField,
              targetKey: col.key,
            ),
          ),
          builder: (context, candidateData, rejectedData) {
            final isHovering = candidateData.isNotEmpty;
            return Container(
              key: ValueKey<String>('kb-board-column-${col.key ?? 'none'}'),
              width: 268,
              decoration: BoxDecoration(
                color: isHovering ? colors.selected : colors.field,
                borderRadius: BorderRadius.circular(12),
                border: Border.all(
                  color: isHovering ? colors.focusBorder : colors.hairline,
                  width: isHovering ? 1.0 : 0.5,
                ),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  Padding(
                    padding: const EdgeInsets.fromLTRB(14, 10, 14, 8),
                    child: Row(
                      children: <Widget>[
                        Expanded(
                          child: Text(
                            col.label,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              fontSize: 13.5,
                              fontWeight: FontWeight.w600,
                              color: colors.textPrimary,
                            ),
                          ),
                        ),
                        Text(
                          '$total',
                          style: TextStyle(
                            fontSize: 12,
                            color: colors.textMuted,
                          ),
                        ),
                      ],
                    ),
                  ),
                  const PigcodeHairline(),
                  Expanded(
                    child: col.rows.isEmpty && !more
                        ? Center(
                            child: Text(
                              '拖拽或移动笔记至此',
                              style: TextStyle(
                                fontSize: 12,
                                color: colors.textMuted,
                              ),
                            ),
                          )
                        : NotificationListener<ScrollUpdateNotification>(
                            onNotification: (event) {
                              if (more &&
                                  event.metrics.axis == Axis.vertical &&
                                  event.metrics.extentAfter < 220 &&
                                  !window.busy.contains(col.key) &&
                                  !window.failed.contains(col.key) &&
                                  !window.expired.contains(col.key)) {
                                scheduleMicrotask(
                                  () => unawaited(_more(window, col.key)),
                                );
                              }
                              return false;
                            },
                            child: ListView.separated(
                              key: ValueKey('kb-board-list-${col.key}'),
                              padding: const EdgeInsets.all(10),
                              itemCount: col.rows.length + (more ? 1 : 0),
                              separatorBuilder: (_, _) =>
                                  const SizedBox(height: 8),
                              itemBuilder: (_, cardIdx) {
                                if (cardIdx == col.rows.length) {
                                  return _moreButton(window!, col.key);
                                }
                                final row = col.rows[cardIdx];
                                final cardChild = _BoardNoteCard(
                                  colors: colors,
                                  row: row,
                                  onOpen: () => unawaited(
                                    _openNotePath(row.note.relPath),
                                  ),
                                  onMove: () => unawaited(
                                    _showBoardMoveSheet(
                                      row: row,
                                      groupField: groupField,
                                      columns: moveTargets,
                                      currentColumnKey: col.key,
                                    ),
                                  ),
                                );
                                return LongPressDraggable<KbViewRow>(
                                  data: row,
                                  feedback: Material(
                                    elevation: 4,
                                    borderRadius: BorderRadius.circular(10),
                                    color: colors.elevated,
                                    child: SizedBox(
                                      width: 248,
                                      child: cardChild,
                                    ),
                                  ),
                                  childWhenDragging: Opacity(
                                    opacity: 0.35,
                                    child: cardChild,
                                  ),
                                  child: cardChild,
                                );
                              },
                            ),
                          ),
                  ),
                ],
              ),
            );
          },
        );
      },
    );
  }
}

class _BoardNoteCard extends StatelessWidget {
  const _BoardNoteCard({
    required this.colors,
    required this.row,
    required this.onOpen,
    required this.onMove,
  });

  final PigcodeColors colors;
  final KbViewRow row;
  final VoidCallback onOpen;
  final VoidCallback onMove;

  @override
  Widget build(BuildContext context) {
    final stem = kbFilenameStem(row.note.relPath);
    return InkWell(
      key: ValueKey<String>('kb-board-card-${row.note.relPath}'),
      onTap: onOpen,
      borderRadius: BorderRadius.circular(10),
      child: Container(
        padding: const EdgeInsets.fromLTRB(12, 10, 8, 10),
        decoration: BoxDecoration(
          color: colors.canvas,
          borderRadius: BorderRadius.circular(10),
          border: Border.all(color: colors.hairline, width: 0.5),
        ),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Text(
                    stem,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 14,
                      fontWeight: FontWeight.w500,
                      color: colors.textPrimary,
                    ),
                  ),
                  if (row.note.tags.isNotEmpty) ...<Widget>[
                    const SizedBox(height: 5),
                    Text(
                      row.note.tags.take(3).map((t) => '#$t').join(' '),
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 11.5, color: colors.textMuted),
                    ),
                  ],
                ],
              ),
            ),
            IconButton(
              key: ValueKey<String>('kb-board-move-${row.note.relPath}'),
              tooltip: '移动到其他列',
              onPressed: onMove,
              icon: Icon(
                Icons.swap_horiz_rounded,
                size: 16,
                color: colors.textMuted,
              ),
              visualDensity: VisualDensity.compact,
              constraints: const BoxConstraints(minWidth: 28, minHeight: 28),
              padding: EdgeInsets.zero,
            ),
          ],
        ),
      ),
    );
  }
}

class _LayoutIconButton extends StatelessWidget {
  const _LayoutIconButton({
    super.key,
    required this.tooltip,
    required this.icon,
    required this.selected,
    required this.onTap,
  });

  final String tooltip;
  final IconData icon;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    return Tooltip(
      message: tooltip,
      child: InkWell(
        onTap: onTap,
        borderRadius: BorderRadius.circular(7),
        child: Container(
          width: 30,
          height: 30,
          alignment: Alignment.center,
          decoration: BoxDecoration(
            color: selected ? colors.selected : Colors.transparent,
            borderRadius: BorderRadius.circular(7),
          ),
          child: Icon(
            icon,
            size: 18,
            color: selected ? colors.textPrimary : colors.textMuted,
          ),
        ),
      ),
    );
  }
}

/// Modal sheet to create a new saved `KbDataView` via `kb.view.upsert`.
Future<KbDataView?> showKbCreateViewSheet(
  BuildContext context,
  WidgetRef ref,
) async {
  final kbState = ref.read(kbProvider);
  final colors = PigcodeColors.of(context);
  final nameCtrl = TextEditingController();
  var layout = KbViewLayout.table;
  String? noteType = kbState.noteTypes.isNotEmpty
      ? kbState.noteTypes.first.slug
      : null;

  final created = await showModalBottomSheet<KbDataView?>(
    context: context,
    isScrollControlled: true,
    builder: (sheetCtx) => StatefulBuilder(
      builder: (sheetCtx, setSheetState) => SafeArea(
        top: false,
        child: Padding(
          key: const ValueKey<String>('kb-create-view-sheet'),
          padding: EdgeInsets.fromLTRB(
            20,
            14,
            20,
            MediaQuery.viewInsetsOf(sheetCtx).bottom + 16,
          ),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Text(
                '新建数据视图',
                style: TextStyle(
                  fontSize: 16,
                  fontWeight: FontWeight.w600,
                  color: colors.textPrimary,
                ),
              ),
              const SizedBox(height: 12),
              TextField(
                key: const ValueKey<String>('kb-create-view-name'),
                controller: nameCtrl,
                autofocus: true,
                decoration: const InputDecoration(
                  labelText: '视图名称',
                  hintText: '例如：架构决策看板',
                  isDense: true,
                ),
              ),
              const SizedBox(height: 12),
              PigcodeInlineChoiceBar<KbViewLayout>(
                selected: layout,
                onChanged: (next) => setSheetState(() => layout = next),
                options:
                    const <
                      ({KbViewLayout value, String label, IconData? icon})
                    >[
                      (value: KbViewLayout.table, label: '表格', icon: null),
                      (value: KbViewLayout.card, label: '卡片', icon: null),
                      (value: KbViewLayout.board, label: '看板', icon: null),
                    ],
              ),
              if (kbState.noteTypes.isNotEmpty) ...<Widget>[
                const SizedBox(height: 12),
                Wrap(
                  spacing: 6,
                  runSpacing: 6,
                  children: <Widget>[
                    ChoiceChip(
                      label: const Text('全部笔记', style: TextStyle(fontSize: 12)),
                      selected: noteType == null,
                      onSelected: (_) => setSheetState(() => noteType = null),
                    ),
                    for (final t in kbState.noteTypes)
                      ChoiceChip(
                        label: Text(
                          t.name,
                          style: const TextStyle(fontSize: 12),
                        ),
                        selected: noteType == t.slug,
                        onSelected: (sel) =>
                            setSheetState(() => noteType = sel ? t.slug : null),
                      ),
                  ],
                ),
              ],
              const SizedBox(height: 16),
              FilledButton(
                key: const ValueKey<String>('kb-create-view-submit'),
                onPressed: () {
                  final name = nameCtrl.text.trim();
                  if (name.isEmpty) {
                    return;
                  }
                  final matchedType = noteType == null
                      ? null
                      : kbState.noteTypes
                            .where((t) => t.slug == noteType)
                            .firstOrNull;
                  String? groupBy;
                  final cols = <String>[];
                  if (matchedType != null) {
                    for (final f in matchedType.fields) {
                      cols.add(f.key);
                      if (groupBy == null && f.kind == KbFieldKind.select) {
                        groupBy = f.key;
                      }
                    }
                  }
                  Navigator.of(sheetCtx).pop(
                    KbDataView(
                      slug: _slugifyViewName(name),
                      name: name,
                      schemaVersion: 1,
                      layout: layout,
                      source: KbViewSource(
                        noteTypes: noteType != null
                            ? <String>[noteType!]
                            : const <String>[],
                      ),
                      columns: cols,
                      groupBy: groupBy ?? r'$folder',
                    ),
                  );
                },
                child: const Text('创建视图'),
              ),
            ],
          ),
        ),
      ),
    ),
  );
  nameCtrl.dispose();
  if (created == null) {
    return null;
  }
  if (!context.mounted || kbState.activeKbId == null) return null;
  return ref
      .read(kbProvider.notifier)
      .upsertDataView(created, kbId: kbState.activeKbId, createOnly: true);
}

/// Modal sheet to manage `KbNoteType` schemas (`kb.type.{list,upsert,delete}`).
Future<void> showKbNoteTypesSheet(BuildContext context, WidgetRef ref) async {
  await showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    builder: (_) => const _KbNoteTypesSheet(),
  );
}

class _KbNoteTypesSheet extends ConsumerWidget {
  const _KbNoteTypesSheet();

  Future<void> _openEditor(
    BuildContext context,
    WidgetRef ref, {
    KbNoteType? initial,
  }) async {
    final nameCtrl = TextEditingController(text: initial?.name ?? '');
    final slugCtrl = TextEditingController(text: initial?.slug ?? '');
    final fieldKeyCtrl = TextEditingController(
      text: initial != null && initial.fields.isNotEmpty
          ? initial.fields.first.key
          : initial == null
          ? 'status'
          : '',
    );
    final optionsCtrl = TextEditingController(
      text:
          initial != null &&
              initial.fields.isNotEmpty &&
              initial.fields.first.options.isNotEmpty
          ? initial.fields.first.options.map((o) => o.value).join(', ')
          : initial == null
          ? 'draft, active, done'
          : '',
    );
    var fieldKind = initial != null && initial.fields.isNotEmpty
        ? initial.fields.first.kind
        : KbFieldKind.select;

    final saved = await showDialog<KbNoteType?>(
      context: context,
      builder: (dlgCtx) => StatefulBuilder(
        builder: (dlgCtx, setDlgState) => AlertDialog(
          title: Text(initial == null ? '新建笔记类型' : '编辑笔记类型'),
          content: SingleChildScrollView(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: <Widget>[
                TextField(
                  key: const ValueKey<String>('kb-type-name-input'),
                  controller: nameCtrl,
                  decoration: const InputDecoration(
                    labelText: '类型名称',
                    hintText: '例如：会议纪要',
                  ),
                ),
                const SizedBox(height: 8),
                TextField(
                  key: const ValueKey<String>('kb-type-slug-input'),
                  controller: slugCtrl,
                  enabled: initial == null,
                  decoration: const InputDecoration(
                    labelText: '标识 Slug',
                    hintText: '例如：meeting',
                  ),
                ),
                const SizedBox(height: 8),
                TextField(
                  key: const ValueKey<String>('kb-type-field-key-input'),
                  controller: fieldKeyCtrl,
                  enabled: initial == null || initial.fields.isEmpty,
                  decoration: const InputDecoration(
                    labelText: '主要属性字段 Key',
                    hintText: 'status',
                  ),
                ),
                const SizedBox(height: 8),
                DropdownButtonFormField<KbFieldKind>(
                  initialValue: fieldKind,
                  decoration: const InputDecoration(labelText: '字段类型'),
                  items: <DropdownMenuItem<KbFieldKind>>[
                    const DropdownMenuItem(
                      value: KbFieldKind.select,
                      child: Text('单选 (select)'),
                    ),
                    const DropdownMenuItem(
                      value: KbFieldKind.text,
                      child: Text('文本 (text)'),
                    ),
                    const DropdownMenuItem(
                      value: KbFieldKind.boolean,
                      child: Text('开关 (boolean)'),
                    ),
                    const DropdownMenuItem(
                      value: KbFieldKind.number,
                      child: Text('数值 (number)'),
                    ),
                    const DropdownMenuItem(
                      value: KbFieldKind.date,
                      child: Text('日期'),
                    ),
                    const DropdownMenuItem(
                      value: KbFieldKind.datetime,
                      child: Text('日期时间'),
                    ),
                    const DropdownMenuItem(
                      value: KbFieldKind.multiSelect,
                      child: Text('多选'),
                    ),
                    const DropdownMenuItem(
                      value: KbFieldKind.relation,
                      child: Text('关联笔记'),
                    ),
                    const DropdownMenuItem(
                      value: KbFieldKind.url,
                      child: Text('网址'),
                    ),
                    if (fieldKind == KbFieldKind.unknown)
                      const DropdownMenuItem(
                        value: KbFieldKind.unknown,
                        child: Text('其他类型'),
                      ),
                  ],
                  onChanged: (next) {
                    if (next != null) {
                      setDlgState(() => fieldKind = next);
                    }
                  },
                ),
                if (fieldKind == KbFieldKind.select ||
                    fieldKind == KbFieldKind.multiSelect) ...<Widget>[
                  const SizedBox(height: 8),
                  TextField(
                    key: const ValueKey<String>('kb-type-options-input'),
                    controller: optionsCtrl,
                    decoration: const InputDecoration(
                      labelText: '选项（逗号分隔）',
                      hintText: 'draft, active, done',
                    ),
                  ),
                ],
              ],
            ),
          ),
          actions: <Widget>[
            TextButton(
              onPressed: () => Navigator.of(dlgCtx).pop(),
              child: const Text('取消'),
            ),
            FilledButton(
              key: const ValueKey<String>('kb-type-save-button'),
              onPressed: () {
                final name = nameCtrl.text.trim();
                final slug = slugCtrl.text.trim().isEmpty
                    ? _slugifyViewName(name)
                    : slugCtrl.text.trim().toLowerCase();
                final fKey = fieldKeyCtrl.text.trim();
                if (name.isEmpty || slug.isEmpty) {
                  return;
                }
                Navigator.of(dlgCtx).pop(
                  kbEditedNoteType(
                    initial: initial,
                    slug: slug,
                    name: name,
                    fieldKey: fKey,
                    fieldKind: fieldKind,
                    optionsText: optionsCtrl.text,
                  ),
                );
              },
              child: const Text('保存'),
            ),
          ],
        ),
      ),
    );
    nameCtrl.dispose();
    slugCtrl.dispose();
    fieldKeyCtrl.dispose();
    optionsCtrl.dispose();
    if (saved != null) {
      await ref.read(kbProvider.notifier).upsertNoteType(saved);
    }
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final colors = PigcodeColors.of(context);
    final kbState = ref.watch(kbProvider);
    return SafeArea(
      top: false,
      child: ConstrainedBox(
        constraints: BoxConstraints(
          maxHeight: MediaQuery.sizeOf(context).height * 0.65,
        ),
        child: Column(
          key: const ValueKey<String>('kb-note-types-sheet'),
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Padding(
              padding: const EdgeInsets.fromLTRB(20, 14, 12, 10),
              child: Row(
                children: <Widget>[
                  Text(
                    '笔记类型',
                    style: TextStyle(
                      fontSize: 16,
                      fontWeight: FontWeight.w600,
                      color: colors.textPrimary,
                    ),
                  ),
                  const Spacer(),
                  TextButton.icon(
                    key: const ValueKey<String>('kb-type-add-button'),
                    onPressed: kbState.isOnline
                        ? () => unawaited(_openEditor(context, ref))
                        : null,
                    icon: const Icon(Icons.add_rounded, size: 17),
                    label: const Text('新建类型'),
                  ),
                ],
              ),
            ),
            const PigcodeHairline(),
            if (kbState.noteTypes.isEmpty)
              Padding(
                padding: const EdgeInsets.symmetric(vertical: 28),
                child: Text(
                  '暂无自定义笔记类型',
                  textAlign: TextAlign.center,
                  style: TextStyle(fontSize: 13.5, color: colors.textMuted),
                ),
              )
            else
              Flexible(
                child: ListView.separated(
                  shrinkWrap: true,
                  itemCount: kbState.noteTypes.length,
                  separatorBuilder: (_, _) => const PigcodeHairline(indent: 20),
                  itemBuilder: (_, idx) {
                    final t = kbState.noteTypes[idx];
                    return ListTile(
                      key: ValueKey<String>('kb-type-row-${t.slug}'),
                      title: Text(t.name),
                      subtitle: Text(
                        '${t.slug} · ${t.fields.length} 个属性字段',
                        style: TextStyle(fontSize: 12, color: colors.textMuted),
                      ),
                      trailing: IconButton(
                        key: ValueKey<String>('kb-type-delete-${t.slug}'),
                        icon: Icon(
                          Icons.delete_outline_rounded,
                          size: 18,
                          color: colors.textMuted,
                        ),
                        onPressed: kbState.isOnline
                            ? () => unawaited(
                                ref
                                    .read(kbProvider.notifier)
                                    .deleteNoteType(t.slug),
                              )
                            : null,
                      ),
                      onTap: kbState.isOnline
                          ? () =>
                                unawaited(_openEditor(context, ref, initial: t))
                          : null,
                    );
                  },
                ),
              ),
            const SizedBox(height: 8),
          ],
        ),
      ),
    );
  }
}

String _slugifyViewName(String raw) {
  final lower = raw.trim().toLowerCase();
  final buf = StringBuffer();
  var prevDash = false;
  for (final code in lower.runes) {
    final isAsciiAlphaNum =
        (code >= 97 && code <= 122) || (code >= 48 && code <= 57);
    if (isAsciiAlphaNum) {
      buf.writeCharCode(code);
      prevDash = false;
    } else if (!prevDash && buf.isNotEmpty) {
      buf.write('-');
      prevDash = true;
    }
  }
  final out = buf.toString().replaceAll(RegExp(r'-+$'), '');
  return out.isEmpty
      ? 'view-${DateTime.now().millisecondsSinceEpoch % 100000}'
      : out;
}
