import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/agent_accent_badge.dart';
import '../../core/formatters.dart';
import '../../state/providers.dart';
import '../pairing/host_detail_page.dart';
import '../terminal/terminal_page.dart';
import '../thread/thread_page.dart';
import 'new_thread_sheet.dart';

/// Mobile Projects & Threads screen following Pigcode's Graphite Monochrome +
/// 0.5px Hairline design language (strictly hiding host filesystem `rootPath`).
class SidebarPage extends ConsumerWidget {
  const SidebarPage({super.key, this.onNavigateToHosts, this.isBotThread});

  final VoidCallback? onNavigateToHosts;
  final bool Function(ThreadId threadId)? isBotThread;

  Future<void> _openThread(BuildContext context, ThreadSummary thread) async {
    await Navigator.of(context).push<void>(
      MaterialPageRoute<void>(
        builder: (_) => ThreadPage(threadId: thread.id, initialSummary: thread),
      ),
    );
  }

  Future<void> _openNewThreadSheet(BuildContext context, WidgetRef ref) async {
    final sidebar = ref.read(sidebarProvider);
    final created = await showModalBottomSheet<ThreadCreateResult>(
      context: context,
      isScrollControlled: true,
      useSafeArea: true,
      builder: (_) =>
          NewThreadSheet(initialProjectId: sidebar.selectedProjectId),
    );
    if (created != null && context.mounted) {
      await _openThread(context, created.thread);
    }
  }

  Future<void> _openHostSwitcherOrDetail(
    BuildContext context,
    WidgetRef ref,
    HostProfile activeHost,
    HostProfilesState profiles,
    HostConnectionState connection,
  ) async {
    if (profiles.hosts.length <= 1) {
      await Navigator.of(context).push<void>(
        MaterialPageRoute<void>(
          builder: (_) => HostDetailPage(hostId: activeHost.hostId),
        ),
      );
      return;
    }

    await showModalBottomSheet<void>(
      context: context,
      useSafeArea: true,
      builder: (sheetContext) => _HostSwitcherSheet(
        hosts: profiles.hosts,
        activeHostId: activeHost.hostId,
        connection: connection,
        onSelectHost: (host) {
          Navigator.of(sheetContext).pop();
          if (host.revoked) {
            unawaited(
              Navigator.of(context).push<void>(
                MaterialPageRoute<void>(
                  builder: (_) => HostDetailPage(hostId: host.hostId),
                ),
              ),
            );
            return;
          }
          if (host.hostId != activeHost.hostId) {
            unawaited(
              ref.read(connectionProvider.notifier).connectToHost(host.hostId),
            );
          }
        },
        onOpenDetail: () {
          Navigator.of(sheetContext).pop();
          unawaited(
            Navigator.of(context).push<void>(
              MaterialPageRoute<void>(
                builder: (_) => HostDetailPage(hostId: activeHost.hostId),
              ),
            ),
          );
        },
        onManageHosts: onNavigateToHosts == null
            ? null
            : () {
                Navigator.of(sheetContext).pop();
                onNavigateToHosts?.call();
              },
      ),
    );
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final profiles = ref.watch(hostProfilesProvider);
    final connection = ref.watch(connectionProvider);
    final sidebar = ref.watch(sidebarProvider);
    final approval = ref.watch(approvalProvider);
    final c = PigcodeColors.of(context);

    final activeHostId = connection.activeHostId ?? profiles.selectedHostId;
    final activeHost = activeHostId != null
        ? profiles.findById(activeHostId)
        : null;
    final canCreateThread =
        connection.isReady && sidebar.activeProjects.isNotEmpty;

    return Scaffold(
      backgroundColor: c.canvas,
      appBar: AppBar(
        backgroundColor: c.canvas,
        surfaceTintColor: Colors.transparent,
        elevation: 0,
        scrolledUnderElevation: 0,
        titleSpacing: 16,
        title: activeHost != null
            ? _ActiveHostPill(
                hostName: activeHost.hostName,
                badge: connection.badge,
                showChevron: profiles.hosts.length > 1,
                onTap: () => _openHostSwitcherOrDetail(
                  context,
                  ref,
                  activeHost,
                  profiles,
                  connection,
                ),
              )
            : Text(
                '会话',
                style: TextStyle(
                  fontSize: 17,
                  fontWeight: FontWeight.w600,
                  color: c.textPrimary,
                ),
              ),
        actions: <Widget>[
          if (connection.isReady)
            IconButton(
              tooltip: '刷新列表',
              visualDensity: VisualDensity.compact,
              onPressed: sidebar.isLoading
                  ? null
                  : () {
                      unawaited(ref.read(sidebarProvider.notifier).refresh());
                    },
              icon: Icon(
                Icons.refresh_rounded,
                size: 20,
                color: sidebar.isLoading ? c.textMuted : c.textSecondary,
              ),
            )
          else if (activeHost != null && !activeHost.revoked)
            IconButton(
              tooltip: '重新连接',
              visualDensity: VisualDensity.compact,
              onPressed: () {
                unawaited(ref.read(connectionProvider.notifier).reconnectNow());
              },
              icon: Icon(Icons.sync_rounded, size: 20, color: c.textSecondary),
            ),
          if (canCreateThread) ...<Widget>[
            IconButton(
              key: const ValueKey<String>('sidebar-terminal-button'),
              tooltip: '远程终端',
              visualDensity: VisualDensity.compact,
              onPressed: () {
                final targetProjectId =
                    sidebar.selectedProjectId ??
                    sidebar.activeProjects.first.id;
                unawaited(
                  Navigator.of(context).push<void>(
                    MaterialPageRoute<void>(
                      builder: (_) =>
                          TerminalPage(initialProjectId: targetProjectId),
                    ),
                  ),
                );
              },
              icon: Icon(
                Icons.terminal_rounded,
                size: 19,
                color: c.textSecondary,
              ),
            ),
            IconButton(
              key: const ValueKey<String>('sidebar-new-thread-fab'),
              tooltip: '新建会话',
              visualDensity: VisualDensity.compact,
              onPressed: () => _openNewThreadSheet(context, ref),
              icon: Icon(Icons.edit_square, size: 19, color: c.textPrimary),
            ),
          ],
          const SizedBox(width: 6),
        ],
      ),
      body: activeHost == null
          ? _NoHostSelectedView(onGoHosts: onNavigateToHosts)
          : _buildContent(
              context,
              ref,
              activeHost: activeHost,
              connection: connection,
              sidebar: sidebar,
              approval: approval,
            ),
    );
  }

