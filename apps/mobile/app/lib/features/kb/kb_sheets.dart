import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/kb.dart';
import '../kb_poc/document_model.dart' show DocumentBuffer;
import 'kb_graph_view.dart';

/// Modal Conflict Resolution sheet surfaced whenever `kb.note.update` fails
/// with `ErrorCode.conflict` (`baseRevision` mismatch). Never silently overwrites.
class KbConflictResolutionSheet extends StatelessWidget {
  const KbConflictResolutionSheet({
    super.key,
    required this.tab,
    required this.conflict,
    required this.onKeepLocal,
    required this.onUseRemote,
    required this.onSaveAsCopy,
  });

  final KbOpenTab tab;
  final KbConflictDetail conflict;
  final Future<void> Function() onKeepLocal;
  final Future<void> Function() onUseRemote;
  final Future<void> Function() onSaveAsCopy;

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    return SafeArea(
      child: Padding(
        padding: const EdgeInsets.fromLTRB(16, 12, 16, 16),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Row(
              children: <Widget>[
                Icon(
                  Icons.warning_amber_rounded,
                  size: 19,
                  color: colors.warning,
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    '检测到版本冲突',
                    style: TextStyle(
                      fontSize: 16,
                      fontWeight: FontWeight.w600,
                      color: colors.textPrimary,
                    ),
                  ),
                ),
                IconButton(
                  onPressed: () => Navigator.of(context).pop(),
                  icon: const Icon(Icons.close_rounded, size: 18),
                  visualDensity: VisualDensity.compact,
                ),
              ],
            ),
            const SizedBox(height: 6),
            Text(
              '「${tab.relPath}」在你编辑期间已被更新（本地基于 r${conflict.expectedRevision}，远端当前为 r${conflict.currentRevision}）。请选择处理方式：',
              style: TextStyle(fontSize: 13, color: colors.textSecondary),
            ),
            const SizedBox(height: 12),
            Flexible(
              child: SingleChildScrollView(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    _DiffPreviewCard(
                      colors: colors,
                      label: '本地修改版本（基于 r${conflict.expectedRevision}）',
                      content: tab.workingRawContent,
                    ),
                    const SizedBox(height: 10),
                    _DiffPreviewCard(
                      colors: colors,
                      label: '远端最新版本（r${conflict.currentRevision}）',
                      content: conflict.remoteNote.rawContent,
                    ),
                  ],
                ),
              ),
            ),
            const SizedBox(height: 14),
            Row(
              children: <Widget>[
                Expanded(
                  child: OutlinedButton(
                    key: const ValueKey<String>('kb-conflict-use-remote'),
                    onPressed: () async {
                      await onUseRemote();
                      if (context.mounted) {
                        Navigator.of(context).pop();
                      }
                    },
                    child: const Text('采用远端'),
                  ),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: OutlinedButton(
                    key: const ValueKey<String>('kb-conflict-save-copy'),
                    onPressed: () async {
                      await onSaveAsCopy();
                      if (context.mounted) {
                        Navigator.of(context).pop();
                      }
                    },
                    child: const Text('另存冲突副本'),
                  ),
                ),
              ],
            ),
            const SizedBox(height: 8),
            FilledButton(
              key: const ValueKey<String>('kb-conflict-keep-local'),
              onPressed: () async {
                await onKeepLocal();
                if (context.mounted) {
                  Navigator.of(context).pop();
                }
              },
              child: const Text('保留本地并覆盖远端'),
            ),
          ],
        ),
      ),
    );
  }
}

class _DiffPreviewCard extends StatelessWidget {
  const _DiffPreviewCard({
    required this.colors,
    required this.label,
    required this.content,
  });

  final PigcodeColors colors;
  final String label;
  final String content;

  @override
  Widget build(BuildContext context) {
    return Container(
      decoration: BoxDecoration(
        color: colors.codeInset,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: colors.hairline, width: 0.5),
      ),
      padding: const EdgeInsets.all(10),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Text(
            label,
            style: TextStyle(
              fontSize: 11.5,
              fontWeight: FontWeight.w500,
              color: colors.textSecondary,
            ),
          ),
          const SizedBox(height: 6),
          Text(
            content.length > 600 ? '${content.substring(0, 600)}…' : content,
            style: TextStyle(
              fontFamily: 'monospace',
              fontSize: 11.5,
              height: 1.45,
              color: colors.textPrimary,
            ),
          ),
        ],
      ),
    );
  }
}

