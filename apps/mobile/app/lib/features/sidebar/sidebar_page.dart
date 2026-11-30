import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/providers.dart';
import '../pairing/host_detail_page.dart';
import '../thread/thread_page.dart';
import 'new_thread_sheet.dart';

/// Mobile sidebar screen grouping Threads beneath Projects (never displaying
/// host filesystem paths) with status dots, unread badges, pin/archive controls,
/// global pending approval jump banner, and new-thread creation.
class SidebarPage extends ConsumerWidget {
  const SidebarPage({super.key, this.onNavigateToHosts});

  final VoidCallback? onNavigateToHosts;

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

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final profiles = ref.watch(hostProfilesProvider);
    final connection = ref.watch(connectionProvider);
    final sidebar = ref.watch(sidebarProvider);
    final approval = ref.watch(approvalProvider);

    final activeHostId = connection.activeHostId ?? profiles.selectedHostId;
    final activeHost = activeHostId != null
        ? profiles.findById(activeHostId)
        : null;
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;

    return Scaffold(
      appBar: AppBar(
        title: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Text(activeHost?.hostName ?? '会话'),
            if (activeHost != null)
              Text(
                '项目与会话',
                style: theme.textTheme.labelSmall?.copyWith(
                  color: scheme.onSurfaceVariant,
                ),
              ),
          ],
        ),
        actions: <Widget>[
          if (activeHost != null)
            ConnectionStatusChip(
              badge: connection.badge,
              onTap: () {
                unawaited(
                  Navigator.of(context).push<void>(
                    MaterialPageRoute<void>(
                      builder: (_) => HostDetailPage(hostId: activeHost.hostId),
                    ),
                  ),
                );
              },
            ),
          if (connection.isReady)
            IconButton(
              tooltip: '刷新列表',
              onPressed: sidebar.isLoading
                  ? null
                  : () {
                      unawaited(ref.read(sidebarProvider.notifier).refresh());
                    },
              icon: const Icon(Icons.refresh),
            )
          else if (activeHost != null && !activeHost.revoked)
            IconButton(
              tooltip: '重新连接',
              onPressed: () {
                unawaited(ref.read(connectionProvider.notifier).reconnectNow());
              },
              icon: const Icon(Icons.sync),
            ),
          const SizedBox(width: 4),
        ],
      ),
      floatingActionButton:
          connection.isReady && sidebar.activeProjects.isNotEmpty
          ? FloatingActionButton.extended(
              key: const ValueKey<String>('sidebar-new-thread-fab'),
              onPressed: () => _openNewThreadSheet(context, ref),
              icon: const Icon(Icons.add),
              label: const Text('新建会话'),
            )
          : null,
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
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;

    if (activeHost.revoked ||
        connection.linkStatus == SecureLinkStatus.revoked) {
      return Center(
        child: Padding(
          padding: const EdgeInsets.all(24),
          child: Card(
            color: scheme.errorContainer,
            child: Padding(
              padding: const EdgeInsets.all(20),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  Icon(
                    Icons.gpp_bad_outlined,
                    size: 40,
                    color: scheme.onErrorContainer,
                  ),
                  const SizedBox(height: 12),
                  Text(
                    '此设备访问权限已被主机撤销',
                    style: theme.textTheme.titleMedium?.copyWith(
                      color: scheme.onErrorContainer,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  const SizedBox(height: 8),
                  Text(
                    '请前往「主机」页面清理记录或重新扫码配对。',
                    textAlign: TextAlign.center,
                    style: theme.textTheme.bodySmall?.copyWith(
                      color: scheme.onErrorContainer,
                    ),
                  ),
                  const SizedBox(height: 14),
                  FilledButton(
                    onPressed: onNavigateToHosts,
                    child: const Text('前往主机管理'),
                  ),
                ],
              ),
            ),
          ),
        ),
      );
    }

    if (!connection.isReady &&
        sidebar.projects.isEmpty &&
        sidebar.threads.isEmpty) {
      return Center(
        child: Padding(
          padding: const EdgeInsets.all(24),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: <Widget>[
              if (connection.linkStatus == SecureLinkStatus.connecting)
                const CircularProgressIndicator()
              else
                Icon(Icons.cloud_off_outlined, size: 44, color: scheme.outline),
              const SizedBox(height: 14),
              Text(
                connection.linkStatus == SecureLinkStatus.connecting
                    ? '正在连接到主机「${activeHost.hostName}」…'
                    : '主机「${activeHost.hostName}」当前离线',
                style: theme.textTheme.titleSmall,
              ),
              if (connection.errorMessage != null) ...<Widget>[
                const SizedBox(height: 6),
                Text(
                  connection.errorMessage!,
                  textAlign: TextAlign.center,
                  style: theme.textTheme.bodySmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                  ),
                ),
              ],
              const SizedBox(height: 16),
              FilledButton.icon(
                onPressed: () {
                  unawaited(
                    ref.read(connectionProvider.notifier).reconnectNow(),
                  );
                },
                icon: const Icon(Icons.refresh),
                label: const Text('立即重连'),
              ),
            ],
          ),
        ),
      );
    }

    final groups = sidebar.groupedThreads;

    return RefreshIndicator(
      onRefresh: () => ref.read(sidebarProvider.notifier).refresh(),
      child: ListView(
        padding: const EdgeInsets.fromLTRB(16, 12, 16, 88),
        children: <Widget>[
          if (approval.pendingCount > 0) ...<Widget>[
            _GlobalPendingBanner(
              pendingRequests: approval.allPending,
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
            const SizedBox(height: 12),
          ],
          if (sidebar.errorMessage != null) ...<Widget>[
            Container(
              padding: const EdgeInsets.all(10),
              margin: const EdgeInsets.only(bottom: 12),
              decoration: BoxDecoration(
                color: scheme.errorContainer,
                borderRadius: BorderRadius.circular(10),
              ),
              child: Text(
                sidebar.errorMessage!,
                style: theme.textTheme.bodySmall?.copyWith(
                  color: scheme.onErrorContainer,
                ),
              ),
            ),
          ],
          _buildFilterRow(context, ref, sidebar),
          const SizedBox(height: 12),
          if (sidebar.isLoading && groups.isEmpty)
            const Padding(
              padding: EdgeInsets.symmetric(vertical: 48),
              child: Center(child: CircularProgressIndicator()),
            )
          else if (groups.isEmpty)
            Padding(
              padding: const EdgeInsets.symmetric(vertical: 48),
              child: Center(
                child: Text(
                  '当前主机暂无项目或符合筛选条件的会话。',
                  style: theme.textTheme.bodyMedium?.copyWith(
                    color: scheme.onSurfaceVariant,
                  ),
                ),
              ),
            )
          else
            for (final group in groups) ...<Widget>[
              _ProjectSection(
                group: group,
                approval: approval,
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
              const SizedBox(height: 16),
            ],
        ],
      ),
    );
  }

  Widget _buildFilterRow(
    BuildContext context,
    WidgetRef ref,
    SidebarState sidebar,
  ) {
    final notifier = ref.read(sidebarProvider.notifier);
    return Wrap(
      spacing: 8,
      runSpacing: 8,
      children: <Widget>[
        FilterChip(
          key: const ValueKey<String>('sidebar-filter-pinned'),
          label: const Text('仅看置顶'),
          selected: sidebar.pinnedOnly,
          onSelected: notifier.setPinnedOnly,
        ),
        FilterChip(
          key: const ValueKey<String>('sidebar-filter-archived'),
          label: const Text('显示已归档'),
          selected: sidebar.showArchived,
          onSelected: (selected) {
            unawaited(notifier.setShowArchived(selected));
          },
        ),
        if (sidebar.activeProjects.length > 1) ...<Widget>[
          ChoiceChip(
            label: const Text('全部项目'),
            selected: sidebar.selectedProjectId == null,
            onSelected: (_) => notifier.selectProjectFilter(null),
          ),
          for (final project in sidebar.activeProjects)
            ChoiceChip(
              label: Text(project.name),
              selected: sidebar.selectedProjectId == project.id,
              onSelected: (_) => notifier.selectProjectFilter(project.id),
            ),
        ],
      ],
    );
  }
}