  Widget _buildContent(
    BuildContext context,
    WidgetRef ref, {
    required HostProfile activeHost,
    required HostConnectionState connection,
    required SidebarState sidebar,
    required ApprovalState approval,
  }) {
    final c = PigcodeColors.of(context);

    if (activeHost.revoked ||
        connection.linkStatus == SecureLinkStatus.revoked) {
      return Center(
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 28),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: <Widget>[
              Container(
                width: 44,
                height: 44,
                decoration: BoxDecoration(
                  color: c.dangerTint,
                  shape: BoxShape.circle,
                  border: Border.all(color: c.dangerBorder, width: 0.5),
                ),
                child: Icon(Icons.gpp_bad_outlined, size: 22, color: c.danger),
              ),
              const SizedBox(height: 14),
              Text(
                '此设备访问权限已被主机撤销',
                textAlign: TextAlign.center,
                style: TextStyle(
                  fontSize: 15,
                  fontWeight: FontWeight.w500,
                  color: c.textPrimary,
                ),
              ),
              const SizedBox(height: 6),
              Text(
                '请前往「主机」页面清理记录或重新扫码配对。',
                textAlign: TextAlign.center,
                style: TextStyle(
                  fontSize: 13,
                  height: 1.45,
                  color: c.textSecondary,
                ),
              ),
              const SizedBox(height: 18),
              FilledButton(
                onPressed: onNavigateToHosts,
                child: const Text('前往主机管理'),
              ),
            ],
          ),
        ),
      );
    }

    if (!connection.isReady &&
        sidebar.projects.isEmpty &&
        sidebar.threads.isEmpty) {
      final isConnecting = connection.linkStatus == SecureLinkStatus.connecting;
      return Center(
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 28),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: <Widget>[
              if (isConnecting)
                SizedBox(
                  width: 24,
                  height: 24,
                  child: CircularProgressIndicator(
                    strokeWidth: 2,
                    color: c.textPrimary,
                  ),
                )
              else
                Icon(Icons.cloud_off_outlined, size: 36, color: c.textMuted),
              const SizedBox(height: 14),
              Text(
                isConnecting
                    ? '正在连接到主机「${activeHost.hostName}」…'
                    : '主机「${activeHost.hostName}」当前离线',
                textAlign: TextAlign.center,
                style: TextStyle(
                  fontSize: 15,
                  fontWeight: FontWeight.w500,
                  color: c.textPrimary,
                ),
              ),
              if (connection.errorMessage != null) ...<Widget>[
                const SizedBox(height: 6),
                Text(
                  connection.errorMessage!,
                  textAlign: TextAlign.center,
                  style: TextStyle(
                    fontSize: 13,
                    height: 1.45,
                    color: c.textSecondary,
                  ),
                ),
              ],
              if (!isConnecting) ...<Widget>[
                const SizedBox(height: 18),
                OutlinedButton.icon(
                  onPressed: () {
                    unawaited(
                      ref.read(connectionProvider.notifier).reconnectNow(),
                    );
                  },
                  icon: const Icon(Icons.refresh_rounded, size: 16),
                  label: const Text('立即重连'),
                ),
              ],
            ],
          ),
        ),
      );
    }

    final filterBotThread = isBotThread;
    final groups = filterBotThread == null
        ? sidebar.groupedThreads
        : sidebar.groupedThreadsExcluding(filterBotThread);
    final now = ref.read(clockProvider)();
    final nonBotPendingApprovals = filterBotThread == null
        ? approval.allPending
        : approval.allPending
              .where((request) => !filterBotThread(request.threadId))
              .toList(growable: false);

    return RefreshIndicator(
      color: c.primaryBg,
      backgroundColor: c.elevated,
      onRefresh: () => ref.read(sidebarProvider.notifier).refresh(),
      child: ListView(
        padding: const EdgeInsets.only(bottom: 28),
        children: <Widget>[
          if (!connection.isReady) ...<Widget>[
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
              decoration: BoxDecoration(
                color: c.field,
                border: Border(
                  bottom: BorderSide(color: c.hairline, width: 0.5),
                ),
              ),
              child: Row(
                children: <Widget>[
                  PigcodeStatusDot(color: c.textMuted, hollow: true, size: 6),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      '主机离线 · 仅可读缓存',
                      style: TextStyle(fontSize: 12, color: c.textSecondary),
                    ),
                  ),
                  GestureDetector(
                    onTap: () {
                      unawaited(
                        ref.read(connectionProvider.notifier).reconnectNow(),
                      );
                    },
                    child: Text(
                      '立即重试',
                      style: TextStyle(
                        fontSize: 12,
                        fontWeight: FontWeight.w500,
                        color: c.textPrimary,
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ],
          if (nonBotPendingApprovals.isNotEmpty)
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 12, 16, 0),
              child: _GlobalPendingBanner(
                pendingRequests: nonBotPendingApprovals,
                onOpenRequest: (request) {
                  final summary = sidebar.findThread(request.threadId);
                  unawaited(
                    Navigator.of(context).push<void>(
                      MaterialPageRoute<void>(
                        builder: (_) => ThreadPage(
                          threadId: request.threadId,
                          initialSummary: summary,
                        ),
                      ),
                    ),
                  );
                },
              ),
            ),
          if (sidebar.errorMessage != null)
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 12, 16, 0),
              child: Container(
                padding: const EdgeInsets.symmetric(
                  horizontal: 12,
                  vertical: 9,
                ),
                decoration: BoxDecoration(
                  color: c.dangerTint,
                  borderRadius: BorderRadius.circular(10),
                  border: Border.all(color: c.dangerBorder, width: 0.5),
                ),
                child: Text(
                  sidebar.errorMessage!,
                  style: TextStyle(fontSize: 12.5, color: c.danger),
                ),
              ),
            ),
          _buildFilterStrip(context, ref, sidebar),
          if (sidebar.isLoading && groups.isEmpty)
            Padding(
              padding: const EdgeInsets.symmetric(vertical: 56),
              child: Center(
                child: SizedBox(
                  width: 22,
                  height: 22,
                  child: CircularProgressIndicator(
                    strokeWidth: 2,
                    color: c.textPrimary,
                  ),
                ),
              ),
            )
          else if (groups.isEmpty)
            Padding(
              padding: const EdgeInsets.symmetric(vertical: 56, horizontal: 24),
              child: Center(
                child: Text(
                  '当前主机暂无项目或符合筛选条件的会话',
                  textAlign: TextAlign.center,
                  style: TextStyle(fontSize: 13.5, color: c.textMuted),
                ),
              ),
            )
          else
            for (final group in groups)
              _ProjectSection(
                group: group,
                sidebar: sidebar,
                approval: approval,
                now: now,
                onOpenThread: (thread) => _openThread(context, thread),
                onTogglePin: (thread) {
                  unawaited(
                    ref.read(sidebarProvider.notifier).togglePin(thread),
                  );
                },
                onToggleArchive: (thread) {
                  unawaited(
                    ref.read(sidebarProvider.notifier).toggleArchive(thread),
                  );
                },
              ),
        ],
      ),
    );
  }

  Widget _buildFilterStrip(
    BuildContext context,
    WidgetRef ref,
    SidebarState sidebar,
  ) {
    final notifier = ref.read(sidebarProvider.notifier);
    return SingleChildScrollView(
      scrollDirection: Axis.horizontal,
      padding: const EdgeInsets.fromLTRB(16, 12, 16, 2),
      child: Row(
        children: <Widget>[
          _QuietFilterPill(
            key: const ValueKey<String>('sidebar-filter-pinned'),
            label: '仅看置顶',
            selected: sidebar.pinnedOnly,
            onTap: () => notifier.setPinnedOnly(!sidebar.pinnedOnly),
          ),
          const SizedBox(width: 6),
          _QuietFilterPill(
            key: const ValueKey<String>('sidebar-filter-archived'),
            label: '显示已归档',
            selected: sidebar.showArchived,
            onTap: () {
              unawaited(notifier.setShowArchived(!sidebar.showArchived));
            },
          ),
          if (sidebar.activeProjects.length > 1) ...<Widget>[
            const SizedBox(width: 10),
            Container(
              width: 0.5,
              height: 16,
              color: PigcodeColors.of(context).hairline,
            ),
            const SizedBox(width: 10),
            _QuietFilterPill(
              label: '全部项目',
              selected: sidebar.selectedProjectId == null,
              onTap: () => notifier.selectProjectFilter(null),
            ),
            for (final project in sidebar.activeProjects) ...<Widget>[
              const SizedBox(width: 6),
              _QuietFilterPill(
                label: project.name,
                selected: sidebar.selectedProjectId == project.id,
                onTap: () => notifier.selectProjectFilter(project.id),
              ),
            ],
          ],
        ],
      ),
    );
  }
}