/// Active tab of the Mobile KB Context Inspector bottom sheet.
enum KbInspectorTab { backlinks, outlinks, outline, history, graph }

/// Context Inspector sheet combining Backlinks, Outlinks, Interactive Outline
/// (jump + section reorder), and Version History timeline with Unified Diff &
/// 1-click Restore.
class KbInspectorSheet extends ConsumerStatefulWidget {
  const KbInspectorSheet({
    super.key,
    required this.tab,
    required this.onOpenNotePath,
    required this.onJumpToHeadingBlock,
    this.initialTab = KbInspectorTab.backlinks,
    this.document,
    this.currentSection,
    this.allowReorder = true,
  });

  final KbOpenTab tab;
  final ValueChanged<String> onOpenNotePath;
  final ValueChanged<int> onJumpToHeadingBlock;
  final KbInspectorTab initialTab;
  final DocumentBuffer Function()? document;
  final int? currentSection;
  final bool allowReorder;

  @override
  ConsumerState<KbInspectorSheet> createState() => _KbInspectorSheetState();
}

class _KbInspectorSheetState extends ConsumerState<KbInspectorSheet> {
  late KbInspectorTab _section;

  final _filter = TextEditingController();
  String _committedFilter = '';
  bool _positionOutline = true;
  void _onFilter() {
    if (!_filter.value.composing.isCollapsed ||
        _filter.text == _committedFilter) {
      return;
    }
    setState(() {
      _committedFilter = _filter.text;
      _positionOutline = true;
      _organizing = false;
    });
  }

  final _tabs = ScrollController();
  bool _organizing = false;
  String? _indexed;
  List<KbOutlineHeading> _headings = const [];
  @override
  void dispose() {
    _tabs.dispose();
    _filter.dispose();
    super.dispose();
  }

  List<KbOutlineHeading> _outline(String raw) {
    if (!identical(_indexed, raw)) {
      final doc = widget.document?.call();
      _headings = doc != null && doc.toMarkdown() == raw
          ? kbOutlineFromDocument(doc)
          : extractKbOutline(raw);
      _indexed = raw;
    }
    return _headings;
  }

