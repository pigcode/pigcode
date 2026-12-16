import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/kb.dart';
import 'kb_ask_page.dart';
import 'kb_capture.dart';
import 'kb_data_view.dart';
import 'kb_deadline.dart';
import 'kb_graph_view.dart';
import 'kb_query_controller.dart';
import 'kb_review_page.dart';
import 'kb_saved_search.dart';
import 'kb_search_property.dart';
import 'kb_tasks.dart';

/// Reusable dialog helper to create a new folder in the active KB (initializes
/// a blank `未命名.md` inside that folder).
Future<KbOpenTab?> showKbCreateFolderDialog(
  BuildContext context,
  WidgetRef ref,
) async {
  final folder = await showDialog<String?>(
    context: context,
    builder: (_) => const _CreateFolderDialog(),
  );
  if (folder == null) {
    return null;
  }
  return ref.read(kbProvider.notifier).createFolder(folder);
}

/// Reusable dialog helper to rename a note (with backlink auto-refactor toggle).
Future<bool> showKbRenameNoteDialog(
  BuildContext context,
  WidgetRef ref,
  String fromRelPath, {
  KbId? kbId,
}) async {
  final before = ref.read(kbProvider);
  final source = kbId ?? before.activeKbId;
  if (source == null) return false;
  final submitted = await showDialog<({String to, bool? updateLinks})?>(
    context: context,
    builder: (_) => _RenameNoteDialog(fromRelPath: fromRelPath),
  );
  if (submitted == null ||
      !context.mounted ||
      ref.read(kbProvider).hostId != before.hostId) {
    return false;
  }
  final res = await ref
      .read(kbProvider.notifier)
      .renameNote(
        sourceKbId: source,
        fromRelPath: fromRelPath,
        toRelPath: submitted.to,
        updateLinks: submitted.updateLinks,
      );
  return res != null;
}

/// Reusable confirmation dialog to soft-delete a note into Trash.
Future<bool> confirmKbDeleteNoteDialog(
  BuildContext context,
  WidgetRef ref,
  String relPath, {
  KbId? kbId,
}) async {
  final before = ref.read(kbProvider);
  final source = kbId ?? before.activeKbId;
  if (source == null) return false;
  final ok = await showDialog<bool>(
    context: context,
    builder: (ctx) => AlertDialog(
      title: const Text('移入回收站'),
      content: Text('确定将「${kbFilenameStem(relPath)}」移入回收站吗？可随时在回收站中恢复。'),
      actions: <Widget>[
        TextButton(
          onPressed: () => Navigator.of(ctx).pop(false),
          child: const Text('取消'),
        ),
        FilledButton(
          key: const ValueKey<String>('kb-delete-confirm'),
          onPressed: () => Navigator.of(ctx).pop(true),
          child: const Text('移入回收站'),
        ),
      ],
    ),
  );
  if (ok == true &&
      context.mounted &&
      ref.read(kbProvider).hostId == before.hostId) {
    final deleted = await ref
        .read(kbProvider.notifier)
        .deleteNote(relPath, sourceKbId: source);
    if (!deleted && context.mounted) {
      final message = ref.read(kbProvider).errorMessage;
      if (message != null) {
        ScaffoldMessenger.maybeOf(
          context,
        )?.showSnackBar(SnackBar(content: Text(message)));
      }
    }
    return deleted;
  }
  return false;
}

/// Pure Obsidian-style Mobile Knowledge Base browser:
/// - Zero second horizontal tab bar
/// - Single-line `42pt` filename-stem rows (zero `.md` subtitles, zero
///   permanent per-row `+` / `···` buttons; long-press opens native action sheet)
/// - Ultra-quiet collapsed-by-default collapsible sections (`书签`, `标签`,
///   `回收站`) sitting below the file tree inside the same calm scroll view
/// - Inline full-text & structured tag/folder/type search toggled by top `🔍`
class KbBrowserPane extends ConsumerStatefulWidget {
  const KbBrowserPane({
    super.key,
    required this.onNoteOpened,
    this.searchActive = false,
    this.onSearchActiveChanged,
    this.onNavigateToHosts,
    this.onNavigateToThreads,
  });

  final void Function(KbOpenTab tab, {bool autofocusInlineTitle}) onNoteOpened;
  final bool searchActive;
  final ValueChanged<bool>? onSearchActiveChanged;
  final VoidCallback? onNavigateToHosts;
  final VoidCallback? onNavigateToThreads;

  @override
  ConsumerState<KbBrowserPane> createState() => _KbBrowserPaneState();
}

class _KbBrowserPaneState extends ConsumerState<KbBrowserPane> {
  final Set<String> _collapsedFolders = <String>{};
  late final _searchController = KbQueryController(_onSearchChanged);
  Timer? _searchDebounce;

  bool _treeExpanded = true;
  bool _viewsExpanded = false;
  bool _bookmarksExpanded = false;
  bool _tagsExpanded = false;
  bool _trashExpanded = false;

  @override
  void dispose() {
    _searchDebounce?.cancel();
    _searchController.dispose();
    super.dispose();
  }