class _ActiveHostPill extends StatelessWidget {
  const _ActiveHostPill({
    required this.hostName,
    required this.badge,
    required this.showChevron,
    required this.onTap,
  });

  final String hostName;
  final ConnectionBadge badge;
  final bool showChevron;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final dotColor = c.connectionDotColor(badge);
    final hollow = c.connectionDotHollow(badge);

    return Material(
      color: Colors.transparent,
      child: InkWell(
        onTap: onTap,
        borderRadius: BorderRadius.circular(999),
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
          decoration: BoxDecoration(
            color: c.field,
            borderRadius: BorderRadius.circular(999),
            border: Border.all(color: c.hairline, width: 0.5),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: <Widget>[
              PigcodeStatusDot(color: dotColor, hollow: hollow, size: 6),
              const SizedBox(width: 7),
              Flexible(
                child: Text(
                  hostName,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: 13.5,
                    fontWeight: FontWeight.w500,
                    color: c.textPrimary,
                  ),
                ),
              ),
              const SizedBox(width: 5),
              Text('·', style: TextStyle(fontSize: 12, color: c.textMuted)),
              const SizedBox(width: 5),
              Text(
                badge.label,
                style: TextStyle(
                  fontSize: 11.5,
                  fontWeight: FontWeight.w400,
                  color: c.textSecondary,
                ),
              ),
              if (showChevron) ...<Widget>[
                const SizedBox(width: 2),
                Icon(
                  Icons.keyboard_arrow_down_rounded,
                  size: 15,
                  color: c.textMuted,
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _QuietFilterPill extends StatelessWidget {
  const _QuietFilterPill({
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
    final c = PigcodeColors.of(context);
    return Material(
      color: Colors.transparent,
      child: InkWell(
        onTap: onTap,
        borderRadius: BorderRadius.circular(999),
        child: Container(
          height: 28,
          padding: const EdgeInsets.symmetric(horizontal: 11),
          alignment: Alignment.center,
          decoration: BoxDecoration(
            color: selected ? c.selected : Colors.transparent,
            borderRadius: BorderRadius.circular(999),
            border: Border.all(
              color: selected ? c.controlBorder : c.hairline,
              width: 0.5,
            ),
          ),
          child: Text(
            label,
            style: TextStyle(
              fontSize: 12,
              fontWeight: selected ? FontWeight.w500 : FontWeight.w400,
              color: selected ? c.textPrimary : c.textSecondary,
            ),
          ),
        ),
      ),
    );
  }
}

class _ProjectSection extends StatelessWidget {
  const _ProjectSection({
    required this.group,
    required this.sidebar,
    required this.approval,
    required this.now,
    required this.onOpenThread,
    required this.onTogglePin,
    required this.onToggleArchive,
  });

  final ProjectThreadGroup group;
  final SidebarState sidebar;
  final ApprovalState approval;
  final DateTime now;
  final void Function(ThreadSummary thread) onOpenThread;
  final void Function(ThreadSummary thread) onTogglePin;
  final void Function(ThreadSummary thread) onToggleArchive;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        // Strictly render project name only — Mobile never displays host rootPath.
        PigcodeSectionHeader(
          title: group.project.name,
          leading: Icon(Icons.folder_outlined, size: 15, color: c.textMuted),
          trailing: Text(
            '${group.threads.length}',
            style: TextStyle(fontSize: 11.5, color: c.textMuted),
          ),
        ),
        if (group.threads.isEmpty)
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 14),
            child: Text(
              '还没有会话',
              style: TextStyle(fontSize: 13, color: c.textMuted),
            ),
          )
        else
          for (var i = 0; i < group.threads.length; i++) ...<Widget>[
            if (i > 0) const PigcodeHairline(indent: 34, endIndent: 16),
            _ThreadRow(
              thread: group.threads[i],
              instance: sidebar.findAgentInstance(
                group.threads[i].defaultInstanceId,
              ),
              showInstanceBadge:
                  sidebar.hasMultipleAgentInstances ||
                  parseHexAccentColor(
                        sidebar
                            .findAgentInstance(
                              group.threads[i].defaultInstanceId,
                            )
                            ?.accentColor,
                      ) !=
                      null,
              pendingCount: approval
                  .pendingForThread(group.threads[i].id)
                  .length,
              now: now,
              onTap: () => onOpenThread(group.threads[i]),
              onTogglePin: () => onTogglePin(group.threads[i]),
              onToggleArchive: () => onToggleArchive(group.threads[i]),
            ),
          ],
      ],
    );
  }
}

class _ThreadRow extends StatelessWidget {
  const _ThreadRow({
    required this.thread,
    required this.instance,
    required this.showInstanceBadge,
    required this.pendingCount,
    required this.now,
    required this.onTap,
    required this.onTogglePin,
    required this.onToggleArchive,
  });

  final ThreadSummary thread;
  final AgentInstanceOption? instance;
  final bool showInstanceBadge;
  final int pendingCount;
  final DateTime now;
  final VoidCallback onTap;
  final VoidCallback onTogglePin;
  final VoidCallback onToggleArchive;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final scheme = Theme.of(context).colorScheme;
    final unreadCount = threadUnreadCount(thread);
    final hasPending = pendingCount > 0 || thread.pendingKind != null;
    final dotColor = hasPending
        ? c.warning
        : threadStatusColor(thread.status, scheme);
    final dotHollow = !hasPending && threadStatusDotHollow(thread.status);
    final timeLabel = formatRelativeTimestamp(thread.updatedAt, now: now);
    final agentLabel = resolveInstanceDisplayLabel(
      instance: instance,
      fallbackAgentId: thread.defaultAgentId,
    );

    final secondaryParts = <String>[
      if (thread.status != ThreadStatus.idle) threadStatusLabel(thread.status),
      if (agentLabel.isNotEmpty) agentLabel,
      if (thread.archived) '已归档',
    ];
    if (secondaryParts.isEmpty) {
      secondaryParts.add(threadStatusLabel(thread.status));
    }

    final statusHighlightColor = thread.status == ThreadStatus.failed
        ? c.danger
        : c.textMuted;

    return Dismissible(
      key: ValueKey<String>('thread-swipe-${thread.id}'),
      confirmDismiss: (direction) async {
        if (direction == DismissDirection.startToEnd) {
          onTogglePin();
        } else {
          onToggleArchive();
        }
        return false;
      },
      background: Container(
        color: c.field,
        alignment: Alignment.centerLeft,
        padding: const EdgeInsets.only(left: 20),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: <Widget>[
            Icon(
              thread.pinned ? Icons.push_pin_outlined : Icons.push_pin,
              size: 16,
              color: c.textSecondary,
            ),
            const SizedBox(width: 6),
            Text(
              thread.pinned ? '取消置顶' : '置顶',
              style: TextStyle(
                fontSize: 12.5,
                fontWeight: FontWeight.w500,
                color: c.textSecondary,
              ),
            ),
          ],
        ),
      ),
      secondaryBackground: Container(
        color: c.field,
        alignment: Alignment.centerRight,
        padding: const EdgeInsets.only(right: 20),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: <Widget>[
            Text(
              thread.archived ? '取消归档' : '归档',
              style: TextStyle(
                fontSize: 12.5,
                fontWeight: FontWeight.w500,
                color: c.textSecondary,
              ),
            ),
            const SizedBox(width: 6),
            Icon(
              thread.archived
                  ? Icons.unarchive_outlined
                  : Icons.archive_outlined,
              size: 16,
              color: c.textSecondary,
            ),
          ],
        ),
      ),
      child: InkWell(
        key: ValueKey<String>('thread-item-${thread.id}'),
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(16, 12, 6, 12),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Padding(
                padding: const EdgeInsets.only(top: 7),
                child: PigcodeStatusDot(
                  color: dotColor,
                  hollow: dotHollow,
                  size: 6,
                ),
              ),
              const SizedBox(width: 12),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Row(
                      crossAxisAlignment: CrossAxisAlignment.baseline,
                      textBaseline: TextBaseline.alphabetic,
                      children: <Widget>[
                        if (thread.pinned) ...<Widget>[
                          Padding(
                            padding: const EdgeInsets.only(right: 4),
                            child: Icon(
                              Icons.push_pin,
                              size: 12,
                              color: c.textMuted,
                            ),
                          ),
                        ],
                        Expanded(
                          child: Text(
                            thread.title,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              fontSize: 14.5,
                              height: 1.35,
                              fontWeight: unreadCount > 0
                                  ? FontWeight.w600
                                  : FontWeight.w400,
                              color: thread.archived
                                  ? c.textSecondary
                                  : c.textPrimary,
                            ),
                          ),
                        ),
                        if (timeLabel.isNotEmpty) ...<Widget>[
                          const SizedBox(width: 8),
                          Text(
                            timeLabel,
                            style: TextStyle(
                              fontSize: 11.5,
                              color: c.textMuted,
                            ),
                          ),
                        ],
                      ],
                    ),
                    const SizedBox(height: 3),
                    Row(
                      children: <Widget>[
                        if (showInstanceBadge && instance != null) ...<Widget>[
                          AgentAccentBadge.fromInstance(
                            instance!,
                            key: ValueKey<String>(
                              'thread-instance-badge-${thread.id}',
                            ),
                            size: 16,
                            dotSize: 5.5,
                            ringColor: c.canvas,
                          ),
                          const SizedBox(width: 6),
                        ],
                        Expanded(
                          child: Text(
                            secondaryParts.join(' · '),
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              fontSize: 12,
                              color: statusHighlightColor,
                            ),
                          ),
                        ),
                        if (hasPending) ...<Widget>[
                          const SizedBox(width: 8),
                          Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 6,
                              vertical: 1.5,
                            ),
                            decoration: BoxDecoration(
                              color: c.warningTint,
                              borderRadius: BorderRadius.circular(999),
                            ),
                            child: Text(
                              thread.pendingKind == PendingRequestKind.question
                                  ? '待提问'
                                  : '待审批',
                              style: TextStyle(
                                fontSize: 11,
                                fontWeight: FontWeight.w500,
                                color: c.warning,
                              ),
                            ),
                          ),
                        ],
                        if (unreadCount > 0) ...<Widget>[
                          const SizedBox(width: 8),
                          Container(
                            key: ValueKey<String>('thread-unread-${thread.id}'),
                            constraints: const BoxConstraints(
                              minWidth: 18,
                              minHeight: 18,
                            ),
                            padding: const EdgeInsets.symmetric(horizontal: 5),
                            alignment: Alignment.center,
                            decoration: BoxDecoration(
                              color: c.primaryBg,
                              borderRadius: BorderRadius.circular(999),
                            ),
                            child: Text(
                              '$unreadCount',
                              style: TextStyle(
                                fontSize: 10.5,
                                fontWeight: FontWeight.w600,
                                color: c.primaryFg,
                              ),
                            ),
                          ),
                        ],
                      ],
                    ),
                  ],
                ),
              ),
              PopupMenuButton<String>(
                key: ValueKey<String>('thread-menu-${thread.id}'),
                tooltip: '会话操作',
                padding: EdgeInsets.zero,
                constraints: const BoxConstraints(minWidth: 136),
                icon: Icon(
                  Icons.more_horiz_rounded,
                  size: 18,
                  color: c.textMuted,
                ),
                onSelected: (value) {
                  if (value == 'pin') {
                    onTogglePin();
                  } else if (value == 'archive') {
                    onToggleArchive();
                  }
                },
                itemBuilder: (_) => <PopupMenuEntry<String>>[
                  PopupMenuItem<String>(
                    value: 'pin',
                    height: 40,
                    child: Text(thread.pinned ? '取消置顶' : '置顶会话'),
                  ),
                  PopupMenuItem<String>(
                    value: 'archive',
                    height: 40,
                    child: Text(thread.archived ? '取消归档' : '归档会话'),
                  ),
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _GlobalPendingBanner extends StatelessWidget {
  const _GlobalPendingBanner({
    required this.pendingRequests,
    required this.onOpenRequest,
  });

  final List<PendingRequestView> pendingRequests;
  final void Function(PendingRequestView request) onOpenRequest;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final first = pendingRequests.first;
    final detail = first.kind == PendingRequestKind.approval
        ? '工具审批：${first.approval?.toolName ?? '未知工具'}'
        : 'Agent 提问等待回复';

    return Material(
      key: const ValueKey<String>('sidebar-global-pending-banner'),
      color: c.warningTint,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(10),
        side: BorderSide(color: c.warningBorder, width: 0.5),
      ),
      child: InkWell(
        onTap: () => onOpenRequest(first),
        borderRadius: BorderRadius.circular(10),
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
          child: Row(
            children: <Widget>[
              PigcodeStatusDot(color: c.warning, size: 6),
              const SizedBox(width: 9),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      '有 ${pendingRequests.length} 项待处理审批或提问',
                      style: TextStyle(
                        fontSize: 13,
                        fontWeight: FontWeight.w500,
                        color: c.warning,
                      ),
                    ),
                    const SizedBox(height: 1),
                    Text(
                      detail,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 12, color: c.textSecondary),
                    ),
                  ],
                ),
              ),
              Text(
                '处理',
                style: TextStyle(
                  fontSize: 12.5,
                  fontWeight: FontWeight.w500,
                  color: c.warning,
                ),
              ),
              const SizedBox(width: 2),
              Icon(Icons.chevron_right_rounded, size: 16, color: c.warning),
            ],
          ),
        ),
      ),
    );
  }
}