  Widget _sections(
    PigcodeColors colors,
    KbState state,
    List<KbOutlineHeading> outline,
  ) {
    final entries = [
      (KbInspectorTab.backlinks, '反链(${state.backlinks.length})'),
      (KbInspectorTab.outlinks, '出链(${state.outlinks.length})'),
      (KbInspectorTab.outline, '大纲(${outline.length})'),
      (KbInspectorTab.history, '历史(${state.historySnapshots.length})'),
      (KbInspectorTab.graph, '图谱'),
    ];
    return SingleChildScrollView(
      key: const ValueKey('kb-inspector-tab-bar'),
      controller: _tabs,
      scrollDirection: Axis.horizontal,
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 4),
      child: Row(
        children: [
          for (final (tab, label) in entries)
            Semantics(
              selected: _section == tab,
              child: TextButton(
                key: ValueKey('kb-inspector-section-${tab.name}'),
                style: TextButton.styleFrom(
                  foregroundColor: _section == tab
                      ? colors.textPrimary
                      : colors.textSecondary,
                  backgroundColor: _section == tab ? colors.selected : null,
                  minimumSize: const Size(50, 40),
                  padding: const EdgeInsets.symmetric(horizontal: 9),
                  shape: RoundedRectangleBorder(
                    borderRadius: BorderRadius.circular(9),
                  ),
                  textStyle: const TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w500,
                  ),
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: () {
                  if (tab == _section) return;
                  FocusScope.of(context).unfocus();
                  setState(() {
                    _section = tab;
                    _positionOutline = true;
                    _organizing = false;
                  });
                },
                child: Text(label, maxLines: 1),
              ),
            ),
        ],
      ),
    );
  }

  @override
  void initState() {
    super.initState();
    _section = widget.initialTab;
    _filter.addListener(_onFilter);
    Future<void>.microtask(() {
      if (mounted) {
        ref.read(kbProvider.notifier).loadInspectorForActiveTab();
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final kbState = ref.watch(kbProvider);
    final currentTab = kbState.activeTab ?? widget.tab;
    final outline = _outline(currentTab.workingRawContent);
    final keyboard = MediaQuery.viewInsetsOf(context).bottom;

    return Padding(
      padding: EdgeInsets.only(bottom: keyboard),
      child: DraggableScrollableSheet(
        expand: false,
        initialChildSize: keyboard > 0 ? 0.97 : 0.78,
        minChildSize: keyboard > 0 ? 0.75 : 0.50,
        maxChildSize: 0.97,
        builder: (context, scrollController) {
          return SafeArea(
            top: false,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Padding(
                  padding: const EdgeInsets.fromLTRB(16, 10, 12, 8),
                  child: Row(
                    children: <Widget>[
                      Expanded(
                        child: Text(
                          '笔记详情 · ${currentTab.title}',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontSize: 15,
                            fontWeight: FontWeight.w600,
                            color: colors.textPrimary,
                          ),
                        ),
                      ),
                      IconButton(
                        tooltip: '关闭笔记详情',
                        onPressed: () => Navigator.of(context).pop(),
                        icon: const Icon(Icons.close_rounded, size: 18),
                        visualDensity: VisualDensity.compact,
                      ),
                    ],
                  ),
                ),
                _sections(colors, kbState, outline),
                const PigcodeHairline(),
                Expanded(
                  child: switch (_section) {
                    KbInspectorTab.backlinks => _buildBacklinks(
                      colors,
                      kbState,
                      scrollController,
                    ),
                    KbInspectorTab.outlinks => _buildOutlinks(
                      colors,
                      kbState,
                      scrollController,
                    ),
                    KbInspectorTab.outline => _buildOutline(
                      colors,
                      outline,
                      scrollController,
                    ),
                    KbInspectorTab.history => _buildHistory(
                      colors,
                      kbState,
                      scrollController,
                    ),
                    KbInspectorTab.graph => KbLocalGraphPanel(
                      onOpenNotePath: (relPath) {
                        Navigator.of(context).pop();
                        widget.onOpenNotePath(relPath);
                      },
                      onCreateGhostNote: (relPath) async {
                        final navigator = Navigator.of(context);
                        final created = await ref
                            .read(kbProvider.notifier)
                            .createNote(relPath: relPath, body: '');
                        if (created != null && mounted) {
                          navigator.pop();
                        }
                      },
                    ),
                  },
                ),
              ],
            ),
          );
        },
      ),
    );
  }

  Widget _buildBacklinks(
    PigcodeColors colors,
    KbState kbState,
    ScrollController scrollController,
  ) {
    if (kbState.isLoadingLinks && kbState.backlinks.isEmpty) {
      return const Center(child: CircularProgressIndicator(strokeWidth: 2));
    }
    if (kbState.backlinks.isEmpty) {
      return Center(
        child: Text(
          '暂无反向链接引用此笔记',
          style: TextStyle(fontSize: 13.5, color: colors.textMuted),
        ),
      );
    }
    return ListView.separated(
      controller: scrollController,
      padding: const EdgeInsets.symmetric(vertical: 8),
      itemCount: kbState.backlinks.length,
      separatorBuilder: (_, _) => const PigcodeHairline(indent: 16),
      itemBuilder: (context, index) {
        final item = kbState.backlinks[index];
        return ListTile(
          key: ValueKey<String>('kb-backlink-${item.sourceRelPath}'),
          dense: true,
          leading: Icon(
            Icons.subdirectory_arrow_left_rounded,
            size: 17,
            color: colors.textSecondary,
          ),
          title: Text(
            item.sourceTitle,
            style: TextStyle(
              fontSize: 14,
              fontWeight: FontWeight.w500,
              color: colors.textPrimary,
            ),
          ),
          subtitle: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Text(
                item.lineNo != null
                    ? '${item.sourceRelPath} · 第 ${item.lineNo} 行'
                    : item.sourceRelPath,
                style: TextStyle(fontSize: 11.5, color: colors.textMuted),
              ),
              if (item.contextSnippet != null &&
                  item.contextSnippet!.isNotEmpty)
                Padding(
                  padding: const EdgeInsets.only(top: 3),
                  child: Text(
                    item.contextSnippet!,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(fontSize: 12, color: colors.textSecondary),
                  ),
                ),
            ],
          ),
          onTap: () {
            Navigator.of(context).pop();
            widget.onOpenNotePath(item.sourceRelPath);
          },
        );
      },
    );
  }

  Widget _buildOutlinks(
    PigcodeColors colors,
    KbState kbState,
    ScrollController scrollController,
  ) {
    if (kbState.isLoadingLinks && kbState.outlinks.isEmpty) {
      return const Center(child: CircularProgressIndicator(strokeWidth: 2));
    }
    if (kbState.outlinks.isEmpty) {
      return Center(
        child: Text(
          '当前笔记暂无出链',
          style: TextStyle(fontSize: 13.5, color: colors.textMuted),
        ),
      );
    }
    return ListView.separated(
      controller: scrollController,
      padding: const EdgeInsets.symmetric(vertical: 8),
      itemCount: kbState.outlinks.length,
      separatorBuilder: (_, _) => const PigcodeHairline(indent: 16),
      itemBuilder: (context, index) {
        final item = kbState.outlinks[index];
        final title = item.targetTitle ?? item.alias ?? item.rawTarget;
        return ListTile(
          key: ValueKey<String>('kb-outlink-${item.rawTarget}'),
          dense: true,
          leading: Icon(
            item.isGhost ? Icons.link_off_rounded : Icons.link_rounded,
            size: 17,
            color: item.isGhost ? colors.warning : colors.textSecondary,
          ),
          title: Text(
            title,
            style: TextStyle(
              fontSize: 14,
              fontWeight: FontWeight.w500,
              color: colors.textPrimary,
            ),
          ),
          subtitle: Text(
            item.isGhost
                ? '未创建目标 · ${item.rawTarget}'
                : (item.targetRelPath ?? item.rawTarget),
            style: TextStyle(fontSize: 11.5, color: colors.textMuted),
          ),
          trailing: item.isGhost
              ? Text(
                  '幽灵节点',
                  style: TextStyle(fontSize: 11, color: colors.warning),
                )
              : Icon(
                  Icons.chevron_right_rounded,
                  size: 18,
                  color: colors.textMuted,
                ),
          onTap: () {
            Navigator.of(context).pop();
            final path = item.targetRelPath ?? item.rawTarget;
            final anchor = item.subpath?.replaceFirst(RegExp(r'^#'), '');
            widget.onOpenNotePath(
              anchor == null || anchor.isEmpty ? path : '$path#$anchor',
            );
          },
        );
      },
    );
  }

  Widget _buildOutline(
    PigcodeColors colors,
    List<KbOutlineHeading> outline,
    ScrollController scrollController,
  ) {
    if (outline.isEmpty) {
      return Center(
        child: Text(
          '正文中添加标题后，可在这里查找章节。',
          style: TextStyle(fontSize: 13.5, color: colors.textSecondary),
        ),
      );
    }
    final terms = _committedFilter
        .toLowerCase()
        .split(RegExp(r'\s+'))
        .where((s) => s.isNotEmpty)
        .toList();
    final matching = <int>[
      for (var i = 0; i < outline.length; i++)
        if (terms.every(
          (term) => outline[i].title.toLowerCase().contains(term),
        ))
          i,
    ];
    final scaled = MediaQuery.textScalerOf(context).scale(15) * 2.8 + 2;
    final extent = scaled < 46 ? 46.0 : scaled;
    if (_positionOutline && matching.isNotEmpty) {
      _positionOutline = false;
      final filter = _committedFilter;
      final current = terms.isEmpty
          ? outline.indexWhere((h) => h.blockIndex == widget.currentSection)
          : 0;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted ||
            _section != KbInspectorTab.outline ||
            filter != _committedFilter ||
            !scrollController.hasClients) {
          return;
        }
        final pos = scrollController.position;
        final offset = (current * extent - pos.viewportDimension * .35).clamp(
          0.0,
          pos.maxScrollExtent,
        );
        if ((pos.pixels - offset).abs() > 0.5) scrollController.jumpTo(offset);
      });
    }
    final root = outline.map((h) => h.level).reduce((a, b) => a < b ? a : b);
    final canEdit = widget.allowReorder && terms.isEmpty && outline.length > 1;
    final organize = _organizing && canEdit;
    void open(int index) {
      if (!_filter.value.composing.isCollapsed) return;
      final active = ref.read(kbProvider).activeTab;
      if (!identical(active?.editorSession, widget.tab.editorSession) ||
          active?.workingRawContent != _indexed) {
        return;
      }
      FocusScope.of(context).unfocus();
      Navigator.of(context).pop();
      widget.onJumpToHeadingBlock(outline[index].blockIndex);
    }

    Widget move(int index, int dir) {
      final destination = kbOutlineSibling(outline, index, dir);
      final up = dir < 0;
      return IconButton(
        key: ValueKey('kb-outline-${up ? 'up' : 'down'}-$index'),
        tooltip: up ? '上移章节' : '下移章节',
        onPressed: destination == null
            ? null
            : () {
                final active = ref.read(kbProvider).activeTab;
                if (!identical(
                      active?.editorSession,
                      widget.tab.editorSession,
                    ) ||
                    active?.workingRawContent != _indexed) {
                  return;
                }
                ref
                    .read(kbProvider.notifier)
                    .reorderActiveOutlineHeading(index, destination);
              },
        icon: Icon(
          up ? Icons.arrow_upward_rounded : Icons.arrow_downward_rounded,
          size: 17,
        ),
        visualDensity: VisualDensity.compact,
      );
    }

    return Column(
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 12, 12, 8),
          child: Row(
            children: [
              Expanded(
                child: TextField(
                  key: const ValueKey('kb-outline-filter'),
                  controller: _filter,

                  onSubmitted: (_) {
                    if (matching.isNotEmpty) open(matching.first);
                  },
                  textInputAction: TextInputAction.search,
                  style: TextStyle(color: colors.textPrimary, fontSize: 14),
                  decoration: InputDecoration(
                    hintText: '查找章节',
                    filled: true,
                    fillColor: colors.field,
                    prefixIcon: const Icon(Icons.search_rounded, size: 18),
                    suffixIcon: _filter.text.isEmpty
                        ? null
                        : IconButton(
                            tooltip: '清除章节查找',
                            onPressed: _filter.clear,
                            icon: const Icon(Icons.cancel_outlined, size: 17),
                          ),
                    isDense: true,
                    contentPadding: const EdgeInsets.symmetric(vertical: 9),
                    border: OutlineInputBorder(
                      borderRadius: BorderRadius.circular(10),
                      borderSide: BorderSide.none,
                    ),
                  ),
                ),
              ),
              if (canEdit)
                TextButton(
                  key: const ValueKey('kb-outline-organize'),
                  onPressed: () {
                    FocusScope.of(context).unfocus();
                    setState(() => _organizing = !_organizing);
                  },
                  style: TextButton.styleFrom(
                    foregroundColor: colors.textPrimary,
                  ),
                  child: Text(organize ? '完成' : '整理'),
                )
              else if (terms.isNotEmpty)
                Padding(
                  padding: const EdgeInsets.only(left: 12, right: 4),
                  child: Text(
                    '${matching.length} 项',
                    style: TextStyle(fontSize: 12, color: colors.textSecondary),
                  ),
                ),
            ],
          ),
        ),
        if (matching.isEmpty)
          Expanded(
            child: Center(
              child: Text(
                '没有匹配的章节',
                style: TextStyle(color: colors.textSecondary),
              ),
            ),
          )
        else
          Expanded(
            child: ListView.builder(
              controller: scrollController,
              itemExtent: extent,
              keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
              itemCount: matching.length,
              padding: const EdgeInsets.only(top: 2, bottom: 20),
              itemBuilder: (context, pos) {
                final i = matching[pos];
                final h = outline[i];
                final indent = (h.level - root).clamp(0, 4) * 14.0;
                final current = h.blockIndex == widget.currentSection;
                return Semantics(
                  selected: current,
                  key: current ? ValueKey('kb-outline-current-$i') : null,
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 10,
                      vertical: 1,
                    ),
                    child: Material(
                      color: current ? colors.selected : Colors.transparent,
                      borderRadius: BorderRadius.circular(8),
                      child: InkWell(
                        key: ValueKey('kb-outline-item-$i'),
                        onTap: organize ? null : () => open(i),
                        borderRadius: BorderRadius.circular(8),
                        child: Container(
                          constraints: const BoxConstraints(minHeight: 44),
                          padding: EdgeInsets.only(
                            left: 8 + indent,
                            right: organize ? 0 : 10,
                          ),
                          child: Row(
                            children: [
                              Expanded(
                                child: Text(
                                  h.title,
                                  maxLines: 2,
                                  overflow: TextOverflow.ellipsis,
                                  style: TextStyle(
                                    height: 1.4,
                                    fontWeight: h.level == root || current
                                        ? FontWeight.w600
                                        : FontWeight.w400,
                                    fontSize: h.level == root ? 15 : 14,
                                    color: colors.textPrimary,
                                  ),
                                ),
                              ),
                              const SizedBox(width: 6),
                              if (organize) ...[
                                move(i, -1),
                                move(i, 1),
                              ] else
                                Text(
                                  '第 ${h.lineIndex + 1} 行',
                                  style: TextStyle(
                                    fontSize: 12,
                                    color: colors.textSecondary,
                                  ),
                                ),
                            ],
                          ),
                        ),
                      ),
                    ),
                  ),
                );
              },
            ),
          ),
      ],
    );
  }

  Widget _buildHistory(
    PigcodeColors colors,
    KbState kbState,
    ScrollController scrollController,
  ) {
    if (kbState.isLoadingHistory && kbState.historySnapshots.isEmpty) {
      return const Center(child: CircularProgressIndicator(strokeWidth: 2));
    }
    if (kbState.historySnapshots.isEmpty) {
      return Center(
        child: Text(
          '暂无历史版本快照',
          style: TextStyle(fontSize: 13.5, color: colors.textMuted),
        ),
      );
    }

    final diff = kbState.activeHistoryDiff;

    return ListView(
      controller: scrollController,
      padding: const EdgeInsets.fromLTRB(16, 10, 16, 24),
      children: <Widget>[
        for (final snap in kbState.historySnapshots) ...<Widget>[
          InkWell(
            key: ValueKey<String>('kb-history-item-${snap.id}'),
            borderRadius: BorderRadius.circular(10),
            onTap: () => ref.read(kbProvider.notifier).loadHistoryDiff(snap.id),
            child: Container(
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
              decoration: BoxDecoration(
                color: diff?.snapshot.id == snap.id
                    ? colors.selected
                    : Colors.transparent,
                borderRadius: BorderRadius.circular(10),
                border: Border.all(color: colors.hairline, width: 0.5),
              ),
              child: Row(
                children: <Widget>[
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: <Widget>[
                        Text(
                          'r${snap.revision} · ${_snapshotReasonLabel(snap.reason)}',
                          style: TextStyle(
                            fontSize: 13.5,
                            fontWeight: FontWeight.w500,
                            color: colors.textPrimary,
                          ),
                        ),
                        const SizedBox(height: 2),
                        Text(
                          '${snap.actor} · ${formatTimestampShort(snap.createdAt)} · ${snap.byteSize} B',
                          style: TextStyle(
                            fontSize: 11.5,
                            color: colors.textMuted,
                          ),
                        ),
                      ],
                    ),
                  ),
                  TextButton(
                    key: ValueKey<String>('kb-history-diff-btn-${snap.id}'),
                    onPressed: () =>
                        ref.read(kbProvider.notifier).loadHistoryDiff(snap.id),
                    child: const Text('查看 Diff'),
                  ),
                ],
              ),
            ),
          ),
          const SizedBox(height: 8),
        ],
        if (kbState.isLoadingHistoryDiff)
          const Padding(
            padding: EdgeInsets.symmetric(vertical: 16),
            child: Center(child: CircularProgressIndicator(strokeWidth: 2)),
          )
        else if (diff != null) ...<Widget>[
          const SizedBox(height: 8),
          PigcodeSectionHeader(
            title: '版本对比 · r${diff.snapshot.revision}',
            padding: EdgeInsets.zero,
            trailing: Row(
              mainAxisSize: MainAxisSize.min,
              children: <Widget>[
                if (diff.snapshot.batchGroupId != null &&
                    diff.snapshot.batchGroupId!.isNotEmpty) ...<Widget>[
                  OutlinedButton(
                    key: ValueKey<String>(
                      'kb-history-restore-batch-${diff.snapshot.batchGroupId}',
                    ),
                    style: OutlinedButton.styleFrom(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 10,
                        vertical: 5,
                      ),
                      minimumSize: const Size(0, 30),
                    ),
                    onPressed: () async {
                      final navigator = Navigator.of(context);
                      final ok = await ref
                          .read(kbProvider.notifier)
                          .restoreHistoryBatch(diff.snapshot.batchGroupId!);
                      if (ok && mounted) {
                        navigator.pop();
                      }
                    },
                    child: const Text('整组回滚', style: TextStyle(fontSize: 12)),
                  ),
                  const SizedBox(width: 6),
                ],
                FilledButton(
                  key: ValueKey<String>(
                    'kb-history-restore-${diff.snapshot.id}',
                  ),
                  style: FilledButton.styleFrom(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 12,
                      vertical: 5,
                    ),
                    minimumSize: const Size(0, 30),
                  ),
                  onPressed: () async {
                    final navigator = Navigator.of(context);
                    final ok = await ref
                        .read(kbProvider.notifier)
                        .restoreHistorySnapshot(diff.snapshot.id);
                    if (ok && mounted) {
                      navigator.pop();
                    }
                  },
                  child: const Text('一键恢复', style: TextStyle(fontSize: 12)),
                ),
              ],
            ),
          ),
          const SizedBox(height: 8),
          _UnifiedDiffViewer(colors: colors, unifiedDiff: diff.unifiedDiff),
        ],
      ],
    );
  }

  String _snapshotReasonLabel(KbSnapshotReason reason) {
    return switch (reason) {
      KbSnapshotReason.periodic => '自动快照',
      KbSnapshotReason.manual => '手动保存',
      KbSnapshotReason.agentWrite => 'Agent 写入',
      KbSnapshotReason.renameRefactor => '重命名重构',
      KbSnapshotReason.preDelete => '删除前快照',
      KbSnapshotReason.unknown => '历史快照',
    };
  }
}