  @override
  void didUpdateWidget(covariant KbBrowserPane oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.searchActive && !widget.searchActive) {
      _searchDebounce?.cancel();
      _searchController.reset();
    }
  }

  void _onSearchChanged(String value) {
    setState(() {});
    _searchDebounce?.cancel();
    final active = ref.read(kbProvider).activeKbId;
    _searchDebounce = Timer(const Duration(milliseconds: 220), () {
      if (mounted &&
          widget.searchActive &&
          active == ref.read(kbProvider).activeKbId) {
        unawaited(ref.read(kbProvider.notifier).searchNotes(text: value));
      }
    });
  }

  Future<void> _openPath(
    String relPath, {
    KbTaskItem? task,
    String? search,
    KbSearchHit? hit,
  }) async {
    final notifier = ref.read(kbProvider.notifier);
    final tab = await notifier.openNote(relPath, fromSearch: hit);
    if (tab != null &&
        mounted &&
        ref.read(kbProvider).activeTabKey == tab.key) {
      final index = task != null
          ? kbTaskBlock(tab, task)
          : hit?.passage != null
          ? hit!.passage!.blockIndex
          : search == null
          ? null
          : kbSearchBlock(tab.workingRawContent, search);
      if (index != null) {
        notifier.revealSourceBlock(tab, index);
      }
      if (index == null && task != null) {
        notifier.reportError('原文已更新，请在最新内容中核对待办。');
      }
      widget.onNoteOpened(tab);
    }
  }

  Future<void> _ask(KbSummary library) async {
    if (_searchController.composing) return;
    FocusScope.of(context).unfocus();
    await Navigator.of(context).push<void>(
      MaterialPageRoute(
        builder: (_) => KbAskPage(
          library: library,
          initialQuestion: widget.searchActive ? _searchController.query : '',
          initialFolder: widget.searchActive
              ? ref.read(kbProvider).searchFolderPrefix
              : null,
        ),
      ),
    );
  }

  Future<void> _chooseProperty(KbState state) async {
    if (_searchController.composing) return;
    _searchDebounce?.cancel();
    final query = _searchController.query.trim();
    final result = await editKbSearchProperty(
      context,
      types: state.noteTypes,
      initial: state.searchProperty,
      query: query,
    );
    if (!mounted || !widget.searchActive) return;
    final current = ref.read(kbProvider);
    if (state.hostId != current.hostId ||
        state.activeKbId != current.activeKbId) {
      return;
    }
    if (result == null) {
      if (query != current.searchQueryText) _onSearchChanged(query);
      return;
    }
    if (result.condition.field == 'owner' &&
        result.condition.value == query &&
        state.searchProperty == null) {
      _searchController.reset();
    }
    await ref
        .read(kbProvider.notifier)
        .searchNotes(text: _searchController.query, property: result);
  }

  Future<void> _openTasks(KbSummary kb, {KbSavedSearch? initial}) async {
    await Navigator.of(context).push<void>(
      MaterialPageRoute(
        builder: (_) => KbTasksPage(
          library: kb,
          initial: initial,
          onOpen: (item) async {
            if (!mounted) {
              return;
            }
            final current = ref.read(kbProvider).activeKb;
            if (current?.hostId == kb.hostId && current?.id == kb.id) {
              await _openPath(item.relPath, task: item);
            }
          },
        ),
      ),
    );
  }

  Future<void> _createBlankInFolder(String folderPath) async {
    final tab = await ref
        .read(kbProvider.notifier)
        .createBlankNote(folderPrefix: folderPath);
    if (tab != null && mounted) {
      widget.onNoteOpened(tab, autofocusInlineTitle: true);
    }
  }

  Future<void> _showFolderActionSheet(KbTreeNode folder) async {
    final kbState = ref.read(kbProvider);
    final colors = PigcodeColors.of(context);
    await showModalBottomSheet<void>(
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
                folder.name,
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
            _ActionSheetItem(
              key: ValueKey<String>('kb-folder-action-new-${folder.relPath}'),
              icon: Icons.edit_note_outlined,
              label: '在此目录新建笔记',
              enabled: kbState.isOnline,
              onTap: () {
                Navigator.of(sheetCtx).pop();
                unawaited(_createBlankInFolder(folder.relPath));
              },
            ),
            const SizedBox(height: 8),
          ],
        ),
      ),
    );
  }

  Future<void> _showNoteActionSheet(KbTreeNode note) async {
    final kbState = ref.read(kbProvider);
    final colors = PigcodeColors.of(context);
    final isBookmarked = kbState.isBookmarked(note.relPath);
    final stem = kbFilenameStem(note.relPath);

    await showModalBottomSheet<void>(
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
                stem,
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
            _ActionSheetItem(
              key: ValueKey<String>('kb-note-action-open-${note.relPath}'),
              icon: Icons.open_in_new_rounded,
              label: '打开笔记',
              onTap: () {
                Navigator.of(sheetCtx).pop();
                unawaited(_openPath(note.relPath));
              },
            ),
            const PigcodeHairline(indent: 52),
            _ActionSheetItem(
              key: ValueKey<String>('kb-note-action-rename-${note.relPath}'),
              icon: Icons.drive_file_rename_outline_rounded,
              label: '重命名（同步重构双链）',
              enabled: kbState.isOnline,
              onTap: () {
                Navigator.of(sheetCtx).pop();
                unawaited(showKbRenameNoteDialog(context, ref, note.relPath));
              },
            ),
            const PigcodeHairline(indent: 52),
            _ActionSheetItem(
              key: ValueKey<String>('kb-note-action-bookmark-${note.relPath}'),
              icon: isBookmarked
                  ? Icons.bookmark_rounded
                  : Icons.bookmark_border_rounded,
              label: isBookmarked ? '取消书签' : '加入书签',
              enabled: kbState.isOnline,
              onTap: () {
                Navigator.of(sheetCtx).pop();
                unawaited(
                  ref
                      .read(kbProvider.notifier)
                      .toggleBookmark(relPath: note.relPath, title: stem),
                );
              },
            ),
            const PigcodeHairline(indent: 52),
            _ActionSheetItem(
              key: ValueKey<String>('kb-note-action-delete-${note.relPath}'),
              icon: Icons.delete_outline_rounded,
              label: '移入回收站',
              iconColor: colors.danger,
              labelColor: colors.danger,
              enabled: kbState.isOnline,
              onTap: () {
                Navigator.of(sheetCtx).pop();
                unawaited(
                  confirmKbDeleteNoteDialog(context, ref, note.relPath),
                );
              },
            ),
            const SizedBox(height: 8),
          ],
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final kbState = ref.watchKbPanels();

    if (widget.searchActive) {
      return _buildSearchSection(colors, kbState);
    }

    final notifier = ref.read(kbProvider.notifier);
    final offlineCache = notifier.offlineCache;

    if (kbState.isLoadingTree && kbState.treeNodes.isEmpty) {
      return const Center(child: CircularProgressIndicator(strokeWidth: 2));
    }

    final rows = _treeRows(kbState);
    final collapsibleTree = kbState.totalNotes > 16;
    return RefreshIndicator(
      onRefresh: notifier.refreshTree,
      child: CustomScrollView(
        key: const ValueKey<String>('kb-browser-scroll'),
        physics: const AlwaysScrollableScrollPhysics(),
        slivers: [
          SliverList.list(
            children: [
              const SizedBox(height: 6),
              if (kbState.activeKb case final library?) ...[
                KbTaskReminder(
                  lib: library,
                  onOpen: (search) =>
                      unawaited(_openTasks(library, initial: search)),
                ),
                KbResumeCapture(lib: library, online: kbState.isOnline),
                KbSearchShortcuts(
                  lib: library,
                  onSelect: (entry) {
                    if (entry.tasks) {
                      unawaited(_openTasks(library, initial: entry));
                    } else {
                      _searchDebounce?.cancel();
                      _searchController.reset(entry.text);
                      widget.onSearchActiveChanged?.call(true);
                      unawaited(
                        notifier.searchNotes(
                          text: entry.text,
                          tag: entry.tag,
                          clearTag: entry.tag == null,
                          folderPrefix: entry.folder,
                          clearFolder: entry.folder == null,
                          noteType: entry.type,
                          clearType: entry.type == null,
                          property: entry.property,
                          clearProperty: entry.property == null,
                          related: entry.related,
                        ),
                      );
                    }
                  },
                ),
                _buildQuietNavigationRow(
                  key: const ValueKey('kb-section-ask'),
                  colors: colors,
                  icon: Icons.question_answer_outlined,
                  label: '问当前库',
                  onTap: () => unawaited(_ask(library)),
                ),
                _buildQuietNavigationRow(
                  key: const ValueKey('kb-section-review'),
                  colors: colors,
                  icon: Icons.fact_check_outlined,
                  label: kbReviewTitle(library),
                  onTap: () => unawaited(KbReviewPage.open(context, library)),
                ),
                _buildQuietNavigationRow(
                  key: const ValueKey('kb-section-tasks'),
                  colors: colors,
                  icon: Icons.check_box_outlined,
                  label: '待办事项',
                  onTap: () => unawaited(_openTasks(library)),
                ),
                const PigcodeHairline(indent: 16),
                const SizedBox(height: 6),
                if (collapsibleTree)
                  _buildCollapsibleHeader(
                    key: const ValueKey('kb-section-folders'),
                    colors: colors,
                    icon: Icons.folder_copy_outlined,
                    label: '笔记目录 · ${kbState.totalNotes} 篇',
                    expanded: _treeExpanded,
                    onTap: () => setState(() => _treeExpanded = !_treeExpanded),
                  ),
              ],
            ],
          ),
          if (kbState.treeNodes.isEmpty)
            SliverToBoxAdapter(
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 28,
                  vertical: 48,
                ),
                child: Text(
                  kbState.isOnline ? '当前知识库尚无笔记，点击右上角「+」开始写作' : '离线模式下暂无缓存目录',
                  textAlign: TextAlign.center,
                  style: TextStyle(fontSize: 13.5, color: colors.textMuted),
                ),
              ),
            )
          else if (!collapsibleTree || _treeExpanded)
            SliverFixedExtentList.builder(
              itemExtent: 42,
              itemCount: rows.length,
              itemBuilder: (context, i) => _treeRow(
                colors,
                kbState,
                rows[i].$1,
                rows[i].$2,
                offlineCache,
              ),
            ),
          SliverList.list(
            children: [
              const SizedBox(height: 20),
              const PigcodeHairline(indent: 16),
              const SizedBox(height: 8),
              // Ultra-quiet collapsible sections below the tree (collapsed by default).
              _buildCollapsibleHeader(
                key: const ValueKey<String>('kb-section-views'),
                colors: colors,
                icon: Icons.table_chart_outlined,
                label: '视图',
                expanded: _viewsExpanded,
                onTap: () {
                  final next = !_viewsExpanded;
                  setState(() => _viewsExpanded = next);
                  if (next) {
                    unawaited(notifier.loadViews());
                  }
                },
              ),
              if (_viewsExpanded) ..._buildViewRows(colors, kbState),
              _buildQuietNavigationRow(
                key: const ValueKey<String>('kb-section-graph'),
                colors: colors,
                icon: Icons.hub_outlined,
                label: '图谱',
                onTap: () {
                  unawaited(
                    Navigator.of(context).push<void>(
                      MaterialPageRoute<void>(
                        builder: (_) => KbGlobalGraphPage(
                          onNavigateToHosts: widget.onNavigateToHosts,
                          onNavigateToThreads: widget.onNavigateToThreads,
                        ),
                      ),
                    ),
                  );
                },
              ),
              _buildCollapsibleHeader(
                key: const ValueKey<String>('kb-section-bookmarks'),
                colors: colors,
                icon: Icons.bookmark_border_rounded,
                label: '书签',
                expanded: _bookmarksExpanded,
                onTap: () {
                  final next = !_bookmarksExpanded;
                  setState(() => _bookmarksExpanded = next);
                  if (next) {
                    unawaited(notifier.loadBookmarks());
                  }
                },
              ),
              if (_bookmarksExpanded) ..._buildBookmarkRows(colors, kbState),
              _buildCollapsibleHeader(
                key: const ValueKey<String>('kb-section-tags'),
                colors: colors,
                icon: Icons.tag_rounded,
                label: '标签',
                expanded: _tagsExpanded,
                onTap: () => setState(() => _tagsExpanded = !_tagsExpanded),
              ),
            ],
          ),
          if (_tagsExpanded)
            _TagRows(
              key: ValueKey(kbState.activeKbId),
              tags: kbState.tagCounts,
              onSelect: (tag) {
                _searchController.reset();
                widget.onSearchActiveChanged?.call(true);
                unawaited(
                  notifier.searchNotes(
                    tag: tag,
                    text: '',
                    clearFolder: true,
                    clearType: true,
                  ),
                );
              },
            ),
          SliverList.list(
            children: [
              _buildCollapsibleHeader(
                key: const ValueKey<String>('kb-section-trash'),
                colors: colors,
                icon: Icons.delete_outline_rounded,
                label: '回收站',
                expanded: _trashExpanded,
                onTap: () {
                  final next = !_trashExpanded;
                  setState(() => _trashExpanded = next);
                  if (next) {
                    unawaited(notifier.loadTrash());
                  }
                },
              ),
              if (_trashExpanded) ..._buildTrashRows(colors, kbState),

              const SizedBox(height: 36),
            ],
          ),
        ],
      ),
    );
  }

  // Flatten only when an immutable tree arrives or a folder changes.
  // The sliver builds row widgets and looks up drafts on demand.
  List<KbTreeNode>? _treeSource;
  String? _library;
  final _flattened = <(KbTreeNode, int)>[];
  List<(KbTreeNode, int)> _treeRows(KbState state) {
    if (_library != state.activeKbId) {
      _library = state.activeKbId;
      _treeSource = null;
      _treeExpanded = true;
      _collapsedFolders.clear();
    }
    if (identical(_treeSource, state.treeNodes)) return _flattened;
    _treeSource = state.treeNodes;
    _flattened.clear();
    void add(List<KbTreeNode> children, int depth) {
      for (final n in children) {
        if (n.kind == KbTreeNodeKind.folder) {
          _flattened.add((n, depth));
          if (!_collapsedFolders.contains(n.relPath)) {
            add(n.children, depth + 1);
          }
        } else if (n.kind == KbTreeNodeKind.note) {
          _flattened.add((n, depth));
        }
      }
    }

    add(state.treeNodes, 0);
    return _flattened;
  }

  Widget _treeRow(
    PigcodeColors colors,
    KbState kbState,
    KbTreeNode node,
    int depth,
    KbOfflineCache offlineCache,
  ) {
    final activeKbId = kbState.activeKbId;
    final activeRelPath = kbState.activeTab?.relPath;
    final indent = 16.0 + depth.clamp(0, 7) * 18.0;
    if (node.kind == KbTreeNodeKind.folder) {
      final collapsed = _collapsedFolders.contains(node.relPath);
      return InkWell(
        key: ValueKey<String>('kb-folder-${node.relPath}'),
        onTap: () => setState(() {
          _treeSource = null;
          if (collapsed) {
            _collapsedFolders.remove(node.relPath);
          } else {
            _collapsedFolders.add(node.relPath);
          }
        }),
        onLongPress: () => unawaited(_showFolderActionSheet(node)),
        splashColor: Colors.transparent,
        highlightColor: colors.hover,
        child: SizedBox(
          height: 42,
          child: Padding(
            padding: EdgeInsets.fromLTRB(indent, 0, 16, 0),
            child: Row(
              children: <Widget>[
                Icon(
                  collapsed
                      ? Icons.chevron_right_rounded
                      : Icons.expand_more_rounded,
                  size: 16,
                  color: colors.textMuted,
                ),
                const SizedBox(width: 6),
                Icon(Icons.folder_outlined, size: 16, color: colors.textMuted),
                const SizedBox(width: 10),
                Expanded(
                  child: Text(
                    node.name,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 14.5,
                      fontWeight: FontWeight.w500,
                      color: colors.textPrimary,
                    ),
                  ),
                ),
              ],
            ),
          ),
        ),
      );
    }
    final isSelected = activeRelPath == node.relPath;
    final hasOfflineDraft =
        activeKbId != null &&
        kbState.pendingDrafts.containsKey(
          KbOfflineCache.noteKeyFor(activeKbId, node.relPath),
        );
    final isCached =
        !kbState.isOnline &&
        activeKbId != null &&
        offlineCache.readCachedNote(activeKbId, node.relPath) != null;
    final displayStem = kbFilenameStem(node.relPath);

    return InkWell(
      key: ValueKey<String>('kb-tree-note-${node.relPath}'),
      onTap: () => unawaited(_openPath(node.relPath)),
      onLongPress: () => unawaited(_showNoteActionSheet(node)),
      splashColor: Colors.transparent,
      highlightColor: colors.hover,
      child: Container(
        height: 42,
        color: isSelected ? colors.selected : Colors.transparent,
        padding: EdgeInsets.fromLTRB(indent + 22, 0, 16, 0),
        child: Row(
          children: <Widget>[
            Icon(
              Icons.description_outlined,
              size: 16,
              color: isSelected ? colors.textPrimary : colors.textMuted,
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Text(
                displayStem,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  fontSize: 14.5,
                  fontWeight: isSelected ? FontWeight.w500 : FontWeight.w400,
                  color: colors.textPrimary,
                ),
              ),
            ),
            if (hasOfflineDraft)
              Padding(
                padding: const EdgeInsets.only(left: 8),
                child: PigcodeStatusDot(color: colors.warning, size: 6),
              )
            else if (!kbState.isOnline && isCached)
              Padding(
                padding: const EdgeInsets.only(left: 8),
                child: Icon(
                  Icons.offline_pin_outlined,
                  size: 14,
                  color: colors.textMuted,
                ),
              ),
          ],
        ),
      ),
    );
  }

  Widget _buildCollapsibleHeader({
    required Key key,
    required PigcodeColors colors,
    required IconData icon,
    required String label,
    required bool expanded,
    required VoidCallback onTap,
  }) {
    return Builder(
      key: key,
      builder: (rowContext) => InkWell(
        onTap: () {
          onTap();
          if (!expanded) {
            WidgetsBinding.instance.addPostFrameCallback((_) {
              if (!rowContext.mounted) return;
              final scroll = Scrollable.maybeOf(rowContext);
              final view = scroll?.context.findRenderObject();
              final header = rowContext.findRenderObject();
              if (view is! RenderBox ||
                  header is! RenderBox ||
                  !header.hasSize ||
                  !view.hasSize) {
                return;
              }
              final bottom = header
                  .localToGlobal(Offset(0, header.size.height), ancestor: view)
                  .dy;
              // Expose the first results if they would otherwise be below
              // the screen. Leave the user's position alone when they fit.
              if (view.size.height - bottom >= 168) return;
              unawaited(
                Scrollable.ensureVisible(
                  rowContext,
                  alignment: .20,
                  duration: MediaQuery.disableAnimationsOf(rowContext)
                      ? Duration.zero
                      : const Duration(milliseconds: 160),
                  curve: Curves.easeOut,
                ),
              );
            });
          }
        },
        splashColor: Colors.transparent,
        highlightColor: colors.hover,
        child: SizedBox(
          height: 42,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 16),
            child: Row(
              children: <Widget>[
                Icon(
                  expanded
                      ? Icons.expand_more_rounded
                      : Icons.chevron_right_rounded,
                  size: 16,
                  color: colors.textMuted,
                ),
                const SizedBox(width: 6),
                Icon(icon, size: 16, color: colors.textMuted),
                const SizedBox(width: 10),
                Expanded(
                  child: Text(
                    label,
                    style: TextStyle(
                      fontSize: 14,
                      fontWeight: FontWeight.w500,
                      color: colors.textSecondary,
                    ),
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildQuietNavigationRow({
    required Key key,
    required PigcodeColors colors,
    required IconData icon,
    required String label,
    required VoidCallback onTap,
  }) {
    return InkWell(
      key: key,
      onTap: onTap,
      splashColor: Colors.transparent,
      highlightColor: colors.hover,
      child: SizedBox(
        height: 42,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 16),
          child: Row(
            children: <Widget>[
              const SizedBox(width: 22),
              Icon(icon, size: 16, color: colors.textMuted),
              const SizedBox(width: 10),
              Expanded(
                child: Text(
                  label,
                  style: TextStyle(
                    fontSize: 14,
                    fontWeight: FontWeight.w500,
                    color: colors.textSecondary,
                  ),
                ),
              ),
              Icon(
                Icons.chevron_right_rounded,
                size: 16,
                color: colors.textMuted,
              ),
            ],
          ),
        ),
      ),
    );
  }

  List<Widget> _buildViewRows(PigcodeColors colors, KbState kbState) {
    final rows = <Widget>[
      InkWell(
        key: const ValueKey<String>('kb-view-item-all'),
        onTap: () {
          unawaited(
            Navigator.of(context).push<void>(
              MaterialPageRoute<void>(
                builder: (_) => KbDataViewPage(
                  initialView: buildDefaultAllNotesView(
                    noteTypes: kbState.noteTypes,
                  ),
                  isSavedView: false,
                  onNavigateToHosts: widget.onNavigateToHosts,
                  onNavigateToThreads: widget.onNavigateToThreads,
                ),
              ),
            ),
          );
        },
        splashColor: Colors.transparent,
        highlightColor: colors.hover,
        child: SizedBox(
          height: 40,
          child: Padding(
            padding: const EdgeInsets.fromLTRB(44, 0, 16, 0),
            child: Row(
              children: <Widget>[
                Icon(
                  Icons.table_rows_outlined,
                  size: 15,
                  color: colors.textMuted,
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    '所有笔记',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(fontSize: 14, color: colors.textPrimary),
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    ];

    for (final v in kbState.dataViews) {
      final layoutIcon = switch (v.layout) {
        KbViewLayout.board => Icons.view_kanban_outlined,
        KbViewLayout.card => Icons.grid_view_outlined,
        _ => Icons.table_rows_outlined,
      };
      rows.add(
        InkWell(
          key: ValueKey<String>('kb-view-item-${v.slug}'),
          onTap: () {
            unawaited(
              Navigator.of(context).push<void>(
                MaterialPageRoute<void>(
                  builder: (_) => KbDataViewPage(
                    initialView: v,
                    isSavedView: true,
                    onNavigateToHosts: widget.onNavigateToHosts,
                    onNavigateToThreads: widget.onNavigateToThreads,
                  ),
                ),
              ),
            );
          },
          splashColor: Colors.transparent,
          highlightColor: colors.hover,
          child: SizedBox(
            height: 40,
            child: Padding(
              padding: const EdgeInsets.fromLTRB(44, 0, 16, 0),
              child: Row(
                children: <Widget>[
                  Icon(layoutIcon, size: 15, color: colors.textMuted),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      v.name,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 14, color: colors.textPrimary),
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      );
    }

    if (kbState.isOnline) {
      rows.add(
        Padding(
          padding: const EdgeInsets.fromLTRB(44, 4, 16, 8),
          child: Row(
            children: <Widget>[
              InkWell(
                key: const ValueKey<String>('kb-view-create-button'),
                borderRadius: BorderRadius.circular(6),
                onTap: () async {
                  final created = await showKbCreateViewSheet(context, ref);
                  if (created != null && mounted) {
                    await Navigator.of(context).push<void>(
                      MaterialPageRoute<void>(
                        builder: (_) => KbDataViewPage(
                          initialView: created,
                          isSavedView: true,
                          onNavigateToHosts: widget.onNavigateToHosts,
                          onNavigateToThreads: widget.onNavigateToThreads,
                        ),
                      ),
                    );
                  }
                },
                child: Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 6,
                    vertical: 4,
                  ),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: <Widget>[
                      Icon(
                        Icons.add_rounded,
                        size: 15,
                        color: colors.textMuted,
                      ),
                      const SizedBox(width: 4),
                      Text(
                        '新建视图',
                        style: TextStyle(
                          fontSize: 12.5,
                          color: colors.textSecondary,
                        ),
                      ),
                    ],
                  ),
                ),
              ),
              const SizedBox(width: 12),
              InkWell(
                key: const ValueKey<String>('kb-manage-types-button'),
                borderRadius: BorderRadius.circular(6),
                onTap: () => unawaited(showKbNoteTypesSheet(context, ref)),
                child: Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 6,
                    vertical: 4,
                  ),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: <Widget>[
                      Icon(
                        Icons.schema_outlined,
                        size: 14,
                        color: colors.textMuted,
                      ),
                      const SizedBox(width: 4),
                      Text(
                        '笔记类型',
                        style: TextStyle(
                          fontSize: 12.5,
                          color: colors.textSecondary,
                        ),
                      ),
                    ],
                  ),
                ),
              ),
            ],
          ),
        ),
      );
    }
    return rows;
  }

  List<Widget> _buildBookmarkRows(PigcodeColors colors, KbState kbState) {
    if (kbState.bookmarks.isEmpty) {
      return <Widget>[
        Padding(
          padding: const EdgeInsets.fromLTRB(44, 6, 16, 12),
          child: Text(
            '暂无书签',
            style: TextStyle(fontSize: 13, color: colors.textMuted),
          ),
        ),
      ];
    }
    return <Widget>[
      for (final item in kbState.bookmarks)
        InkWell(
          key: ValueKey<String>('kb-bookmark-${item.target}'),
          onTap: () => unawaited(_openPath(item.target)),
          onLongPress: kbState.isOnline
              ? () => unawaited(
                  ref
                      .read(kbProvider.notifier)
                      .toggleBookmark(relPath: item.target, title: item.title),
                )
              : null,
          child: SizedBox(
            height: 40,
            child: Padding(
              padding: const EdgeInsets.fromLTRB(44, 0, 16, 0),
              child: Align(
                alignment: Alignment.centerLeft,
                child: Text(
                  kbFilenameStem(item.target),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(fontSize: 14, color: colors.textPrimary),
                ),
              ),
            ),
          ),
        ),
    ];
  }

  List<Widget> _buildTrashRows(PigcodeColors colors, KbState kbState) {
    final notifier = ref.read(kbProvider.notifier);
    if (kbState.isLoadingTrash && kbState.trashItems.isEmpty) {
      return const <Widget>[
        Padding(
          padding: EdgeInsets.symmetric(vertical: 12),
          child: Center(
            child: SizedBox(
              width: 18,
              height: 18,
              child: CircularProgressIndicator(strokeWidth: 2),
            ),
          ),
        ),
      ];
    }
    if (kbState.trashItems.isEmpty) {
      return <Widget>[
        Padding(
          padding: const EdgeInsets.fromLTRB(44, 6, 16, 12),
          child: Text(
            '回收站为空',
            style: TextStyle(fontSize: 13, color: colors.textMuted),
          ),
        ),
      ];
    }
    return <Widget>[
      Padding(
        padding: const EdgeInsets.fromLTRB(44, 2, 12, 4),
        child: Row(
          children: <Widget>[
            Expanded(
              child: Text(
                '共 ${kbState.trashItems.length} 项',
                style: TextStyle(fontSize: 12, color: colors.textMuted),
              ),
            ),
            TextButton(
              key: const ValueKey<String>('kb-trash-purge-all'),
              style: TextButton.styleFrom(
                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
                minimumSize: const Size(0, 28),
              ),
              onPressed: kbState.isOnline
                  ? () => unawaited(notifier.purgeTrashItem())
                  : null,
              child: Text(
                '清空',
                style: TextStyle(fontSize: 12, color: colors.danger),
              ),
            ),
          ],
        ),
      ),
      for (final item in kbState.trashItems)
        Padding(
          key: ValueKey<String>('kb-trash-item-${item.id}'),
          padding: const EdgeInsets.fromLTRB(44, 4, 12, 4),
          child: Row(
            children: <Widget>[
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      kbFilenameStem(item.originalPath),
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 14, color: colors.textPrimary),
                    ),
                    Text(
                      formatTimestampShort(item.deletedAt),
                      style: TextStyle(fontSize: 11.5, color: colors.textMuted),
                    ),
                  ],
                ),
              ),
              TextButton(
                key: ValueKey<String>('kb-trash-restore-${item.id}'),
                style: TextButton.styleFrom(
                  padding: const EdgeInsets.symmetric(horizontal: 8),
                  minimumSize: const Size(0, 30),
                ),
                onPressed: kbState.isOnline
                    ? () => unawaited(notifier.restoreTrashItem(item.id))
                    : null,
                child: const Text('恢复', style: TextStyle(fontSize: 13)),
              ),
              IconButton(
                key: ValueKey<String>('kb-trash-purge-${item.id}'),
                tooltip: '彻底清除',
                visualDensity: VisualDensity.compact,
                constraints: const BoxConstraints(minWidth: 32, minHeight: 32),
                padding: EdgeInsets.zero,
                onPressed: kbState.isOnline
                    ? () => unawaited(notifier.purgeTrashItem(trashId: item.id))
                    : null,
                icon: Icon(
                  Icons.delete_forever_outlined,
                  size: 17,
                  color: colors.danger,
                ),
              ),
            ],
          ),
        ),
    ];
  }

  Map<String, int>? _lastTags;
  List<String> _orderedTags = const [];
  Iterable<String> _tagsForSearch(KbState state) sync* {
    if (!identical(_lastTags, state.tagCounts)) {
      _lastTags = state.tagCounts;
      _orderedTags = state.tagCounts.keys.toList()..sort();
    }
    // A tag chosen outside the first eight must still have a visible
    // control to remove the filter, even when it has no remaining notes.
    final selected = state.searchTagFilter;
    if (selected != null) yield selected;
    yield* _orderedTags
        .where((t) => t != selected)
        .take(selected == null ? 8 : 7);
  }

  Widget _buildSearchSection(PigcodeColors colors, KbState kbState) {
    final notifier = ref.read(kbProvider.notifier);
    final allTags = _tagsForSearch(kbState);
    final folders = kbState.folderPaths;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 10, 12, 8),
          child: Row(
            children: <Widget>[
              Expanded(
                child: TextField(
                  key: const ValueKey<String>('kb-search-input'),
                  controller: _searchController,
                  autofocus: true,
                  onSubmitted: (_) {
                    if (_searchController.composing) return;
                    _searchDebounce?.cancel();
                    unawaited(
                      notifier.searchNotes(text: _searchController.query),
                    );
                  },
                  decoration: InputDecoration(
                    hintText: '标题、路径、问题或 #标签',
                    isDense: true,
                    prefixIcon: const Icon(Icons.search_rounded, size: 18),
                    suffixIcon: _searchController.text.isNotEmpty
                        ? IconButton(
                            tooltip: '清除笔记搜索',
                            onPressed: () {
                              _searchDebounce?.cancel();
                              _searchController.reset();
                              unawaited(notifier.searchNotes(text: ''));
                            },
                            icon: const Icon(Icons.close_rounded, size: 16),
                          )
                        : null,
                  ),
                ),
              ),
              if (kbState.activeKb case final lib?)
                KbPinSearch(
                  search: KbSavedSearch(
                    host: lib.hostId,
                    kb: lib.id,
                    text: _searchController.query.trim(),
                    tag: kbState.searchTagFilter,
                    folder: kbState.searchFolderPrefix,
                    type: kbState.searchTypeFilter,
                    property: kbState.searchProperty,
                    related: kbState.searchRelated,
                  ),
                ),
              if (widget.onSearchActiveChanged != null) ...<Widget>[
                const SizedBox(width: 4),
                TextButton(
                  key: const ValueKey<String>('kb-search-close'),
                  onPressed: () {
                    _searchDebounce?.cancel();
                    _searchController.reset();
                    notifier.clearSearch();
                    widget.onSearchActiveChanged!(false);
                  },
                  child: Text(
                    '取消',
                    style: TextStyle(
                      fontSize: 13.5,
                      color: colors.textSecondary,
                    ),
                  ),
                ),
              ],
            ],
          ),
        ),
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
          child: SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            child: Row(
              children: <Widget>[
                if (kbState.activeKb case final library?) ...[
                  _FilterChip(
                    key: const ValueKey('kb-search-ask'),
                    label: '问当前库',
                    selected: false,
                    onTap: () => unawaited(_ask(library)),
                  ),
                  const SizedBox(width: 6),
                ],
                _FilterChip(
                  key: const ValueKey('kb-search-property'),
                  label: kbState.searchProperty?.caption ?? '筛选属性',
                  selected: kbState.searchProperty != null,
                  onTap: () => unawaited(_chooseProperty(kbState)),
                ),
                if (kbState.searchProperty != null)
                  IconButton(
                    key: const ValueKey('kb-search-property-clear'),
                    tooltip: '移除属性筛选',
                    visualDensity: VisualDensity.compact,
                    onPressed: () =>
                        unawaited(notifier.searchNotes(clearProperty: true)),
                    icon: const Icon(Icons.close_rounded, size: 16),
                  ),
                const SizedBox(width: 6),
                if (kbState.isOnline) ...[
                  _FilterChip(
                    key: const ValueKey('kb-search-related'),
                    label: '包含相关笔记',
                    selected: kbState.searchRelated,
                    onTap: () => unawaited(
                      notifier.searchNotes(related: !kbState.searchRelated),
                    ),
                  ),
                  const SizedBox(width: 6),
                ],
                for (final tag in allTags.take(8)) ...<Widget>[
                  _FilterChip(
                    key: ValueKey<String>('kb-search-tag-chip-$tag'),
                    label: '#$tag',
                    selected: kbState.searchTagFilter == tag,
                    onTap: () => unawaited(
                      notifier.searchNotes(
                        tag: kbState.searchTagFilter == tag ? null : tag,
                        clearTag: kbState.searchTagFilter == tag,
                      ),
                    ),
                  ),
                  const SizedBox(width: 6),
                ],
                for (final folder in folders.take(6)) ...<Widget>[
                  _FilterChip(
                    key: ValueKey<String>('kb-search-folder-chip-$folder'),
                    label: '$folder/',
                    selected: kbState.searchFolderPrefix == folder,
                    onTap: () => unawaited(
                      notifier.searchNotes(
                        folderPrefix: kbState.searchFolderPrefix == folder
                            ? null
                            : folder,
                        clearFolder: kbState.searchFolderPrefix == folder,
                      ),
                    ),
                  ),
                  const SizedBox(width: 6),
                ],
                for (final t in kbState.noteTypes) ...<Widget>[
                  _FilterChip(
                    key: ValueKey<String>('kb-search-type-chip-${t.slug}'),
                    label: '类型:${t.name}',
                    selected: kbState.searchTypeFilter == t.slug,
                    onTap: () => unawaited(
                      notifier.searchNotes(
                        noteType: kbState.searchTypeFilter == t.slug
                            ? null
                            : t.slug,
                        clearType: kbState.searchTypeFilter == t.slug,
                      ),
                    ),
                  ),
                  const SizedBox(width: 6),
                ],
              ],
            ),
          ),
        ),
        if (!kbState.isOnline)
          Padding(
            padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
            child: Text(
              '离线时只搜索已缓存笔记，暂不扩展问句和双链。',
              style: TextStyle(fontSize: 12, color: colors.textMuted),
            ),
          ),
        const PigcodeHairline(),
        Expanded(
          child: kbState.isSearching && kbState.searchHits.isEmpty
              ? const Center(child: CircularProgressIndicator(strokeWidth: 2))
              : kbState.searchHits.isEmpty
              ? Center(
                  child: SingleChildScrollView(
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Text(
                          '暂无匹配笔记',
                          style: TextStyle(
                            fontSize: 13.5,
                            color: colors.textMuted,
                          ),
                        ),
                        if (kbState.isOnline &&
                            kbState.activeKb != null &&
                            _searchController.query.trim().isNotEmpty)
                          TextButton(
                            key: const ValueKey('kb-review-no-result'),
                            onPressed: () => KbReviewPage.open(
                              context,
                              kbState.activeKb!,
                              report: KbReviewCategory.noResult,
                            ),
                            child: const Text('记录没找到的资料'),
                          ),
                      ],
                    ),
                  ),
                )
              : ListView.separated(
                  padding: const EdgeInsets.only(bottom: 32),
                  itemCount:
                      kbState.searchHits.length +
                      (kbState.nextSearchCursor != null ? 1 : 0),
                  separatorBuilder: (_, _) => const PigcodeHairline(indent: 16),
                  itemBuilder: (context, index) {
                    if (index == kbState.searchHits.length) {
                      return Center(
                        child: TextButton(
                          key: const ValueKey('kb-search-more'),
                          onPressed: kbState.isSearching
                              ? null
                              : () => unawaited(
                                  notifier.searchNotes(loadMore: true),
                                ),
                          child: Text(
                            kbState.isSearching
                                ? '正在加载…'
                                : '加载更多（已显示 ${kbState.searchHits.length} / ${kbState.searchTotalCount}）',
                          ),
                        ),
                      );
                    }
                    final hit = kbState.searchHits[index];
                    final graph = hit.matchedFields.contains('graph');
                    final headings = hit.passage?.headings ?? const <String>[];
                    final why = [
                      if (graph)
                        '双链相关'
                      else if (hit.matchedTerms.isNotEmpty)
                        '${_matchLabel(hit)} · ${hit.matchedTerms.take(5).join("、")}',
                      if (hit.matchedFields.contains('properties')) '属性匹配',
                    ].join('    ');
                    return ListTile(
                      key: ValueKey<String>(
                        'kb-search-hit-${hit.note.relPath}',
                      ),
                      dense: true,
                      contentPadding: const EdgeInsets.symmetric(
                        horizontal: 16,
                        vertical: 4,
                      ),
                      title: Text(
                        kbFilenameStem(hit.note.relPath),
                        style: TextStyle(
                          fontSize: 14.5,
                          fontWeight: FontWeight.w500,
                          color: colors.textPrimary,
                        ),
                      ),
                      subtitle: Padding(
                        padding: const EdgeInsets.only(top: 3),
                        child: Text(
                          [
                            [hit.note.relPath, ...headings].join(' › '),
                            if (why.isNotEmpty) why,
                            if (hit.snippet?.trim().isNotEmpty == true)
                              hit.snippet!,
                          ].join('\n'),
                          maxLines: 5,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontSize: 12.5,
                            color: colors.textSecondary,
                          ),
                        ),
                      ),
                      onTap: () => unawaited(
                        _openPath(
                          hit.note.relPath,
                          hit: hit,
                          search:
                              hit.matchedFields.contains('body') ||
                                  !kbState.isOnline
                              ? kbState.searchQueryText
                              : null,
                        ),
                      ),
                    );
                  },
                ),
        ),
      ],
    );
  }
}

