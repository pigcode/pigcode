import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../app/theme.dart';
import '../../state/kb.dart';
import 'kb_browser_pane.dart';
import 'kb_capture.dart';
import 'kb_editor_view.dart';
import 'kb_sheets.dart';
import 'kb_sync_center.dart';
import 'kb_template_sheet.dart';

/// Top-level quiet Mobile Knowledge Base browser workspace.
///
/// Compact phone layout uses a single `44pt` top bar (KB switcher on the left;
/// `🔍` inline search and `+` quick-add sheet on the right) above a single
/// borderless hairline tab bar (`文件` / `书签` / `标签` / `回收站`). Opening a
/// note pushes [KbNoteEditorPage] full-screen, hiding both this header and the
/// app bottom navigation bar.
class KbWorkspacePage extends ConsumerStatefulWidget {
  const KbWorkspacePage({
    super.key,
    this.onNavigateToHosts,
    this.onNavigateToThreads,
  });

  final VoidCallback? onNavigateToHosts;
  final VoidCallback? onNavigateToThreads;

  @override
  ConsumerState<KbWorkspacePage> createState() => _KbWorkspacePageState();
}

class _KbWorkspacePageState extends ConsumerState<KbWorkspacePage> {
  bool _searchActive = false;
  bool _editorRouteOpen = false;

  Future<void> _openEditorRouteIfCompact({
    bool autofocusInlineTitle = false,
  }) async {
    if (!mounted) {
      return;
    }
    final width = MediaQuery.sizeOf(context).width;
    if (width >= 760 || _editorRouteOpen) {
      return;
    }
    _editorRouteOpen = true;
    ScaffoldMessenger.maybeOf(context)?.hideCurrentSnackBar();
    try {
      await Navigator.of(context).push<void>(
        MaterialPageRoute<void>(
          builder: (_) => KbNoteEditorPage(
            autofocusInlineTitle: autofocusInlineTitle,
            onNavigateToHosts: widget.onNavigateToHosts,
            onNavigateToThreads: widget.onNavigateToThreads,
          ),
        ),
      );
    } finally {
      _editorRouteOpen = false;
    }
  }