class _UnifiedDiffViewer extends StatelessWidget {
  const _UnifiedDiffViewer({required this.colors, required this.unifiedDiff});

  final PigcodeColors colors;
  final String unifiedDiff;

  @override
  Widget build(BuildContext context) {
    final lines = unifiedDiff.isEmpty
        ? const <String>['（与当前版本无文本差异）']
        : unifiedDiff.split('\n');
    return Container(
      key: const ValueKey<String>('kb-unified-diff-viewer'),
      decoration: BoxDecoration(
        color: colors.codeInset,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: colors.hairline, width: 0.5),
      ),
      padding: const EdgeInsets.all(10),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          for (final line in lines)
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 1.5),
              color: line.startsWith('+') && !line.startsWith('+++')
                  ? colors.successTint
                  : line.startsWith('-') && !line.startsWith('---')
                  ? colors.dangerTint
                  : Colors.transparent,
              child: Text(
                line,
                style: TextStyle(
                  fontFamily: 'monospace',
                  fontSize: 11.5,
                  height: 1.45,
                  color: line.startsWith('+') && !line.startsWith('+++')
                      ? colors.success
                      : line.startsWith('-') && !line.startsWith('---')
                      ? colors.danger
                      : line.startsWith('@@')
                      ? colors.textMuted
                      : colors.textPrimary,
                ),
              ),
            ),
        ],
      ),
    );
  }
}