class _HostSwitcherSheet extends StatelessWidget {
  const _HostSwitcherSheet({
    required this.hosts,
    required this.activeHostId,
    required this.connection,
    required this.onSelectHost,
    required this.onOpenDetail,
    this.onManageHosts,
  });

  final List<HostProfile> hosts;
  final HostId activeHostId;
  final HostConnectionState connection;
  final ValueChanged<HostProfile> onSelectHost;
  final VoidCallback onOpenDetail;
  final VoidCallback? onManageHosts;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final scheme = Theme.of(context).colorScheme;
    return SafeArea(
      top: false,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          const SizedBox(height: 10),
          Center(
            child: Container(
              width: 36,
              height: 4,
              decoration: BoxDecoration(
                color: c.controlBorder,
                borderRadius: BorderRadius.circular(2),
              ),
            ),
          ),
          Padding(
            padding: const EdgeInsets.fromLTRB(16, 12, 12, 10),
            child: Row(
              children: <Widget>[
                Text(
                  '切换主机',
                  style: TextStyle(
                    fontSize: 15,
                    fontWeight: FontWeight.w600,
                    color: c.textPrimary,
                  ),
                ),
                const Spacer(),
                TextButton(onPressed: onOpenDetail, child: const Text('主机详情')),
              ],
            ),
          ),
          const PigcodeHairline(),
          for (var i = 0; i < hosts.length; i++) ...<Widget>[
            if (i > 0) const PigcodeHairline(indent: 16, endIndent: 16),
            _buildHostItem(context, hosts[i], c, scheme),
          ],
          if (onManageHosts != null) ...<Widget>[
            const PigcodeHairline(),
            InkWell(
              onTap: onManageHosts,
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 16,
                  vertical: 14,
                ),
                child: Row(
                  children: <Widget>[
                    Icon(Icons.dns_outlined, size: 17, color: c.textSecondary),
                    const SizedBox(width: 10),
                    Text(
                      '管理全部主机与配对',
                      style: TextStyle(fontSize: 14, color: c.textPrimary),
                    ),
                    const Spacer(),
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
          const SizedBox(height: 6),
        ],
      ),
    );
  }