  Future<void> _showKbSwitcherSheet(KbState kbState) async {
    final colors = PigcodeColors.of(context);
    final activeKbId = kbState.activeKbId;
    await showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      builder: (sheetCtx) => SafeArea(
        top: false,
        child: ConstrainedBox(
          constraints: BoxConstraints(
            maxHeight: MediaQuery.sizeOf(context).height * 0.65,
          ),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Padding(
                padding: const EdgeInsets.fromLTRB(20, 14, 12, 10),
                child: Row(
                  children: <Widget>[
                    Text(
                      '切换知识库',
                      style: TextStyle(
                        fontSize: 16,
                        fontWeight: FontWeight.w600,
                        color: colors.textPrimary,
                      ),
                    ),
                    const SizedBox(width: 8),
                    PigcodeStatusDot(
                      color: kbState.isOnline
                          ? colors.success
                          : colors.textMuted,
                      hollow: !kbState.isOnline,
                      size: 6,
                    ),
                    const SizedBox(width: 5),
                    Text(
                      kbState.isOnline ? '已连接主机' : '离线缓存',
                      style: TextStyle(
                        fontSize: 12,
                        color: colors.textSecondary,
                      ),
                    ),
                    const Spacer(),
                    IconButton(
                      onPressed: () => Navigator.of(sheetCtx).pop(),
                      icon: Icon(
                        Icons.close_rounded,
                        size: 20,
                        color: colors.textMuted,
                      ),
                    ),
                  ],
                ),
              ),
              const PigcodeHairline(),
              Flexible(
                child: ListView.separated(
                  shrinkWrap: true,
                  itemCount: kbState.kbs.length,
                  separatorBuilder: (_, _) => const PigcodeHairline(indent: 20),
                  itemBuilder: (_, index) {
                    final kb = kbState.kbs[index];
                    final isCurrent = kb.id == activeKbId;
                    return ListTile(
                      key: ValueKey<String>('kb-switch-item-${kb.id}'),
                      contentPadding: const EdgeInsets.symmetric(
                        horizontal: 20,
                        vertical: 4,
                      ),
                      title: Row(
                        children: <Widget>[
                          Flexible(
                            child: Text(
                              kb.name,
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(
                                fontSize: 15,
                                fontWeight: isCurrent
                                    ? FontWeight.w600
                                    : FontWeight.w400,
                                color: colors.textPrimary,
                              ),
                            ),
                          ),
                          const SizedBox(width: 8),
                          Container(
                            key: isCurrent
                                ? const ValueKey<String>('kb-policy-badge')
                                : ValueKey<String>('kb-policy-badge-${kb.id}'),
                            padding: const EdgeInsets.symmetric(
                              horizontal: 7,
                              vertical: 2,
                            ),
                            decoration: BoxDecoration(
                              color: colors.field,
                              borderRadius: BorderRadius.circular(999),
                              border: Border.all(
                                color: colors.hairline,
                                width: 0.5,
                              ),
                            ),
                            child: Text(
                              kbAgentPolicyLabel(kb.defaultAgentPolicy),
                              style: TextStyle(
                                fontSize: 11,
                                color: colors.textSecondary,
                              ),
                            ),
                          ),
                        ],
                      ),
                      subtitle: Text(
                        '${kb.noteCount} 篇笔记',
                        style: TextStyle(fontSize: 12, color: colors.textMuted),
                      ),
                      trailing: isCurrent
                          ? Icon(
                              Icons.check_rounded,
                              size: 18,
                              color: colors.textPrimary,
                            )
                          : null,
                      onTap: () {
                        Navigator.of(sheetCtx).pop();
                        setState(() => _searchActive = false);
                        unawaited(
                          ref.read(kbProvider.notifier).selectKb(kb.id),
                        );
                      },
                    );
                  },
                ),
              ),
              const SizedBox(height: 8),
            ],
          ),
        ),
      ),
    );
  }

  Future<void> _showQuickAddSheet(KbState kbState) async {
    final notifier = ref.read(kbProvider.notifier);
    final colors = PigcodeColors.of(context);
    await showModalBottomSheet<void>(
      context: context,
      builder: (sheetCtx) => SafeArea(
        top: false,
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              _QuickSheetRow(
                key: const ValueKey('kb-quick-capture-button'),
                icon: Icons.edit_outlined,
                label: '快速记录',
                enabled: kbState.activeKbId != null,
                onTap: () async {
                  Navigator.of(sheetCtx).pop();
                  await showKbCapture(context, ref);
                },
              ),
              const PigcodeHairline(indent: 52),
              _QuickSheetRow(
                key: const ValueKey<String>('kb-quick-new-note-button'),
                icon: Icons.edit_note_outlined,
                label: '新建笔记',
                enabled: kbState.isOnline && kbState.activeKbId != null,
                onTap: () async {
                  Navigator.of(sheetCtx).pop();
                  final tab = await notifier.createBlankNote();
                  if (tab != null && mounted) {
                    await _openEditorRouteIfCompact(autofocusInlineTitle: true);
                  }
                },
              ),
              const PigcodeHairline(indent: 52),
              _QuickSheetRow(
                key: const ValueKey<String>('kb-quick-template-button'),
                icon: Icons.description_outlined,
                label: '从模板新建',
                enabled: kbState.isOnline && kbState.activeKbId != null,
                onTap: () async {
                  Navigator.of(sheetCtx).pop();
                  final tab = await showKbTemplateCreateSheet(context, ref);
                  if (tab != null && mounted) {
                    await _openEditorRouteIfCompact();
                  }
                },
              ),
              const PigcodeHairline(indent: 52),
              _QuickSheetRow(
                key: const ValueKey<String>('kb-quick-daily-button'),
                icon: Icons.today_outlined,
                label: '今日日记',
                enabled: kbState.isOnline && kbState.activeKbId != null,
                onTap: () async {
                  Navigator.of(sheetCtx).pop();
                  final tab = await notifier.openDailyNote();
                  if (tab != null && mounted) {
                    await _openEditorRouteIfCompact();
                  }
                },
              ),
              const PigcodeHairline(indent: 52),
              _QuickSheetRow(
                key: const ValueKey<String>('kb-quick-new-folder-button'),
                icon: Icons.create_new_folder_outlined,
                label: '新建目录',
                enabled: kbState.isOnline && kbState.activeKbId != null,
                onTap: () async {
                  Navigator.of(sheetCtx).pop();
                  final tab = await showKbCreateFolderDialog(context, ref);
                  if (tab != null && mounted) {
                    await _openEditorRouteIfCompact(autofocusInlineTitle: true);
                  }
                },
              ),
              const PigcodeHairline(indent: 52),
              _QuickSheetRow(
                key: const ValueKey<String>('kb-refresh-button'),
                icon: Icons.refresh_rounded,
                label: '刷新知识库',
                iconColor: colors.textSecondary,
                onTap: () {
                  Navigator.of(sheetCtx).pop();
                  unawaited(notifier.refreshKbs());
                },
              ),
              const SizedBox(height: 8),
            ],
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final kbState = ref.watchKbPanels();
    final notifier = ref.read(kbProvider.notifier);

    ref.listen<KbState>(kbProvider, (prev, next) {
      if (!_editorRouteOpen &&
          next.statusMessage != null &&
          next.statusMessage != prev?.statusMessage) {
        final msg = next.statusMessage!;
        ScaffoldMessenger.of(context)
          ..hideCurrentSnackBar()
          ..showSnackBar(
            SnackBar(
              content: Text(msg),
              behavior: SnackBarBehavior.floating,
              duration: const Duration(seconds: 2),
              margin: const EdgeInsets.fromLTRB(16, 0, 16, 16),
            ),
          );
        Future<void>.microtask(notifier.clearStatusMessage);
      }
    });

    final activeKb = kbState.activeKb;

    return Scaffold(
      backgroundColor: colors.canvas,
      body: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          // Single quiet 44pt header row: KB switcher left; search + add right.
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
              padding: const EdgeInsets.fromLTRB(16, 0, 6, 0),
              child: Row(
                children: <Widget>[
                  Expanded(
                    child: kbState.kbs.isEmpty || activeKb == null
                        ? Text(
                            '知识库',
                            style: TextStyle(
                              fontSize: 16,
                              fontWeight: FontWeight.w600,
                              color: colors.textPrimary,
                            ),
                          )
                        : GestureDetector(
                            key: const ValueKey<String>('kb-switcher-button'),
                            behavior: HitTestBehavior.opaque,
                            onTap: () =>
                                unawaited(_showKbSwitcherSheet(kbState)),
                            child: Row(
                              mainAxisSize: MainAxisSize.min,
                              children: <Widget>[
                                Flexible(
                                  child: Text(
                                    activeKb.name,
                                    maxLines: 1,
                                    overflow: TextOverflow.ellipsis,
                                    style: TextStyle(
                                      fontSize: 16,
                                      fontWeight: FontWeight.w600,
                                      color: colors.textPrimary,
                                    ),
                                  ),
                                ),
                                const SizedBox(width: 4),
                                Icon(
                                  Icons.keyboard_arrow_down_rounded,
                                  size: 18,
                                  color: colors.textMuted,
                                ),
                              ],
                            ),
                          ),
                  ),
                  if (kbState.hostId != null &&
                      (kbState.kbs.isNotEmpty ||
                          kbState.pendingDraftCount > 0 ||
                          kbState.conflictCopyNotices.isNotEmpty))
                    IconButton(
                      key: const ValueKey('kb-sync-center'),
                      tooltip: '同步与离线',
                      visualDensity: VisualDensity.compact,
                      constraints: const BoxConstraints(
                        minWidth: 38,
                        minHeight: 38,
                      ),
                      padding: EdgeInsets.zero,
                      onPressed: () =>
                          KbSyncCenter.open(context, kbState.hostId!),
                      icon: Icon(
                        kbState.isOnline
                            ? Icons.cloud_done_outlined
                            : Icons.cloud_off_outlined,
                        size: 19,
                        color:
                            kbState.pendingDraftCount > 0 ||
                                kbState.conflictCopyNotices.isNotEmpty
                            ? colors.warning
                            : colors.textPrimary,
                      ),
                    ),
                  if (kbState.kbs.isNotEmpty) ...<Widget>[
                    IconButton(
                      key: const ValueKey<String>('kb-browser-search-button'),
                      tooltip: '搜索笔记',
                      visualDensity: VisualDensity.compact,
                      constraints: const BoxConstraints(
                        minWidth: 38,
                        minHeight: 38,
                      ),
                      padding: EdgeInsets.zero,
                      onPressed: () {
                        final next = !_searchActive;
                        setState(() => _searchActive = next);
                        if (next) {
                          unawaited(notifier.searchNotes());
                        } else {
                          notifier.clearSearch();
                        }
                      },
                      icon: Icon(
                        _searchActive
                            ? Icons.search_off_rounded
                            : Icons.search_rounded,
                        size: 20,
                        color: colors.textPrimary,
                      ),
                    ),
                    IconButton(
                      key: const ValueKey<String>('kb-browser-add-button'),
                      tooltip: '新建或刷新',
                      visualDensity: VisualDensity.compact,
                      constraints: const BoxConstraints(
                        minWidth: 38,
                        minHeight: 38,
                      ),
                      padding: EdgeInsets.zero,
                      onPressed: () => unawaited(_showQuickAddSheet(kbState)),
                      icon: Icon(
                        Icons.add_rounded,
                        size: 22,
                        color: colors.textPrimary,
                      ),
                    ),
                  ],
                ],
              ),
            ),
          ),
          _DraftRecoveryNotice(cache: notifier.offlineCache),
          // The empty state already provides a single way to pair a host.
          if (kbState.kbs.isNotEmpty || kbState.pendingDrafts.isNotEmpty)
            KbSyncStatusStrip(
              kbState: kbState,
              onNavigateToHosts: widget.onNavigateToHosts,
              onDetails: kbState.hostId == null
                  ? null
                  : () => KbSyncCenter.open(context, kbState.hostId!),
              onRetrySync: () => unawaited(notifier.flushPendingDrafts()),
            ),
          // Conflict-copy banners (only shown when an offline draft hit conflict).
          KbConflictCopyBanners(
            notices: kbState.conflictCopyNotices,
            onOpenCopy: (notice) async {
              final tab = await notifier.openNote(
                notice.conflictCopyRelPath,
                kbId: notice.kbId,
              );
              if (tab != null && mounted) {
                await _openEditorRouteIfCompact();
              }
            },
            onDismiss: notifier.dismissConflictCopyNotice,
          ),
          if (kbState.errorMessage != null)
            Container(
              key: const ValueKey<String>('kb-error-banner'),
              color: colors.dangerTint,
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 6),
              child: Text(
                kbState.errorMessage!,
                style: TextStyle(fontSize: 12, color: colors.danger),
              ),
            ),
          Expanded(
            child: kbState.isLoadingKbs && kbState.kbs.isEmpty
                ? const Center(child: CircularProgressIndicator(strokeWidth: 2))
                : kbState.kbs.isEmpty
                ? _EmptyKbView(
                    isOnline: kbState.isOnline,
                    onRefresh: () => unawaited(notifier.refreshKbs()),
                    onNavigateToHosts: widget.onNavigateToHosts,
                  )
                : LayoutBuilder(
                    builder: (context, constraints) {
                      final isWide = constraints.maxWidth >= 760;
                      if (isWide) {
                        return Row(
                          children: <Widget>[
                            SizedBox(
                              width: 296,
                              child: KbBrowserPane(
                                searchActive: _searchActive,
                                onSearchActiveChanged: (v) =>
                                    setState(() => _searchActive = v),
                                onNavigateToHosts: widget.onNavigateToHosts,
                                onNavigateToThreads: widget.onNavigateToThreads,
                                onNoteOpened:
                                    (_, {autofocusInlineTitle = false}) {},
                              ),
                            ),
                            Container(width: 0.5, color: colors.hairline),
                            Expanded(
                              child: KbEditorView(
                                onNavigateToHosts: widget.onNavigateToHosts,
                                onNavigateToThreads: widget.onNavigateToThreads,
                              ),
                            ),
                          ],
                        );
                      }
                      return KbBrowserPane(
                        searchActive: _searchActive,
                        onSearchActiveChanged: (v) =>
                            setState(() => _searchActive = v),
                        onNavigateToHosts: widget.onNavigateToHosts,
                        onNavigateToThreads: widget.onNavigateToThreads,
                        onNoteOpened: (_, {autofocusInlineTitle = false}) =>
                            unawaited(
                              _openEditorRouteIfCompact(
                                autofocusInlineTitle: autofocusInlineTitle,
                              ),
                            ),
                      );
                    },
                  ),
          ),
        ],
      ),
    );
  }
}