class _ProjectSection extends StatelessWidget {
  const _ProjectSection({
    required this.group,
    required this.approval,
    required this.onOpenThread,
    required this.onTogglePin,
    required this.onToggleArchive,
  });

  final ProjectThreadGroup group;
  final ApprovalState approval;
  final void Function(ThreadSummary thread) onOpenThread;
  final void Function(ThreadSummary thread) onTogglePin;
  final void Function(ThreadSummary thread) onToggleArchive;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: <Widget>[
        Padding(
          padding: const EdgeInsets.only(bottom: 8),
          child: Row(
            children: <Widget>[
              Icon(
                Icons.folder_outlined,
                size: 16,
                color: scheme.onSurfaceVariant,
              ),
              const SizedBox(width: 6),
              // Strictly render project name only — Mobile never displays host rootPath.
              Expanded(
                child: Text(
                  group.project.name,
                  style: theme.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
              Text(
                '${group.threads.length}',
                style: theme.textTheme.labelSmall?.copyWith(
                  color: scheme.onSurfaceVariant,
                ),
              ),
            ],
          ),
        ),
        if (group.threads.isEmpty)
          Card(
            child: Padding(
              padding: const EdgeInsets.all(14),
              child: Text(
                '该项目下暂无会话',
                style: theme.textTheme.bodySmall?.copyWith(
                  color: scheme.onSurfaceVariant,
                ),
              ),
            ),
          )
        else
          Card(
            clipBehavior: Clip.antiAlias,
            child: Column(
              children: <Widget>[
                for (var i = 0; i < group.threads.length; i++) ...<Widget>[
                  if (i > 0) const Divider(height: 1),
                  _ThreadRow(
                    thread: group.threads[i],
                    pendingCount: approval
                        .pendingForThread(group.threads[i].id)
                        .length,
                    onTap: () => onOpenThread(group.threads[i]),
                    onTogglePin: () => onTogglePin(group.threads[i]),
                    onToggleArchive: () => onToggleArchive(group.threads[i]),
                  ),
                ],
              ],
            ),
          ),
      ],
    );
  }
}