String _matchLabel(KbSearchHit hit) {
  final fields = hit.matchedFields;
  if (fields.contains('question')) return '命中';
  if (fields.contains('aliases')) return '别名';
  if (fields.contains('title')) return '标题';
  if (fields.contains('path')) return '路径';
  return fields.contains('body') ? '正文' : '标签';
}

class _ActionSheetItem extends StatelessWidget {
  const _ActionSheetItem({
    super.key,
    required this.icon,
    required this.label,
    required this.onTap,
    this.enabled = true,
    this.iconColor,
    this.labelColor,
  });

  final IconData icon;
  final String label;
  final VoidCallback onTap;
  final bool enabled;
  final Color? iconColor;
  final Color? labelColor;

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    return InkWell(
      onTap: enabled ? onTap : null,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 20, vertical: 14),
        child: Row(
          children: <Widget>[
            Icon(
              icon,
              size: 19,
              color: enabled
                  ? (iconColor ?? colors.textSecondary)
                  : colors.textMuted,
            ),
            const SizedBox(width: 14),
            Text(
              label,
              style: TextStyle(
                fontSize: 15,
                color: enabled
                    ? (labelColor ?? colors.textPrimary)
                    : colors.textMuted,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _FilterChip extends StatelessWidget {
  const _FilterChip({
    super.key,
    required this.label,
    required this.selected,
    required this.onTap,
  });

  final String label;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTap: onTap,
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
        decoration: BoxDecoration(
          color: selected ? colors.selected : colors.field,
          borderRadius: BorderRadius.circular(999),
          border: Border.all(
            color: selected ? colors.focusBorder : colors.hairline,
            width: selected ? 0.8 : 0.5,
          ),
        ),
        child: Text(
          label,
          style: TextStyle(
            fontSize: 12,
            fontWeight: selected ? FontWeight.w500 : FontWeight.w400,
            color: colors.textPrimary,
          ),
        ),
      ),
    );
  }
}

class _CreateFolderDialog extends StatefulWidget {
  const _CreateFolderDialog();

  @override
  State<_CreateFolderDialog> createState() => _CreateFolderDialogState();
}

class _CreateFolderDialogState extends State<_CreateFolderDialog> {
  final TextEditingController _folderCtrl = TextEditingController();

  @override
  void dispose() {
    _folderCtrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('新建目录'),
      content: SizedBox(
        width: 300,
        child: TextField(
          key: const ValueKey<String>('kb-create-folder-input'),
          controller: _folderCtrl,
          autofocus: true,
          decoration: const InputDecoration(
            labelText: '目录相对路径',
            hintText: '例如 engineering/adr',
          ),
        ),
      ),
      actions: <Widget>[
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('取消'),
        ),
        FilledButton(
          key: const ValueKey<String>('kb-create-folder-confirm'),
          onPressed: () {
            final p = _folderCtrl.text.trim();
            if (p.isNotEmpty) {
              Navigator.of(context).pop(p);
            }
          },
          child: const Text('创建'),
        ),
      ],
    );
  }
}