class _QuickSheetRow extends StatelessWidget {
  const _QuickSheetRow({
    super.key,
    required this.icon,
    required this.label,
    required this.onTap,
    this.enabled = true,
    this.iconColor,
  });

  final IconData icon;
  final String label;
  final VoidCallback onTap;
  final bool enabled;
  final Color? iconColor;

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
              size: 20,
              color: enabled
                  ? (iconColor ?? colors.textSecondary)
                  : colors.textMuted,
            ),
            const SizedBox(width: 14),
            Text(
              label,
              style: TextStyle(
                fontSize: 15,
                color: enabled ? colors.textPrimary : colors.textMuted,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _EmptyKbView extends StatelessWidget {
  const _EmptyKbView({
    required this.isOnline,
    required this.onRefresh,
    this.onNavigateToHosts,
  });

  final bool isOnline;
  final VoidCallback onRefresh;
  final VoidCallback? onNavigateToHosts;

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    return Center(
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 28),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: <Widget>[
            Icon(
              Icons.library_books_outlined,
              size: 36,
              color: colors.textMuted,
            ),
            const SizedBox(height: 12),
            Text(
              isOnline ? '当前主机尚未注册知识库' : '尚未连接到主机',
              style: TextStyle(
                fontSize: 15,
                fontWeight: FontWeight.w600,
                color: colors.textPrimary,
              ),
            ),
            const SizedBox(height: 6),
            Text(
              isOnline
                  ? '先在这台主机的桌面端打开「知识库」，选择「试用发布手册」或「挂载项目 docs」。也可以新建或挂载已有目录。完成后点下方重新加载。'
                  : '请先在「主机」页面配对并连接主机，已打开过的笔记将自动缓存以便离线阅读。',
              textAlign: TextAlign.center,
              style: TextStyle(
                fontSize: 13,
                height: 1.5,
                color: colors.textSecondary,
              ),
            ),
            const SizedBox(height: 16),
            if (!isOnline && onNavigateToHosts != null)
              FilledButton(
                onPressed: onNavigateToHosts,
                child: const Text('前往配对主机'),
              )
            else
              OutlinedButton(onPressed: onRefresh, child: const Text('重新加载')),
          ],
        ),
      ),
    );
  }
}