class _ThreadRow extends StatelessWidget {
  const _ThreadRow({
    required this.thread,
    required this.pendingCount,
    required this.onTap,
    required this.onTogglePin,
    required this.onToggleArchive,
  });

  final ThreadSummary thread;
  final int pendingCount;
  final VoidCallback onTap;
  final VoidCallback onTogglePin;
  final VoidCallback onToggleArchive;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final unreadCount = threadUnreadCount(thread);
    final dotColor = threadStatusColor(thread.status, scheme);
    final timeLabel = formatTimestampShort(thread.updatedAt);

    return ListTile(
      key: ValueKey<String>('thread-item-${thread.id}'),
      onTap: onTap,
      leading: Container(
        width: 10,
        height: 10,
        margin: const EdgeInsets.only(top: 4),
        decoration: BoxDecoration(color: dotColor, shape: BoxShape.circle),
      ),
      title: Row(
        children: <Widget>[
          if (thread.pinned) ...<Widget>[
            Icon(Icons.push_pin, size: 14, color: scheme.primary),
            const SizedBox(width: 4),
          ],
          Expanded(
            child: Text(
              thread.title,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: theme.textTheme.bodyMedium?.copyWith(
                fontWeight: unreadCount > 0 ? FontWeight.w600 : FontWeight.w500,
              ),
            ),
          ),
          if (timeLabel.isNotEmpty) ...<Widget>[
            const SizedBox(width: 8),
            Text(
              timeLabel,
              style: theme.textTheme.labelSmall?.copyWith(
                color: scheme.onSurfaceVariant,
              ),
            ),
          ],
        ],
      ),
      subtitle: Padding(
        padding: const EdgeInsets.only(top: 4),
        child: Wrap(
          spacing: 8,
          runSpacing: 4,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: <Widget>[
            Text(
              threadStatusLabel(thread.status),
              style: theme.textTheme.labelSmall?.copyWith(color: dotColor),
            ),
            if (thread.archived)
              Text(
                '已归档',
                style: theme.textTheme.labelSmall?.copyWith(
                  color: scheme.onSurfaceVariant,
                ),
              ),
            if (pendingCount > 0 || thread.pendingKind != null)
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 1),
                decoration: BoxDecoration(
                  color: const Color(0xFFD97706).withValues(alpha: 0.14),
                  borderRadius: BorderRadius.circular(999),
                ),
                child: Text(
                  thread.pendingKind == PendingRequestKind.question
                      ? '待提问'
                      : '待审批',
                  style: theme.textTheme.labelSmall?.copyWith(
                    color: const Color(0xFFB45309),
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
          ],
        ),
      ),
      trailing: Row(
        mainAxisSize: MainAxisSize.min,
        children: <Widget>[
          if (unreadCount > 0)
            Container(
              key: ValueKey<String>('thread-unread-${thread.id}'),
              padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
              decoration: BoxDecoration(
                color: scheme.primary,
                borderRadius: BorderRadius.circular(999),
              ),
              child: Text(
                '$unreadCount',
                style: theme.textTheme.labelSmall?.copyWith(
                  color: scheme.onPrimary,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
          PopupMenuButton<String>(
            key: ValueKey<String>('thread-menu-${thread.id}'),
            tooltip: '会话操作',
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
                child: Text(thread.pinned ? '取消置顶' : '置顶会话'),
              ),
              PopupMenuItem<String>(
                value: 'archive',
                child: Text(thread.archived ? '取消归档' : '归档会话'),
              ),
            ],
          ),
        ],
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
    final first = pendingRequests.first;
    final theme = Theme.of(context);
    return Card(
      key: const ValueKey<String>('sidebar-global-pending-banner'),
      color: const Color(0xFFD97706).withValues(alpha: 0.12),
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(12),
        side: BorderSide(color: const Color(0xFFD97706).withValues(alpha: 0.4)),
      ),
      child: ListTile(
        leading: const Icon(
          Icons.notification_important_outlined,
          color: Color(0xFFB45309),
        ),
        title: Text(
          '有 ${pendingRequests.length} 项待处理的审批或提问',
          style: theme.textTheme.titleSmall?.copyWith(
            color: const Color(0xFFB45309),
            fontWeight: FontWeight.w600,
          ),
        ),
        subtitle: Text(
          first.kind == PendingRequestKind.approval
              ? '工具审批：${first.approval?.toolName ?? '未知工具'}'
              : 'Agent 提问等待回复',
        ),
        trailing: const Text('前往处理'),
        onTap: () => onOpenRequest(first),
      ),
    );
  }
}

class _NoHostSelectedView extends StatelessWidget {
  const _NoHostSelectedView({required this.onGoHosts});

  final VoidCallback? onGoHosts;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    return Center(
      child: Padding(
        padding: const EdgeInsets.all(24),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: <Widget>[
            Icon(Icons.link_off_outlined, size: 48, color: scheme.outline),
            const SizedBox(height: 14),
            Text(
              '尚未选择已配对主机',
              style: theme.textTheme.titleMedium?.copyWith(
                fontWeight: FontWeight.w600,
              ),
            ),
            const SizedBox(height: 8),
            Text(
              '请先在「主机」页面配对并连接一台 Pigcode 主机。',
              textAlign: TextAlign.center,
              style: theme.textTheme.bodyMedium?.copyWith(
                color: scheme.onSurfaceVariant,
              ),
            ),
            if (onGoHosts != null) ...<Widget>[
              const SizedBox(height: 16),
              FilledButton(onPressed: onGoHosts, child: const Text('前往主机页面')),
            ],
          ],
        ),
      ),
    );
  }
}