/// Ultra-slim `28pt` single-line offline/sync bar shared by Browser and
/// full-screen Note Editor. Completely invisible when online & synced.
class KbSyncStatusStrip extends StatelessWidget {
  const KbSyncStatusStrip({
    super.key,
    required this.kbState,
    this.onNavigateToHosts,
    this.onRetrySync,
    this.onDetails,
  });

  final KbState kbState;
  final VoidCallback? onNavigateToHosts;
  final VoidCallback? onRetrySync;
  final VoidCallback? onDetails;

  @override
  Widget build(BuildContext context) {
    final isOffline = !kbState.isOnline;
    final draftCount = kbState.pendingDraftCount;
    if (!isOffline && draftCount == 0) {
      return const SizedBox.shrink();
    }
    final colors = PigcodeColors.of(context);
    final text = isOffline
        ? (draftCount > 0
              ? '离线模式 · $draftCount 份草稿待联网同步'
              : '离线模式 · 已缓存 ${kbState.cachedNoteCount} 篇笔记')
        : kbState.syncingDrafts
        ? '正在同步 $draftCount 份离线草稿…'
        : '$draftCount 份草稿待同步';

    return Container(
      key: ValueKey<String>(
        isOffline ? 'kb-offline-banner' : 'kb-pending-drafts-strip',
      ),
      height: 28,
      decoration: BoxDecoration(
        color: colors.field,
        border: Border(bottom: BorderSide(color: colors.hairline, width: 0.5)),
      ),
      padding: const EdgeInsets.symmetric(horizontal: 16),
      child: Row(
        children: <Widget>[
          PigcodeStatusDot(
            color: draftCount > 0 ? colors.warning : colors.textMuted,
            hollow: isOffline && draftCount == 0,
            size: 6,
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              text,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(fontSize: 11.5, color: colors.textSecondary),
            ),
          ),
          if (onDetails != null)
            GestureDetector(
              key: const ValueKey('kb-sync-details'),
              behavior: HitTestBehavior.opaque,
              onTap: onDetails,
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 5, vertical: 4),
                child: Text(
                  '详情',
                  style: TextStyle(
                    fontSize: 11.5,
                    color: colors.textPrimary,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
            ),
          if (isOffline && onNavigateToHosts != null)
            GestureDetector(
              key: const ValueKey<String>('kb-offline-connect-host'),
              behavior: HitTestBehavior.opaque,
              onTap: onNavigateToHosts,
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 2),
                child: Text(
                  '连接主机',
                  style: TextStyle(
                    fontSize: 11.5,
                    fontWeight: FontWeight.w500,
                    color: colors.textPrimary,
                  ),
                ),
              ),
            )
          else if (!isOffline &&
              !kbState.syncingDrafts &&
              draftCount > 0 &&
              onRetrySync != null)
            GestureDetector(
              key: const ValueKey<String>('kb-sync-retry-button'),
              behavior: HitTestBehavior.opaque,
              onTap: onRetrySync,
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 2),
                child: Text(
                  '立即同步',
                  style: TextStyle(
                    fontSize: 11.5,
                    fontWeight: FontWeight.w500,
                    color: colors.textPrimary,
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }
}

/// Slim single-line conflict-copy notice banners rendered only when an offline
/// pending draft auto-saved as `原名 (冲突 YYYY-MM-DD HH-mm).md`.
class KbConflictCopyBanners extends StatelessWidget {
  const KbConflictCopyBanners({
    super.key,
    required this.notices,
    required this.onOpenCopy,
    required this.onDismiss,
  });

  final List<KbConflictCopyNotice> notices;
  final ValueChanged<KbConflictCopyNotice> onOpenCopy;
  final ValueChanged<KbConflictCopyNotice> onDismiss;

  @override
  Widget build(BuildContext context) {
    if (notices.isEmpty) {
      return const SizedBox.shrink();
    }
    final colors = PigcodeColors.of(context);
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        for (final notice in notices.take(1))
          Container(
            key: ValueKey<String>(
              'kb-conflict-copy-banner-${notice.conflictCopyRelPath}',
            ),
            decoration: BoxDecoration(
              color: colors.warningTint,
              border: Border(
                bottom: BorderSide(color: colors.warningBorder, width: 0.5),
              ),
            ),
            padding: const EdgeInsets.fromLTRB(16, 4, 8, 4),
            child: Row(
              children: <Widget>[
                Icon(Icons.file_copy_outlined, size: 14, color: colors.warning),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    '离线草稿冲突，已另存为「${notice.conflictCopyRelPath}」',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(fontSize: 11.5, color: colors.textPrimary),
                  ),
                ),
                TextButton(
                  key: ValueKey<String>(
                    'kb-open-conflict-copy-${notice.conflictCopyRelPath}',
                  ),
                  style: TextButton.styleFrom(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 8,
                      vertical: 2,
                    ),
                    minimumSize: const Size(0, 26),
                  ),
                  onPressed: () => onOpenCopy(notice),
                  child: const Text('打开副本', style: TextStyle(fontSize: 11.5)),
                ),
                IconButton(
                  visualDensity: VisualDensity.compact,
                  constraints: const BoxConstraints(
                    minWidth: 28,
                    minHeight: 28,
                  ),
                  padding: EdgeInsets.zero,
                  onPressed: () => onDismiss(notice),
                  icon: Icon(
                    Icons.close_rounded,
                    size: 15,
                    color: colors.textMuted,
                  ),
                ),
              ],
            ),
          ),
      ],
    );
  }
}