class _RenameNoteDialog extends StatefulWidget {
  const _RenameNoteDialog({required this.fromRelPath});

  final String fromRelPath;

  @override
  State<_RenameNoteDialog> createState() => _RenameNoteDialogState();
}

class _RenameNoteDialogState extends State<_RenameNoteDialog> {
  late final TextEditingController _ctrl;
  bool? _updateLinks;

  @override
  void initState() {
    super.initState();
    _ctrl = TextEditingController(text: widget.fromRelPath);
  }

  @override
  void dispose() {
    _ctrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('重命名笔记'),
      content: SizedBox(
        width: 300,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: <Widget>[
            TextField(
              key: const ValueKey<String>('kb-rename-input'),
              controller: _ctrl,
              autofocus: true,
              decoration: const InputDecoration(labelText: '新相对路径'),
            ),
            const SizedBox(height: 8),
            DropdownButtonFormField<int>(
              initialValue: 0,
              decoration: const InputDecoration(labelText: '更新双链'),
              items: const [
                DropdownMenuItem(value: 0, child: Text('跟随知识库设置')),
                DropdownMenuItem(value: 1, child: Text('本次更新')),
                DropdownMenuItem(value: 2, child: Text('本次不更新')),
              ],
              onChanged: (value) =>
                  _updateLinks = value == 0 ? null : value == 1,
            ),
          ],
        ),
      ),
      actions: <Widget>[
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('取消'),
        ),
        FilledButton(
          key: const ValueKey<String>('kb-rename-confirm'),
          onPressed: () {
            final next = _ctrl.text.trim();
            if (next.isNotEmpty && next != widget.fromRelPath) {
              Navigator.of(context).pop((to: next, updateLinks: _updateLinks));
            }
          },
          child: const Text('确认重命名'),
        ),
      ],
    );
  }
}