/// Legacy queues didn't identify a host. Let the owner recover the text
/// locally instead of guessing which of several machines should receive it.
class _DraftRecoveryNotice extends StatelessWidget {
  const _DraftRecoveryNotice({required this.cache});
  final KbOfflineCache cache;

  @override
  Widget build(BuildContext context) {
    final unassigned = cache.forHost(null).pendingDrafts.values.toList();
    final damaged = cache.draftReadFailed || cache.hasDamagedRecords;
    if (unassigned.isEmpty && !damaged) return const SizedBox.shrink();
    final c = PigcodeColors.of(context);
    return ColoredBox(
      color: c.field,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 6),
        child: Row(
          children: [
            Icon(Icons.info_outline, size: 15, color: c.warning),
            const SizedBox(width: 8),
            Expanded(
              child: Text(
                [
                  if (cache.draftReadFailed) '离线草稿暂时无法读取，已暂停写入以保护原文件。',
                  if (cache.hasDamagedRecords) '部分草稿无法解析，原始记录已保留。',
                  if (unassigned.isNotEmpty)
                    '有 ${unassigned.length} 份旧版草稿未标记主机，仅保留在本机。',
                ].join(' '),
                style: TextStyle(fontSize: 12, color: c.textSecondary),
              ),
            ),
            if (unassigned.isNotEmpty)
              TextButton(
                key: const ValueKey('kb-local-drafts'),
                child: const Text('查看'),
                onPressed: () => showModalBottomSheet<void>(
                  context: context,
                  showDragHandle: true,
                  useSafeArea: true,
                  builder: (context) => ListView(
                    padding: const EdgeInsets.fromLTRB(20, 0, 20, 24),
                    children: [
                      Text(
                        '本机草稿',
                        style: Theme.of(context).textTheme.titleMedium,
                      ),
                      const SizedBox(height: 6),
                      const Text('长按复制正文，确认目标主机和笔记后再粘贴。'),
                      for (final d in unassigned) ...[
                        const Divider(height: 24),
                        Text(
                          d.relPath,
                          style: Theme.of(context).textTheme.titleSmall,
                        ),
                        const SizedBox(height: 6),
                        SelectableText(d.rawContent ?? d.body ?? ''),
                        for (final e
                            in d.properties?.entries ??
                                const <MapEntry<String, Object?>>[])
                          SelectableText([e.key, e.value ?? ''].join(' · ')),
                      ],
                    ],
                  ),
                ),
              ),
          ],
        ),
      ),
    );
  }
}