  Widget _buildHostItem(
    BuildContext context,
    HostProfile host,
    PigcodeColors c,
    ColorScheme scheme,
  ) {
    final isActive = host.hostId == activeHostId;
    final relayUpdate = connection.hostRelayStatuses[host.hostId];
    final dotColor = host.revoked
        ? c.danger
        : (isActive
              ? c.connectionDotColor(connection.badge)
              : relayHostStatusColor(relayUpdate?.state, scheme));
    final hollow =
        !host.revoked &&
        (isActive
            ? c.connectionDotHollow(connection.badge)
            : relayHostStatusDotHollow(relayUpdate?.state));
    final statusText = host.revoked
        ? '已撤销'
        : (isActive
              ? connection.badge.label
              : relayHostStatusLabel(relayUpdate?.state));

    return InkWell(
      onTap: () => onSelectHost(host),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 13),
        child: Row(
          children: <Widget>[
            PigcodeStatusDot(color: dotColor, hollow: hollow, size: 6),
            const SizedBox(width: 12),
            Expanded(
              child: Text(
                host.hostName,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  fontSize: 14.5,
                  fontWeight: isActive ? FontWeight.w500 : FontWeight.w400,
                  color: host.revoked ? c.textMuted : c.textPrimary,
                ),
              ),
            ),
            Text(
              statusText,
              style: TextStyle(fontSize: 12, color: c.textMuted),
            ),
            if (isActive) ...<Widget>[
              const SizedBox(width: 8),
              Icon(Icons.check_rounded, size: 17, color: c.textPrimary),
            ],
          ],
        ),
      ),
    );
  }
}

class _NoHostSelectedView extends StatelessWidget {
  const _NoHostSelectedView({required this.onGoHosts});

  final VoidCallback? onGoHosts;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Center(
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 32),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: <Widget>[
            Icon(Icons.link_off_rounded, size: 36, color: c.textMuted),
            const SizedBox(height: 14),
            Text(
              '尚未选择已配对主机',
              style: TextStyle(
                fontSize: 15.5,
                fontWeight: FontWeight.w500,
                color: c.textPrimary,
              ),
            ),
            const SizedBox(height: 6),
            Text(
              '请先在「主机」页面配对并连接一台 Pigcode 主机。',
              textAlign: TextAlign.center,
              style: TextStyle(
                fontSize: 13.5,
                height: 1.45,
                color: c.textSecondary,
              ),
            ),
            if (onGoHosts != null) ...<Widget>[
              const SizedBox(height: 18),
              FilledButton(onPressed: onGoHosts, child: const Text('前往主机页面')),
            ],
          ],
        ),
      ),
    );
  }
}