class _TagRows extends StatefulWidget {
  const _TagRows({super.key, required this.tags, required this.onSelect});
  final Map<String, int> tags;
  final ValueChanged<String> onSelect;
  @override
  State<_TagRows> createState() => _TagRowsState();
}

class _TagRowsState extends State<_TagRows> {
  late final _input = KbQueryController((_) => setState(_filter));
  late List<MapEntry<String, int>> _all;
  late List<MapEntry<String, int>> _results;

  void _filter() {
    final pattern = _input.query
        .replaceFirst(RegExp(r'^\s*#+'), '')
        .trim()
        .toLowerCase();
    if (pattern.isEmpty) {
      _results = _all;
      return;
    }
    final parts = pattern.split(RegExp(r'\s+'));
    _results = _all
        .where((e) {
          final tag = e.key.toLowerCase();
          return parts.every(tag.contains);
        })
        .toList(growable: false);
  }

  void _index() {
    _all = widget.tags.entries.toList()
      ..sort((a, b) {
        final diff = b.value.compareTo(a.value);
        return diff == 0 ? a.key.compareTo(b.key) : diff;
      });
    _filter();
  }

  @override
  void initState() {
    super.initState();
    _index();
  }

  @override
  void didUpdateWidget(_TagRows oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!identical(widget.tags, oldWidget.tags)) _index();
  }

  @override
  void dispose() {
    _input.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return SliverMainAxisGroup(
      slivers: [
        if (_all.length > 8 || _input.text.isNotEmpty)
          SliverToBoxAdapter(
            child: Padding(
              padding: const EdgeInsets.fromLTRB(36, 3, 16, 6),
              child: TextField(
                key: const ValueKey('kb-tag-query'),
                controller: _input,
                autocorrect: false,
                enableSuggestions: false,
                textInputAction: TextInputAction.search,
                onSubmitted: (_) {
                  if (_input.composing) return;
                  if (_results.length == 1) widget.onSelect(_results.first.key);
                },
                style: TextStyle(color: c.textPrimary, fontSize: 14),
                decoration: InputDecoration(
                  hintText: '筛选标签',
                  isDense: true,
                  filled: true,
                  fillColor: c.field,
                  contentPadding: const EdgeInsets.symmetric(
                    vertical: 10,
                    horizontal: 8,
                  ),
                  prefixIcon: Icon(
                    Icons.search_rounded,
                    size: 16,
                    color: c.textMuted,
                  ),
                  prefixIconConstraints: const BoxConstraints(minWidth: 34),
                  suffixIconConstraints: const BoxConstraints(maxHeight: 38),
                  suffixIcon: _input.text.isEmpty
                      ? null
                      : IconButton(
                          tooltip: '清除标签筛选',
                          onPressed: () {
                            _input.clear();
                          },
                          icon: Icon(
                            Icons.cancel_outlined,
                            size: 17,
                            color: c.textSecondary,
                          ),
                        ),
                  border: OutlineInputBorder(
                    borderRadius: BorderRadius.circular(9),
                    borderSide: BorderSide.none,
                  ),
                ),
              ),
            ),
          ),
        if (_results.isEmpty)
          SliverToBoxAdapter(
            child: Padding(
              padding: const EdgeInsets.fromLTRB(44, 6, 16, 12),
              child: Text(
                _input.text.isEmpty ? '暂无标签' : '没有匹配的标签',
                style: TextStyle(fontSize: 13, color: c.textMuted),
              ),
            ),
          )
        else
          SliverFixedExtentList.builder(
            itemExtent: 42,
            itemCount: _results.length,
            itemBuilder: (context, i) {
              final entry = _results[i];
              return InkWell(
                key: ValueKey('kb-tag-item-${entry.key}'),
                onTap: () => widget.onSelect(entry.key),
                child: Padding(
                  padding: const EdgeInsets.fromLTRB(44, 0, 16, 0),
                  child: Row(
                    children: [
                      Expanded(
                        child: Text(
                          '#${entry.key}',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(fontSize: 14, color: c.textPrimary),
                        ),
                      ),
                      Text(
                        '${entry.value}',
                        style: TextStyle(fontSize: 12, color: c.textMuted),
                      ),
                    ],
                  ),
                ),
              );
            },
          ),
      ],
    );
  }
}
