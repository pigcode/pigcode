import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/providers.dart';
import '../thread/thread_page.dart';
import 'bot_channel_page.dart';

/// Mobile Bots & `待你处理` (`NeedsYou`) decision inbox screen matching Pigcode's
/// Graphite Monochrome + 0.5px Hairline design language.
///
/// Strictly omits Host filesystem paths and Routine `precheckCmd` fields.
class BotsPage extends ConsumerWidget {
  const BotsPage({super.key, this.onNavigateToHosts});

  final VoidCallback? onNavigateToHosts;

  Future<bool> _ensureHost(
    BuildContext context,
    WidgetRef ref,
    HostId hostId,
  ) async {
    final before = ref.read(connectionProvider);
    if (before.activeHostId != hostId || !before.isReady) {
      await ref.read(connectionProvider.notifier).connectToHost(hostId);
    }
    if (!context.mounted) {
      return false;
    }
    final after = ref.read(connectionProvider);
    if (after.activeHostId == hostId && after.isReady) {
      return true;
    }
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(const SnackBar(content: Text('无法连接到此主机')));
    return false;
  }

  Future<void> _openThread(
    BuildContext context,
    WidgetRef ref,
    HostId hostId,
    ThreadId threadId,
  ) async {
    if (!await _ensureHost(context, ref, hostId) || !context.mounted) {
      return;
    }
    final summary = ref.read(sidebarProvider).findThread(threadId);
    await Navigator.of(context).push<void>(
      MaterialPageRoute<void>(
        builder: (_) => ThreadPage(threadId: threadId, initialSummary: summary),
      ),
    );
  }

  Future<void> _openBotDetail(
    BuildContext context,
    WidgetRef ref,
    HostId hostId,
    BotId botId,
  ) async {
    // P1 #31: Seed primary BotsNotifier cache from the hydrated multi-host inbox
    // before switching hosts so BotDetailPage never flashes "not found".
    for (final host in ref.read(botsInboxProvider)) {
      if (host.profile.hostId == hostId) {
        ref.read(botsProvider.notifier).seedHostSnapshot(hostId, host.bots);
        break;
      }
    }
    if (!await _ensureHost(context, ref, hostId) || !context.mounted) {
      return;
    }
    await Navigator.of(context).push<void>(
      MaterialPageRoute<void>(
        builder: (_) => BotDetailPage(botId: botId, hostId: hostId),
      ),
    );
  }

  Future<void> _openChannel(
    BuildContext context,
    WidgetRef ref,
    HostId hostId,
    BotChannelId channelId,
  ) async {
    // P1 #31: Seed primary BotsNotifier cache from the hydrated multi-host inbox
    // before switching hosts so BotChannelPage never flashes "not found".
    for (final host in ref.read(botsInboxProvider)) {
      if (host.profile.hostId == hostId) {
        ref.read(botsProvider.notifier).seedHostSnapshot(hostId, host.bots);
        break;
      }
    }
    if (!await _ensureHost(context, ref, hostId) || !context.mounted) {
      return;
    }
    await Navigator.of(context).push<void>(
      MaterialPageRoute<void>(
        builder: (_) => BotChannelPage(hostId: hostId, channelId: channelId),
      ),
    );
  }

  Future<void> _handleEstopTap(
    BuildContext context,
    WidgetRef ref,
    BotEstopStatus estop, {
    String? hostName,
  }) async {
    if (estop.engaged) {
      await ref.read(botsProvider.notifier).setEstop(engaged: false);
      return;
    }

    final result = await showDialog<({bool confirmed, String? reason})>(
      context: context,
      builder: (_) => _EstopConfirmDialog(hostName: hostName),
    );
    if (result != null && result.confirmed && context.mounted) {
      await ref
          .read(botsProvider.notifier)
          .setEstop(engaged: true, reason: result.reason);
    }
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final profiles = ref.watch(hostProfilesProvider);
    final connection = ref.watch(connectionProvider);
    final botsState = ref.watch(botsProvider);
    final inbox = ref.watch(botsInboxProvider);
    final now = ref.watch(clockProvider)();
    final c = PigcodeColors.of(context);

    final activeHostId = connection.activeHostId ?? profiles.selectedHostId;
    final activeHost = activeHostId != null
        ? profiles.findById(activeHostId)
        : null;

    return Scaffold(
      backgroundColor: c.canvas,
      appBar: AppBar(
        backgroundColor: c.canvas,
        surfaceTintColor: Colors.transparent,
        elevation: 0,
        scrolledUnderElevation: 0,
        titleSpacing: 16,
        title: Row(
          mainAxisSize: MainAxisSize.min,
          children: <Widget>[
            Text(
              'Bots',
              style: TextStyle(
                fontSize: 17,
                fontWeight: FontWeight.w600,
                color: c.textPrimary,
              ),
            ),
            if (activeHost != null) ...<Widget>[
              const SizedBox(width: 8),
              Flexible(
                child: _HostBadgeChip(
                  hostName: activeHost.hostName,
                  badge: connection.badge,
                ),
              ),
            ],
          ],
        ),
        actions: <Widget>[
          if (connection.isReady || inbox.any((host) => host.canReply))
            IconButton(
              key: const ValueKey<String>('bots-refresh-button'),
              tooltip: '刷新 Bots',
              visualDensity: VisualDensity.compact,
              onPressed: botsState.isLoading
                  ? null
                  : () {
                      unawaited(
                        ref
                            .read(botInboxConnectionsProvider.notifier)
                            .refresh(),
                      );
                    },
              icon: Icon(
                Icons.refresh_rounded,
                size: 20,
                color: botsState.isLoading ? c.textMuted : c.textSecondary,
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
          if (connection.isReady)
            Padding(
              padding: const EdgeInsets.only(right: 12),
              child: _EstopTogglePill(
                engaged: botsState.estop.engaged,
                busy: botsState.isSubmittingEstop,
                onTap: () => _handleEstopTap(
                  context,
                  ref,
                  botsState.estop,
                  hostName: activeHost?.hostName,
                ),
              ),
            )
          else
            const SizedBox(width: 6),
        ],
      ),
      body: activeHost == null && inbox.isEmpty
          ? _NoHostBotsView(onGoHosts: onNavigateToHosts)
          : _buildBody(
              context,
              ref,
              activeHost: activeHost,
              connection: connection,
              botsState: botsState,
              inbox: inbox,
              now: now,
            ),
    );
  }

  Widget _buildBody(
    BuildContext context,
    WidgetRef ref, {
    required HostProfile? activeHost,
    required HostConnectionState connection,
    required BotsState botsState,
    required List<BotInboxHost> inbox,
    required DateTime now,
  }) {
    final c = PigcodeColors.of(context);

    if (inbox.isEmpty &&
        (activeHost?.revoked == true ||
            connection.linkStatus == SecureLinkStatus.revoked)) {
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
                child: const Text('前往主机'),
              ),
            ],
          ),
        ),
      );
    }

    if (activeHost != null &&
        !activeHost.revoked &&
        inbox.length <= 1 &&
        !connection.isReady &&
        !inbox.any((host) => host.canReply || host.bots.hasLoadedItems) &&
        botsState.bots.isEmpty &&
        botsState.items.isEmpty) {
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
                Icon(Icons.smart_toy_outlined, size: 36, color: c.textMuted),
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
              const SizedBox(height: 6),
              Text(
                '连接主机后即可查看待你处理的决策卡片与 Bot 状态。',
                textAlign: TextAlign.center,
                style: TextStyle(
                  fontSize: 13,
                  height: 1.45,
                  color: c.textSecondary,
                ),
              ),
              if (!isConnecting) ...<Widget>[
                const SizedBox(height: 18),
                Wrap(
                  spacing: 10,
                  runSpacing: 8,
                  alignment: WrapAlignment.center,
                  children: <Widget>[
                    OutlinedButton.icon(
                      onPressed: () {
                        unawaited(
                          ref.read(connectionProvider.notifier).reconnectNow(),
                        );
                      },
                      icon: const Icon(Icons.refresh_rounded, size: 16),
                      label: const Text('立即重连'),
                    ),
                    if (onNavigateToHosts != null)
                      TextButton(
                        onPressed: onNavigateToHosts,
                        child: const Text('前往主机'),
                      ),
                  ],
                ),
              ],
            ],
          ),
        ),
      );
    }

    final needsYouItems = [
      for (final host in inbox)
        for (final item in host.bots.activeNeedsYouItems(now))
          (host: host, item: item),
    ];
    final botPendingRequests = [
      for (final host in inbox)
        for (final request in host.botRequests) (host: host, request: request),
    ];
    final pendingPairings = [
      for (final host in inbox)
        for (final request in host.bots.activePendingPairings(now))
          (host: host, request: request),
    ];
    final pendingLearnings = [
      for (final host in inbox)
        for (final proposal in host.bots.allPendingLearnings)
          (host: host, proposal: proposal),
    ];
    final channels = [
      for (final host in inbox)
        for (final channel in host.bots.channels)
          (host: host, channel: channel),
    ];
    final engagedEstopHosts = [
      for (final host in inbox)
        if (host.bots.estop.engaged) host,
    ];
    final auxErrorHosts = [
      for (final host in inbox)
        if (host.profile.hostId != activeHost?.hostId &&
            host.bots.errorMessage != null &&
            host.bots.errorMessage!.trim().isNotEmpty)
          host,
    ];
    final showHost = inbox.length > 1;
    final actions = ref.read(botInboxConnectionsProvider.notifier);

    return RefreshIndicator(
      color: c.primaryBg,
      backgroundColor: c.elevated,
      onRefresh: actions.refresh,
      child: ListView(
        physics: const AlwaysScrollableScrollPhysics(),
        padding: const EdgeInsets.only(bottom: 28),
        children: <Widget>[
          if (activeHost != null &&
              !activeHost.revoked &&
              connection.badge == ConnectionBadge.offline &&
              !inbox.any(
                (host) =>
                    host.profile.hostId == activeHost.hostId && host.canReply,
              ))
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
                      '主机「${activeHost.hostName}」离线 · 已加载待办仅可查看',
                      style: TextStyle(fontSize: 12, color: c.textSecondary),
                    ),
                  ),
                  GestureDetector(
                    behavior: HitTestBehavior.opaque,
                    onTap: () {
                      unawaited(
                        ref.read(connectionProvider.notifier).reconnectNow(),
                      );
                    },
                    child: Padding(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 6,
                        vertical: 4,
                      ),
                      child: Text(
                        '立即重试',
                        style: TextStyle(
                          fontSize: 12,
                          fontWeight: FontWeight.w500,
                          color: c.textPrimary,
                        ),
                      ),
                    ),
                  ),
                ],
              ),
            ),
          if (engagedEstopHosts.isNotEmpty)
            for (final host in engagedEstopHosts)
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 12, 16, 0),
                child: _EstopBanner(
                  bannerKey: ValueKey<String>(
                    host.profile.hostId == activeHost?.hostId ||
                            engagedEstopHosts.length == 1
                        ? 'bots-estop-banner'
                        : 'bots-estop-banner-${host.profile.hostId}',
                  ),
                  releaseButtonKey: ValueKey<String>(
                    host.profile.hostId == activeHost?.hostId ||
                            engagedEstopHosts.length == 1
                        ? 'bots-estop-release-button'
                        : 'bots-estop-release-${host.profile.hostId}',
                  ),
                  hostName: showHost ? host.profile.hostName : null,
                  estop: host.bots.estop,
                  busy: host.bots.isSubmittingEstop || !host.canReply,
                  onRelease: () {
                    unawaited(
                      actions.setEstop(host.profile.hostId, engaged: false),
                    );
                  },
                ),
              )
          else if (botsState.estop.engaged &&
              activeHost != null &&
              !activeHost.revoked &&
              botsState.hostId == activeHost.hostId &&
              inbox.any((h) => h.profile.hostId == activeHost.hostId))
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 12, 16, 0),
              child: _EstopBanner(
                estop: botsState.estop,
                busy: botsState.isSubmittingEstop || !connection.isReady,
                onRelease: () {
                  unawaited(
                    ref.read(botsProvider.notifier).setEstop(engaged: false),
                  );
                },
              ),
            ),
          if (botsState.errorMessage != null)
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 12, 16, 0),
              child: _InlineErrorBanner(
                message: botsState.errorMessage!,
                onDismiss: () => ref.read(botsProvider.notifier).clearError(),
              ),
            ),
          for (final host in auxErrorHosts)
            Padding(
              key: ValueKey<String>('bots-aux-error-${host.profile.hostId}'),
              padding: const EdgeInsets.fromLTRB(16, 10, 16, 0),
              child: _InlineErrorBanner(
                message: '${host.profile.hostName}：${host.bots.errorMessage!}',
                onDismiss: () => actions.clearError(host.profile.hostId),
              ),
            ),
          if (needsYouItems.isNotEmpty) ...<Widget>[
            PigcodeSectionHeader(
              title: '待你处理',
              leading: PigcodeStatusDot(color: c.warning, size: 7),
              trailing: Container(
                padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
                decoration: BoxDecoration(
                  color: c.warningTint,
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: c.warningBorder, width: 0.5),
                ),
                child: Text(
                  '${needsYouItems.length}',
                  style: TextStyle(
                    fontSize: 11.5,
                    fontWeight: FontWeight.w600,
                    color: c.warning,
                  ),
                ),
              ),
            ),
            const SizedBox(height: 10),
            for (final (:host, :item) in needsYouItems)
              _NeedsYouDecisionCard(
                key: ValueKey((host.profile.hostId, item.id)),
                outerPadding: const EdgeInsets.fromLTRB(16, 0, 16, 10),
                item: item,
                bot: host.bots.findBot(item.botId),
                hostName: showHost ? host.profile.hostName : null,
                highlighted: item.id == host.bots.focusedItemId,
                isSubmitting:
                    !host.canReply || host.bots.isSubmittingItem(item.id),
                now: now,
                onAnswerOption: (index) {
                  unawaited(
                    actions.answer(host.profile.hostId, item, index: index),
                  );
                },
                onAnswerText: (text) async {
                  return await actions.answer(
                        host.profile.hostId,
                        item,
                        text: text,
                      ) !=
                      null;
                },
                onSnooze: (minutes) {
                  unawaited(actions.snooze(host.profile.hostId, item, minutes));
                },
                onOpenThread: item.threadId != null && item.threadId!.isNotEmpty
                    ? () => _openThread(
                        context,
                        ref,
                        host.profile.hostId,
                        item.threadId!,
                      )
                    : null,
              ),
          ],
          if (botPendingRequests.isNotEmpty) ...<Widget>[
            PigcodeSectionHeader(
              title: '待审批确认',
              leading: PigcodeStatusDot(color: c.warning, size: 7),
              trailing: Container(
                padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
                decoration: BoxDecoration(
                  color: c.warningTint,
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: c.warningBorder, width: 0.5),
                ),
                child: Text(
                  '${botPendingRequests.length}',
                  style: TextStyle(
                    fontSize: 11.5,
                    fontWeight: FontWeight.w600,
                    color: c.warning,
                  ),
                ),
              ),
            ),
            const SizedBox(height: 10),
            for (final (:host, :request) in botPendingRequests)
              Padding(
                key: ValueKey((host.profile.hostId, request.id)),
                padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
                child: _BotPendingApprovalCard(
                  key: ValueKey<String>('bot-approval-card-${request.id}'),
                  request: request,
                  bot: host.bots.findBotByThreadId(request.threadId),
                  hostName: showHost ? host.profile.hostName : null,
                  now: now,
                  onTap: () => _openThread(
                    context,
                    ref,
                    host.profile.hostId,
                    request.threadId,
                  ),
                ),
              ),
          ],
          if (pendingPairings.isNotEmpty) ...<Widget>[
            PigcodeSectionHeader(
              title: '待批准私聊配对',
              leading: PigcodeStatusDot(color: c.warning, size: 7),
              trailing: Container(
                padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
                decoration: BoxDecoration(
                  color: c.warningTint,
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: c.warningBorder, width: 0.5),
                ),
                child: Text(
                  '${pendingPairings.length}',
                  style: TextStyle(
                    fontSize: 11.5,
                    fontWeight: FontWeight.w600,
                    color: c.warning,
                  ),
                ),
              ),
            ),
            const SizedBox(height: 10),
            for (final (:host, :request) in pendingPairings)
              Padding(
                key: ValueKey((host.profile.hostId, 'pairing', request.code)),
                padding: const EdgeInsets.fromLTRB(16, 0, 16, 10),
                child: _BotPairingRequestCard(
                  key: ValueKey<String>('bot-pairing-card-${request.code}'),
                  request: request,
                  bot: host.bots.findBot(request.botId),
                  hostName: showHost ? host.profile.hostName : null,
                  busy:
                      !host.canReply ||
                      host.bots.isResolvingPairing(request.code),
                  now: now,
                  onApprove: () {
                    unawaited(
                      actions.resolvePairing(
                        host.profile.hostId,
                        code: request.code,
                        approve: true,
                      ),
                    );
                  },
                  onReject: () {
                    unawaited(
                      actions.resolvePairing(
                        host.profile.hostId,
                        code: request.code,
                        approve: false,
                      ),
                    );
                  },
                ),
              ),
          ],
          if (pendingLearnings.isNotEmpty) ...<Widget>[
            PigcodeSectionHeader(
              title: '待审核学习',
              leading: PigcodeStatusDot(color: c.warning, size: 7),
              trailing: Container(
                padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
                decoration: BoxDecoration(
                  color: c.warningTint,
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: c.warningBorder, width: 0.5),
                ),
                child: Text(
                  '${pendingLearnings.length}',
                  style: TextStyle(
                    fontSize: 11.5,
                    fontWeight: FontWeight.w600,
                    color: c.warning,
                  ),
                ),
              ),
            ),
            const SizedBox(height: 10),
            for (final (:host, :proposal) in pendingLearnings)
              Padding(
                key: ValueKey((host.profile.hostId, 'learning', proposal.id)),
                padding: const EdgeInsets.fromLTRB(16, 0, 16, 10),
                child: _BotLearningProposalCard(
                  key: ValueKey<String>('bot-learning-card-${proposal.id}'),
                  proposal: proposal,
                  bot: host.bots.findBot(proposal.botId),
                  hostName: showHost ? host.profile.hostName : null,
                  busy:
                      !host.canReply ||
                      host.bots.isDecidingLearning(proposal.id),
                  now: now,
                  onApprove: () {
                    unawaited(
                      actions.decideLearning(
                        host.profile.hostId,
                        botId: proposal.botId,
                        proposalId: proposal.id,
                        approve: true,
                      ),
                    );
                  },
                  onReject: () {
                    unawaited(
                      actions.decideLearning(
                        host.profile.hostId,
                        botId: proposal.botId,
                        proposalId: proposal.id,
                        approve: false,
                      ),
                    );
                  },
                ),
              ),
          ],
          if (channels.isNotEmpty) ...<Widget>[
            PigcodeSectionHeader(
              title: '群聊频道',
              leading: Icon(
                Icons.tag_rounded,
                size: 14,
                color: c.textSecondary,
              ),
              trailing: Text(
                '${channels.length} 个频道',
                style: TextStyle(fontSize: 12, color: c.textMuted),
              ),
            ),
            for (var i = 0; i < channels.length; i++) ...<Widget>[
              if (i > 0) const PigcodeHairline(indent: 16),
              _BotChannelRow(
                channel: channels[i].channel,
                hostName: showHost ? channels[i].host.profile.hostName : null,
                onTap: () => _openChannel(
                  context,
                  ref,
                  channels[i].host.profile.hostId,
                  channels[i].channel.id,
                ),
              ),
            ],
          ],
          for (final host in inbox)
            _buildHostBots(context, ref, host, now, showStatus: showHost),
        ],
      ),
    );
  }

  Widget _buildHostBots(
    BuildContext context,
    WidgetRef ref,
    BotInboxHost host,
    DateTime now, {
    required bool showStatus,
  }) {
    final c = PigcodeColors.of(context);
    final bots = host.bots.bots;
    return Column(
      key: ValueKey(host.profile.hostId),
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        PigcodeSectionHeader(
          title: host.profile.hostName,
          leading: Icon(Icons.dns_outlined, size: 14, color: c.textSecondary),
          trailing: Text(
            showStatus
                ? '${bots.length} 个 Bot · ${host.badge.label}'
                : '${bots.length} 个 Bot',
            style: TextStyle(fontSize: 12, color: c.textMuted),
          ),
        ),
        if (host.bots.errorMessage != null && showStatus)
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
            child: Text(
              host.bots.errorMessage!,
              style: TextStyle(fontSize: 12, color: c.textSecondary),
            ),
          ),
        if (bots.isEmpty)
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 24, vertical: 24),
            child: Text(
              host.canReply && host.bots.hasLoadedItems
                  ? '当前主机暂无 Bot'
                  : host.badge.label,
              textAlign: TextAlign.center,
              style: TextStyle(fontSize: 13, color: c.textMuted),
            ),
          )
        else
          for (var i = 0; i < bots.length; i++) ...[
            if (i > 0) const PigcodeHairline(indent: 66),
            _BotRow(
              bot: bots[i],
              needsYouCount: host.bots.botNeedsYouCount(bots[i].id, now),
              onTap: () =>
                  _openBotDetail(context, ref, host.profile.hostId, bots[i].id),
            ),
          ],
      ],
    );
  }
}

/// Detail screen for a single Bot exposing its home thread shortcut, active
/// side tasks (with `WT` badges, archive, and creation), and scheduled routines.
class BotDetailPage extends ConsumerStatefulWidget {
  const BotDetailPage({super.key, required this.botId, this.hostId});

  final BotId botId;
  final HostId? hostId;

  @override
  ConsumerState<BotDetailPage> createState() => _BotDetailPageState();
}

class _BotDetailPageState extends ConsumerState<BotDetailPage> {
  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() {
      if (mounted &&
          (widget.hostId == null ||
              ref.read(connectionProvider).activeHostId == widget.hostId)) {
        unawaited(ref.read(botsProvider.notifier).loadBotDetails(widget.botId));
      }
    });
  }

  Future<void> _openThread(
    ThreadId threadId, {
    BotTaskSummary? botTask,
  }) async {
    final summary = ref.read(sidebarProvider).findThread(threadId);
    await Navigator.of(context).push<void>(
      MaterialPageRoute<void>(
        builder: (_) => ThreadPage(
          threadId: threadId,
          initialSummary: summary,
          initialBotTask: botTask,
        ),
      ),
    );
  }

  Future<void> _openCreateSideTaskSheet(BotSummary bot) async {
    final projects = ref.read(sidebarProvider).activeProjects;
    final worktreeMode = ref
        .read(botsProvider)
        .detailForBot(bot.id)
        ?.codeTaskWorktreeMode;
    final created = await showModalBottomSheet<BotTaskSummary>(
      context: context,
      isScrollControlled: true,
      useSafeArea: true,
      builder: (_) => _CreateSideTaskSheet(
        bot: bot,
        projects: projects,
        worktreeMode: worktreeMode,
      ),
    );
    if (created != null && mounted) {
      await _openThread(created.threadId, botTask: created);
    }
  }

  Future<void> _confirmStartNewTopic(BotSummary bot) async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('开启新话题？'),
        content: const Text(
          '当前主对话若有内容将归档到「历史话题与已归档」中（随时可只读回访或恢复为侧线程），并为你开启一个干净的新主对话。Bot 的灵魂（SOUL）、长期记忆（MEMORY）与「待你处理」均保持不变。',
        ),
        actions: <Widget>[
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(false),
            child: const Text('取消'),
          ),
          FilledButton(
            key: const ValueKey<String>('bot-detail-confirm-new-topic'),
            onPressed: () => Navigator.of(ctx).pop(true),
            child: const Text('开启新话题'),
          ),
        ],
      ),
    );
    if (confirmed != true || !mounted) {
      return;
    }
    final res = await ref.read(botsProvider.notifier).startNewTopic(bot.id);
    if (res != null && mounted) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            res.archivedTopic != null
                ? '已开启新话题，旧对话已归档可随时回看'
                : '当前已是干净的新话题',
          ),
        ),
      );
      await _openThread(res.homeThreadId);
    }
  }

  Future<void> _compactMainThread(BotSummary bot) async {
    final homeThreadId = bot.homeThreadId;
    if (homeThreadId == null || homeThreadId.isEmpty) {
      return;
    }
    final res = await ref
        .read(botsProvider.notifier)
        .compactThread(homeThreadId);
    if (res != null && mounted) {
      final msg = res.message.trim().isNotEmpty
          ? res.message.trim()
          : (res.compacted ? '已完成上下文压缩（历史消息保持完整）' : '当前上下文无需压缩');
      ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(msg)));
    }
  }

  @override
  Widget build(BuildContext context) {
    final connection = ref.watch(connectionProvider);
    final botsState = ref.watch(botsProvider);
    final now = ref.watch(clockProvider)();
    final c = PigcodeColors.of(context);
    final sameHost =
        widget.hostId == null || connection.activeHostId == widget.hostId;
    final bot = sameHost ? botsState.findBot(widget.botId) : null;

    if (bot == null) {
      return Scaffold(
        backgroundColor: c.canvas,
        appBar: AppBar(title: const Text('Bot 详情')),
        body: Center(
          child: Text(
            sameHost ? '该 Bot 不存在或已被移除' : '主机已切换，请返回收件箱',
            style: TextStyle(fontSize: 14, color: c.textSecondary),
          ),
        ),
      );
    }

    final botNeedsYou = botsState
        .activeNeedsYouItems(now)
        .where((item) => item.botId == bot.id)
        .toList(growable: false);
    final botPendingLearnings = botsState.pendingLearningsForBot(bot.id);
    final tasks = botsState.tasksForBot(bot.id);
    final activeTasks = tasks
        .where((task) => task.state != BotTaskState.archived)
        .toList(growable: false);
    final archivedTopics = tasks
        .where(
          (task) => task.state == BotTaskState.archived && task.isArchivedTopic,
        )
        .toList(growable: false);
    final archivedSideTasks = tasks
        .where(
          (task) =>
              task.state == BotTaskState.archived && !task.isArchivedTopic,
        )
        .toList(growable: false);
    final totalArchived = archivedTopics.length + archivedSideTasks.length;
    final routineData = botsState.routinesForBot(bot.id);
    final routines = routineData?.routines ?? const <BotRoutineSummary>[];
    final recentRuns =
        routineData?.recentRuns ?? const <BotRoutineRunSummary>[];
    final latestRunByRoutine = <BotRoutineId, BotRoutineRunSummary>{};
    for (final run in recentRuns) {
      latestRunByRoutine.putIfAbsent(run.routineId, () => run);
    }
    final isLoadingDetails = botsState.isLoadingBot(bot.id);

    return Scaffold(
      backgroundColor: c.canvas,
      appBar: AppBar(
        title: Text(bot.name),
        actions: <Widget>[
          IconButton(
            tooltip: '刷新详情',
            visualDensity: VisualDensity.compact,
            onPressed: (!connection.isReady || isLoadingDetails)
                ? null
                : () {
                    unawaited(
                      ref.read(botsProvider.notifier).loadBotDetails(bot.id),
                    );
                  },
            icon: Icon(
              Icons.refresh_rounded,
              size: 20,
              color: (!connection.isReady || isLoadingDetails)
                  ? c.textMuted
                  : c.textSecondary,
            ),
          ),
          const SizedBox(width: 4),
        ],
      ),
      body: RefreshIndicator(
        color: c.primaryBg,
        backgroundColor: c.elevated,
        onRefresh: () => ref.read(botsProvider.notifier).loadBotDetails(bot.id),
        child: ListView(
          physics: const AlwaysScrollableScrollPhysics(),
          padding: const EdgeInsets.only(bottom: 28),
          children: <Widget>[
            if (!connection.isReady)
              Container(
                key: const ValueKey<String>('bot-detail-offline-banner'),
                padding: const EdgeInsets.symmetric(
                  horizontal: 16,
                  vertical: 8,
                ),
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
                        '主机离线 · 当前仅可查看缓存',
                        style: TextStyle(fontSize: 12, color: c.textSecondary),
                      ),
                    ),
                    GestureDetector(
                      behavior: HitTestBehavior.opaque,
                      onTap: () {
                        unawaited(
                          ref.read(connectionProvider.notifier).reconnectNow(),
                        );
                      },
                      child: Padding(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 6,
                          vertical: 4,
                        ),
                        child: Text(
                          '立即重试',
                          style: TextStyle(
                            fontSize: 12,
                            fontWeight: FontWeight.w500,
                            color: c.textPrimary,
                          ),
                        ),
                      ),
                    ),
                  ],
                ),
              ),
            if (botsState.estop.engaged)
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 12, 16, 0),
                child: _EstopBanner(
                  estop: botsState.estop,
                  busy: botsState.isSubmittingEstop || !connection.isReady,
                  onRelease: () {
                    unawaited(
                      ref.read(botsProvider.notifier).setEstop(engaged: false),
                    );
                  },
                ),
              ),
            if (botsState.errorMessage != null)
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 12, 16, 0),
                child: _InlineErrorBanner(
                  key: const ValueKey<String>('bot-detail-error-banner'),
                  message: botsState.errorMessage!,
                  onDismiss: () => ref.read(botsProvider.notifier).clearError(),
                ),
              ),
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 16, 16, 8),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  _BotAvatarBox(avatar: bot.avatar, size: 44),
                  const SizedBox(width: 12),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: <Widget>[
                        Row(
                          children: <Widget>[
                            Expanded(
                              child: Text(
                                bot.name,
                                style: TextStyle(
                                  fontSize: 16,
                                  fontWeight: FontWeight.w600,
                                  color: c.textPrimary,
                                ),
                              ),
                            ),
                            if (bot.paused)
                              _QuietTag(
                                label: '已暂停',
                                bg: c.field,
                                fg: c.textSecondary,
                                border: c.hairline,
                              ),
                          ],
                        ),
                        if (bot.title.trim().isNotEmpty) ...<Widget>[
                          const SizedBox(height: 2),
                          Text(
                            bot.title,
                            style: TextStyle(
                              fontSize: 13,
                              color: c.textSecondary,
                            ),
                          ),
                        ],
                        if (bot.description.trim().isNotEmpty) ...<Widget>[
                          const SizedBox(height: 4),
                          Text(
                            bot.description,
                            style: TextStyle(
                              fontSize: 12.5,
                              height: 1.4,
                              color: c.textMuted,
                            ),
                          ),
                        ],
                      ],
                    ),
                  ),
                ],
              ),
            ),
            if (bot.homeThreadId != null &&
                bot.homeThreadId!.isNotEmpty) ...<Widget>[
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 8, 16, 4),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    SizedBox(
                      width: double.infinity,
                      child: FilledButton.icon(
                        key: ValueKey<String>('bot-detail-open-home-${bot.id}'),
                        onPressed: () => _openThread(bot.homeThreadId!),
                        icon: const Icon(
                          Icons.chat_bubble_outline_rounded,
                          size: 16,
                        ),
                        label: const Text('打开主对话'),
                      ),
                    ),
                    const SizedBox(height: 8),
                    Row(
                      children: <Widget>[
                        Expanded(
                          child: OutlinedButton.icon(
                            key: ValueKey<String>(
                              'bot-detail-new-topic-${bot.id}',
                            ),
                            style: OutlinedButton.styleFrom(
                              foregroundColor: c.textPrimary,
                              side: BorderSide(
                                color: c.controlBorder,
                                width: 0.6,
                              ),
                              minimumSize: const Size(0, 36),
                              padding: const EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 6,
                              ),
                            ),
                            onPressed:
                                (!connection.isReady ||
                                    botsState.isStartingNewTopic(bot.id))
                                ? null
                                : () => _confirmStartNewTopic(bot),
                            icon: const Icon(
                              Icons.add_comment_outlined,
                              size: 15,
                            ),
                            label: Text(
                              botsState.isStartingNewTopic(bot.id)
                                  ? '开启中…'
                                  : '开启新话题',
                              style: const TextStyle(fontSize: 12.5),
                            ),
                          ),
                        ),
                        const SizedBox(width: 8),
                        Expanded(
                          child: OutlinedButton.icon(
                            key: ValueKey<String>(
                              'bot-detail-compact-home-${bot.id}',
                            ),
                            style: OutlinedButton.styleFrom(
                              foregroundColor: c.textPrimary,
                              side: BorderSide(
                                color: c.controlBorder,
                                width: 0.6,
                              ),
                              minimumSize: const Size(0, 36),
                              padding: const EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 6,
                              ),
                            ),
                            onPressed:
                                (!connection.isReady ||
                                    botsState.isCompactingThread(
                                      bot.homeThreadId!,
                                    ))
                                ? null
                                : () => _compactMainThread(bot),
                            icon: const Icon(Icons.compress_rounded, size: 15),
                            label: Text(
                              botsState.isCompactingThread(bot.homeThreadId!)
                                  ? '压缩中…'
                                  : '压缩当前上下文',
                              style: const TextStyle(fontSize: 12.5),
                            ),
                          ),
                        ),
                      ],
                    ),
                  ],
                ),
              ),
            ],
            if (botNeedsYou.isNotEmpty) ...<Widget>[
              PigcodeSectionHeader(
                title: '待你处理',
                leading: PigcodeStatusDot(color: c.warning, size: 7),
              ),
              const SizedBox(height: 10),
              for (var i = 0; i < botNeedsYou.length; i++)
                _NeedsYouDecisionCard(
                  key: ValueKey<String>('bot-item-card-${botNeedsYou[i].id}'),
                  outerPadding: EdgeInsets.fromLTRB(
                    16,
                    0,
                    16,
                    i == botNeedsYou.length - 1 ? 0 : 10,
                  ),
                  item: botNeedsYou[i],
                  bot: bot,
                  highlighted: botNeedsYou[i].id == botsState.focusedItemId,
                  isSubmitting:
                      botsState.isSubmittingItem(botNeedsYou[i].id) ||
                      !connection.isReady,
                  now: now,
                  onAnswerOption: (index) {
                    unawaited(
                      ref
                          .read(botsProvider.notifier)
                          .answerItem(
                            itemId: botNeedsYou[i].id,
                            selectedOptionIndex: index,
                            expectedVersion: botNeedsYou[i].version,
                          ),
                    );
                  },
                  onAnswerText: (text) async {
                    final result = await ref
                        .read(botsProvider.notifier)
                        .answerItem(
                          itemId: botNeedsYou[i].id,
                          text: text,
                          expectedVersion: botNeedsYou[i].version,
                        );
                    return result != null;
                  },
                  onSnooze: (minutes) {
                    unawaited(
                      ref
                          .read(botsProvider.notifier)
                          .snoozeItem(
                            itemId: botNeedsYou[i].id,
                            snoozeMinutes: minutes,
                          ),
                    );
                  },
                  onOpenThread:
                      botNeedsYou[i].threadId != null &&
                          botNeedsYou[i].threadId!.isNotEmpty
                      ? () => _openThread(botNeedsYou[i].threadId!)
                      : null,
                ),
            ],
            if (botPendingLearnings.isNotEmpty) ...<Widget>[
              PigcodeSectionHeader(
                title: '待审核学习',
                leading: PigcodeStatusDot(color: c.warning, size: 7),
                trailing: Text(
                  '${botPendingLearnings.length} 项',
                  style: TextStyle(fontSize: 12, color: c.textMuted),
                ),
              ),
              const SizedBox(height: 10),
              for (final proposal in botPendingLearnings)
                Padding(
                  padding: const EdgeInsets.fromLTRB(16, 0, 16, 10),
                  child: _BotLearningProposalCard(
                    key: ValueKey<String>(
                      'bot-detail-learning-card-${proposal.id}',
                    ),
                    proposal: proposal,
                    bot: bot,
                    busy:
                        !connection.isReady ||
                        botsState.isDecidingLearning(proposal.id),
                    now: now,
                    onApprove: () {
                      unawaited(
                        ref
                            .read(botsProvider.notifier)
                            .decideLearning(
                              botId: bot.id,
                              proposalId: proposal.id,
                              approve: true,
                            ),
                      );
                    },
                    onReject: () {
                      unawaited(
                        ref
                            .read(botsProvider.notifier)
                            .decideLearning(
                              botId: bot.id,
                              proposalId: proposal.id,
                              approve: false,
                            ),
                      );
                    },
                  ),
                ),
            ],
            PigcodeSectionHeader(
              title: '侧线程',
              trailing: TextButton.icon(
                key: ValueKey<String>('bot-detail-new-task-${bot.id}'),
                style: TextButton.styleFrom(
                  foregroundColor: c.textPrimary,
                  padding: const EdgeInsets.symmetric(
                    horizontal: 10,
                    vertical: 4,
                  ),
                  minimumSize: const Size(0, 28),
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed:
                    (!connection.isReady || botsState.isCreatingTask(bot.id))
                    ? null
                    : () => _openCreateSideTaskSheet(bot),
                icon: const Icon(Icons.add_rounded, size: 16),
                label: const Text('新建侧线程', style: TextStyle(fontSize: 12.5)),
              ),
            ),
            if (activeTasks.isEmpty && isLoadingDetails)
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 14, 16, 6),
                child: Row(
                  children: <Widget>[
                    SizedBox(
                      width: 14,
                      height: 14,
                      child: CircularProgressIndicator(
                        strokeWidth: 1.8,
                        color: c.textSecondary,
                      ),
                    ),
                    const SizedBox(width: 8),
                    Text(
                      '正在加载侧线程…',
                      style: TextStyle(fontSize: 13, color: c.textMuted),
                    ),
                  ],
                ),
              )
            else if (activeTasks.isEmpty)
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 14, 16, 6),
                child: Text(
                  '暂无活跃侧线程',
                  style: TextStyle(fontSize: 13, color: c.textMuted),
                ),
              )
            else
              for (var i = 0; i < activeTasks.length; i++) ...<Widget>[
                if (i > 0) const PigcodeHairline(indent: 16),
                _BotTaskRow(
                  task: activeTasks[i],
                  isArchiving:
                      botsState.isArchivingThread(activeTasks[i].threadId) ||
                      !connection.isReady,
                  onOpen: () => _openThread(
                    activeTasks[i].threadId,
                    botTask: activeTasks[i],
                  ),
                  onToggleArchive: () {
                    unawaited(
                      ref
                          .read(botsProvider.notifier)
                          .archiveSideTask(
                            botId: bot.id,
                            threadId: activeTasks[i].threadId,
                            archived: true,
                          ),
                    );
                  },
                ),
              ],
            if (totalArchived > 0) ...<Widget>[
              PigcodeSectionHeader(
                key: const ValueKey<String>('bot-detail-archived-section'),
                title: '历史话题与已归档',
                trailing: Text(
                  '$totalArchived 项',
                  style: TextStyle(fontSize: 12, color: c.textMuted),
                ),
              ),
              if (archivedTopics.isNotEmpty) ...<Widget>[
                Padding(
                  padding: const EdgeInsets.fromLTRB(16, 8, 16, 2),
                  child: Text(
                    '历史主话题（点按只读回访）',
                    style: TextStyle(fontSize: 11.5, color: c.textMuted),
                  ),
                ),
                for (var i = 0; i < archivedTopics.length; i++) ...<Widget>[
                  if (i > 0) const PigcodeHairline(indent: 16),
                  _BotTaskRow(
                    task: archivedTopics[i],
                    isArchiving:
                        botsState.isArchivingThread(
                          archivedTopics[i].threadId,
                        ) ||
                        !connection.isReady,
                    onOpen: () => _openThread(
                      archivedTopics[i].threadId,
                      botTask: archivedTopics[i],
                    ),
                    onToggleArchive: () {
                      unawaited(
                        ref
                            .read(botsProvider.notifier)
                            .archiveSideTask(
                              botId: bot.id,
                              threadId: archivedTopics[i].threadId,
                              archived: false,
                            ),
                      );
                    },
                  ),
                ],
              ],
              if (archivedSideTasks.isNotEmpty) ...<Widget>[
                Padding(
                  padding: const EdgeInsets.fromLTRB(16, 8, 16, 2),
                  child: Text(
                    '已归档侧线程',
                    style: TextStyle(fontSize: 11.5, color: c.textMuted),
                  ),
                ),
                for (var i = 0; i < archivedSideTasks.length; i++) ...<Widget>[
                  if (i > 0) const PigcodeHairline(indent: 16),
                  _BotTaskRow(
                    task: archivedSideTasks[i],
                    isArchiving:
                        botsState.isArchivingThread(
                          archivedSideTasks[i].threadId,
                        ) ||
                        !connection.isReady,
                    onOpen: () => _openThread(
                      archivedSideTasks[i].threadId,
                      botTask: archivedSideTasks[i],
                    ),
                    onToggleArchive: () {
                      unawaited(
                        ref
                            .read(botsProvider.notifier)
                            .archiveSideTask(
                              botId: bot.id,
                              threadId: archivedSideTasks[i].threadId,
                              archived: false,
                            ),
                      );
                    },
                  ),
                ],
              ],
            ],
            PigcodeSectionHeader(
              title: '例程',
              trailing: Text(
                '${routines.length} 项',
                style: TextStyle(fontSize: 12, color: c.textMuted),
              ),
            ),
            if (routines.isEmpty && isLoadingDetails)
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 14, 16, 6),
                child: Row(
                  children: <Widget>[
                    SizedBox(
                      width: 14,
                      height: 14,
                      child: CircularProgressIndicator(
                        strokeWidth: 1.8,
                        color: c.textSecondary,
                      ),
                    ),
                    const SizedBox(width: 8),
                    Text(
                      '正在加载例程…',
                      style: TextStyle(fontSize: 13, color: c.textMuted),
                    ),
                  ],
                ),
              )
            else if (routines.isEmpty)
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 14, 16, 6),
                child: Text(
                  '尚未配置例程',
                  style: TextStyle(fontSize: 13, color: c.textMuted),
                ),
              )
            else
              for (var i = 0; i < routines.length; i++) ...<Widget>[
                if (i > 0) const PigcodeHairline(indent: 16),
                _BotRoutineRow(
                  routine: routines[i],
                  latestRun: latestRunByRoutine[routines[i].id],
                  isToggling:
                      botsState.isTogglingRoutine(routines[i].id) ||
                      !connection.isReady,
                  isRunning:
                      botsState.isRunningRoutine(routines[i].id) ||
                      !connection.isReady,
                  estopEngaged: botsState.estop.engaged,
                  onToggle: (enabled) {
                    unawaited(
                      ref
                          .read(botsProvider.notifier)
                          .toggleRoutine(
                            routineId: routines[i].id,
                            enabled: enabled,
                          ),
                    );
                  },
                  onRunNow: () async {
                    final routineName = routines[i].name;
                    final run = await ref
                        .read(botsProvider.notifier)
                        .runRoutineNow(routineId: routines[i].id);
                    if (run != null && context.mounted) {
                      ScaffoldMessenger.of(context).showSnackBar(
                        SnackBar(
                          content: Text(
                            '例程「$routineName」：${_routineRunStatusLabel(run.status)}',
                          ),
                        ),
                      );
                    }
                  },
                ),
              ],
          ],
        ),
      ),
    );
  }
}

class _NeedsYouDecisionCard extends StatefulWidget {
  const _NeedsYouDecisionCard({
    super.key,
    this.outerPadding = EdgeInsets.zero,
    required this.item,
    required this.bot,
    this.hostName,
    required this.highlighted,
    required this.isSubmitting,
    required this.now,
    required this.onAnswerOption,
    required this.onAnswerText,
    required this.onSnooze,
    this.onOpenThread,
  });

  final EdgeInsetsGeometry outerPadding;
  final BotItemSummary item;
  final BotSummary? bot;
  final String? hostName;
  final bool highlighted;
  final bool isSubmitting;
  final DateTime now;
  final ValueChanged<int> onAnswerOption;
  final Future<bool> Function(String text) onAnswerText;
  final ValueChanged<int> onSnooze;
  final VoidCallback? onOpenThread;

  @override
  State<_NeedsYouDecisionCard> createState() => _NeedsYouDecisionCardState();
}

class _NeedsYouDecisionCardState extends State<_NeedsYouDecisionCard> {
  late final TextEditingController _replyController;

  @override
  void initState() {
    super.initState();
    _replyController = TextEditingController();
  }

  @override
  void didUpdateWidget(covariant _NeedsYouDecisionCard oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.item.id != widget.item.id) {
      _replyController.clear();
    }
  }

  @override
  void dispose() {
    _replyController.dispose();
    super.dispose();
  }

  Future<void> _submitTextReply() async {
    final trimmed = _replyController.text.trim();
    if (trimmed.isEmpty || widget.isSubmitting) {
      return;
    }
    final succeeded = await widget.onAnswerText(trimmed);
    if (succeeded && mounted) {
      _replyController.clear();
      setState(() {});
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final item = widget.item;
    final question = item.question;
    final prompt = question != null && question.prompt.trim().isNotEmpty
        ? question.prompt
        : item.description;
    final options = question?.options ?? const <String>[];
    final allowFreeText = question?.allowFreeText ?? true;
    final hasRedactedContent =
        containsMobileRedactedContent(item.title) ||
        containsMobileRedactedContent(item.description) ||
        containsMobileRedactedContent(prompt) ||
        options.any(containsMobileRedactedContent);
    final dotColor = _parseAccentHex(widget.bot?.avatar.accentHex) ?? c.warning;
    final botName = [widget.bot?.name ?? 'Bot', ?widget.hostName].join(' · ');

    return Padding(
      padding: widget.outerPadding,
      child: Container(
        decoration: BoxDecoration(
          color: widget.highlighted ? c.warningTint : c.elevated,
          borderRadius: BorderRadius.circular(14),
          border: Border.all(
            color: widget.highlighted ? c.warning : c.controlBorder,
            width: widget.highlighted ? 1.2 : 0.5,
          ),
        ),
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Row(
              children: <Widget>[
                Expanded(
                  child: Row(
                    children: <Widget>[
                      PigcodeStatusDot(color: dotColor, size: 8),
                      const SizedBox(width: 7),
                      Flexible(
                        child: Text(
                          botName,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontSize: 12.5,
                            fontWeight: FontWeight.w600,
                            color: c.textPrimary,
                          ),
                        ),
                      ),
                      const SizedBox(width: 6),
                      Text(
                        '#${item.number}',
                        style: TextStyle(
                          fontSize: 12,
                          fontWeight: FontWeight.w500,
                          color: c.textMuted,
                        ),
                      ),
                    ],
                  ),
                ),
                const SizedBox(width: 8),
                Text(
                  formatRelativeTimestamp(item.updatedAt, now: widget.now),
                  style: TextStyle(fontSize: 11.5, color: c.textMuted),
                ),
              ],
            ),
            const SizedBox(height: 6),
            Text(
              item.title,
              style: TextStyle(
                fontSize: 14.5,
                height: 1.35,
                fontWeight: FontWeight.w600,
                color: c.textPrimary,
              ),
            ),
            if (prompt.trim().isNotEmpty) ...<Widget>[
              const SizedBox(height: 4),
              Text(
                prompt,
                style: TextStyle(
                  fontSize: 13.5,
                  height: 1.45,
                  color: c.textBody,
                ),
              ),
            ],
            if (hasRedactedContent) ...<Widget>[
              const SizedBox(height: 8),
              Container(
                key: ValueKey<String>('bot-item-redacted-notice-${item.id}'),
                width: double.infinity,
                padding: const EdgeInsets.symmetric(
                  horizontal: 10,
                  vertical: 7,
                ),
                decoration: BoxDecoration(
                  color: c.warningTint,
                  borderRadius: BorderRadius.circular(8),
                  border: Border.all(color: c.warningBorder, width: 0.5),
                ),
                child: Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Icon(
                      Icons.privacy_tip_outlined,
                      size: 14,
                      color: c.warning,
                    ),
                    const SizedBox(width: 6),
                    Expanded(
                      child: Text(
                        '包含已在手机端脱敏的本机路径，请在桌面端核对完整内容后再确认。',
                        style: TextStyle(
                          fontSize: 12,
                          height: 1.4,
                          color: c.textSecondary,
                        ),
                      ),
                    ),
                  ],
                ),
              ),
            ],
            if (options.isNotEmpty) ...<Widget>[
              const SizedBox(height: 10),
              Wrap(
                spacing: 8,
                runSpacing: 8,
                children: <Widget>[
                  for (var i = 0; i < options.length; i++)
                    _DecisionOptionPill(
                      key: ValueKey<String>('bot-item-option-${item.id}-$i'),
                      label: options[i],
                      recommended: question?.recommendedIndex == i,
                      enabled: !widget.isSubmitting,
                      onTap: () => widget.onAnswerOption(i),
                    ),
                ],
              ),
            ],
            if (allowFreeText) ...<Widget>[
              const SizedBox(height: 10),
              Row(
                children: <Widget>[
                  Expanded(
                    child: TextField(
                      key: ValueKey<String>('bot-item-reply-input-${item.id}'),
                      controller: _replyController,
                      enabled: !widget.isSubmitting,
                      minLines: 1,
                      maxLines: 3,
                      onChanged: (_) => setState(() {}),
                      onSubmitted: (_) {
                        unawaited(_submitTextReply());
                      },
                      style: TextStyle(fontSize: 13.5, color: c.textPrimary),
                      decoration: InputDecoration(
                        isDense: true,
                        hintText: options.isEmpty ? '输入回复…' : '或输入自定义回复…',
                        contentPadding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 9,
                        ),
                      ),
                    ),
                  ),
                  const SizedBox(width: 8),
                  FilledButton(
                    key: ValueKey<String>('bot-item-reply-submit-${item.id}'),
                    style: FilledButton.styleFrom(
                      minimumSize: const Size(0, 36),
                      padding: const EdgeInsets.symmetric(
                        horizontal: 14,
                        vertical: 8,
                      ),
                      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    ),
                    onPressed:
                        !widget.isSubmitting &&
                            _replyController.text.trim().isNotEmpty
                        ? () {
                            unawaited(_submitTextReply());
                          }
                        : null,
                    child: const Text('回复'),
                  ),
                ],
              ),
            ],
            const SizedBox(height: 10),
            const PigcodeHairline(),
            const SizedBox(height: 8),
            SizedBox(
              width: double.infinity,
              child: Wrap(
                spacing: 6,
                runSpacing: 6,
                crossAxisAlignment: WrapCrossAlignment.center,
                alignment: WrapAlignment.spaceBetween,
                children: <Widget>[
                  Wrap(
                    spacing: 6,
                    runSpacing: 6,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: <Widget>[
                      Text(
                        '延后：',
                        style: TextStyle(fontSize: 12, color: c.textMuted),
                      ),
                      _SnoozeChip(
                        key: ValueKey<String>('bot-item-snooze-15-${item.id}'),
                        label: '15分钟',
                        enabled: !widget.isSubmitting,
                        onTap: () => widget.onSnooze(15),
                      ),
                      _SnoozeChip(
                        key: ValueKey<String>('bot-item-snooze-60-${item.id}'),
                        label: '1小时',
                        enabled: !widget.isSubmitting,
                        onTap: () => widget.onSnooze(60),
                      ),
                      _SnoozeChip(
                        key: ValueKey<String>('bot-item-snooze-180-${item.id}'),
                        label: '3小时',
                        enabled: !widget.isSubmitting,
                        onTap: () => widget.onSnooze(180),
                      ),
                    ],
                  ),
                  if (widget.onOpenThread != null)
                    GestureDetector(
                      key: ValueKey<String>('bot-item-open-thread-${item.id}'),
                      behavior: HitTestBehavior.opaque,
                      onTap: widget.onOpenThread,
                      child: Padding(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 6,
                          vertical: 4,
                        ),
                        child: Row(
                          mainAxisSize: MainAxisSize.min,
                          children: <Widget>[
                            Text(
                              '查看对话',
                              style: TextStyle(
                                fontSize: 12.5,
                                fontWeight: FontWeight.w500,
                                color: c.textPrimary,
                              ),
                            ),
                            const SizedBox(width: 2),
                            Icon(
                              Icons.chevron_right_rounded,
                              size: 16,
                              color: c.textSecondary,
                            ),
                          ],
                        ),
                      ),
                    ),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _BotPendingApprovalCard extends StatelessWidget {
  const _BotPendingApprovalCard({
    super.key,
    required this.request,
    required this.bot,
    this.hostName,
    required this.now,
    required this.onTap,
  });

  final PendingRequestView request;
  final BotSummary? bot;
  final String? hostName;
  final DateTime now;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final isQuestion = request.kind == PendingRequestKind.question;
    final title = isQuestion
        ? (request.questions?.isNotEmpty == true
              ? request.questions!.first.question
              : '等待你的问题回复')
        : (request.approval?.toolName ?? '工具执行需要审批');
    final subtitle = isQuestion ? 'Bot 提问待回复' : 'Bot 工具审批待确认';
    final dotColor = _parseAccentHex(bot?.avatar.accentHex) ?? c.warning;
    final botName = [bot?.name ?? 'Bot 会话', ?hostName].join(' · ');

    return InkWell(
      onTap: onTap,
      borderRadius: BorderRadius.circular(12),
      child: Container(
        padding: const EdgeInsets.all(12),
        decoration: BoxDecoration(
          color: c.elevated,
          borderRadius: BorderRadius.circular(12),
          border: Border.all(color: c.warningBorder, width: 0.6),
        ),
        child: Row(
          children: <Widget>[
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Row(
                    children: <Widget>[
                      PigcodeStatusDot(color: dotColor, size: 7),
                      const SizedBox(width: 6),
                      Flexible(
                        child: Text(
                          botName,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontSize: 12,
                            fontWeight: FontWeight.w600,
                            color: c.textPrimary,
                          ),
                        ),
                      ),
                      const SizedBox(width: 6),
                      Text(
                        subtitle,
                        style: TextStyle(
                          fontSize: 11.5,
                          fontWeight: FontWeight.w500,
                          color: c.warning,
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 4),
                  Text(
                    title,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 13.5,
                      fontWeight: FontWeight.w500,
                      color: c.textPrimary,
                    ),
                  ),
                ],
              ),
            ),
            const SizedBox(width: 8),
            Text(
              formatRelativeTimestamp(request.createdAt, now: now),
              style: TextStyle(fontSize: 11.5, color: c.textMuted),
            ),
            const SizedBox(width: 4),
            Icon(Icons.chevron_right_rounded, size: 18, color: c.textSecondary),
          ],
        ),
      ),
    );
  }
}

class _DecisionOptionPill extends StatelessWidget {
  const _DecisionOptionPill({
    super.key,
    required this.label,
    required this.recommended,
    required this.enabled,
    required this.onTap,
  });

  final String label;
  final bool recommended;
  final bool enabled;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    if (recommended) {
      return FilledButton(
        style: FilledButton.styleFrom(
          backgroundColor: c.primaryBg,
          foregroundColor: c.primaryFg,
          minimumSize: const Size(0, 34),
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 7),
          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
        ),
        onPressed: enabled ? onTap : null,
        child: Text(
          label,
          style: const TextStyle(fontSize: 13, fontWeight: FontWeight.w500),
        ),
      );
    }
    return OutlinedButton(
      style: OutlinedButton.styleFrom(
        foregroundColor: c.textPrimary,
        side: BorderSide(color: c.controlBorder, width: 0.5),
        minimumSize: const Size(0, 34),
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 7),
        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
      ),
      onPressed: enabled ? onTap : null,
      child: Text(
        label,
        style: const TextStyle(fontSize: 13, fontWeight: FontWeight.w500),
      ),
    );
  }
}

class _SnoozeChip extends StatelessWidget {
  const _SnoozeChip({
    super.key,
    required this.label,
    required this.enabled,
    required this.onTap,
  });

  final String label;
  final bool enabled;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return InkWell(
      onTap: enabled ? onTap : null,
      borderRadius: BorderRadius.circular(999),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
        decoration: BoxDecoration(
          color: c.field,
          borderRadius: BorderRadius.circular(999),
          border: Border.all(color: c.hairline, width: 0.5),
        ),
        child: Text(
          label,
          style: TextStyle(
            fontSize: 11.5,
            color: enabled ? c.textSecondary : c.textMuted,
          ),
        ),
      ),
    );
  }
}

class _BotRow extends StatelessWidget {
  const _BotRow({
    required this.bot,
    required this.needsYouCount,
    required this.onTap,
  });

  final BotSummary bot;
  final int needsYouCount;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final subtitle =
        (bot.lastPreview != null && bot.lastPreview!.trim().isNotEmpty)
        ? bot.lastPreview!.trim()
        : (bot.title.trim().isNotEmpty
              ? bot.title.trim()
              : bot.description.trim());

    return InkWell(
      key: ValueKey<String>('bot-row-${bot.id}'),
      onTap: onTap,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 12),
        child: Row(
          children: <Widget>[
            _BotAvatarBox(avatar: bot.avatar, size: 38),
            const SizedBox(width: 12),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Text(
                    bot.name,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 14.5,
                      fontWeight: FontWeight.w500,
                      color: c.textPrimary,
                    ),
                  ),
                  if (subtitle.isNotEmpty) ...<Widget>[
                    const SizedBox(height: 2),
                    Text(
                      subtitle,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 12.5, color: c.textSecondary),
                    ),
                  ],
                ],
              ),
            ),
            const SizedBox(width: 10),
            if (needsYouCount > 0)
              _QuietTag(
                label: '$needsYouCount 待处理',
                bg: c.warningTint,
                fg: c.warning,
                border: c.warningBorder,
              )
            else if (bot.paused)
              _QuietTag(
                label: '已暂停',
                bg: c.field,
                fg: c.textSecondary,
                border: c.hairline,
              )
            else if (bot.sideUnreadDot)
              PigcodeStatusDot(color: c.primaryBg, size: 6),
            const SizedBox(width: 4),
            Icon(Icons.chevron_right_rounded, size: 18, color: c.textMuted),
          ],
        ),
      ),
    );
  }
}

class _BotTaskRow extends StatelessWidget {
  const _BotTaskRow({
    required this.task,
    required this.isArchiving,
    required this.onOpen,
    required this.onToggleArchive,
  });

  final BotTaskSummary task;
  final bool isArchiving;
  final VoidCallback onOpen;
  final VoidCallback onToggleArchive;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final isArchived = task.state == BotTaskState.archived;
    return InkWell(
      key: ValueKey<String>('bot-task-row-${task.threadId}'),
      onTap: onOpen,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 11),
        child: Row(
          children: <Widget>[
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Row(
                    children: <Widget>[
                      if (task.unread) ...<Widget>[
                        PigcodeStatusDot(color: c.primaryBg, size: 6),
                        const SizedBox(width: 6),
                      ],
                      Expanded(
                        child: Text(
                          task.title,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontSize: 14,
                            fontWeight: FontWeight.w500,
                            color: isArchived ? c.textMuted : c.textPrimary,
                          ),
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 4),
                  Wrap(
                    spacing: 6,
                    runSpacing: 4,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: <Widget>[
                      _QuietTag(
                        label: isArchived && task.isArchivedTopic
                            ? '历史主话题'
                            : _botTaskStateLabel(task.state),
                        bg: task.state == BotTaskState.running
                            ? c.successTint
                            : c.field,
                        fg: task.state == BotTaskState.running
                            ? c.success
                            : c.textSecondary,
                        border: c.hairline,
                      ),
                      if (task.worktreeId != null &&
                          task.worktreeId!.isNotEmpty)
                        _QuietTag(
                          label: 'WT',
                          bg: c.field,
                          fg: c.textPrimary,
                          border: c.controlBorder,
                        ),
                    ],
                  ),
                ],
              ),
            ),
            IconButton(
              key: ValueKey<String>('bot-task-archive-${task.threadId}'),
              tooltip: isArchived
                  ? (task.isArchivedTopic ? '恢复为侧线程' : '恢复侧线程')
                  : '归档侧线程',
              visualDensity: VisualDensity.compact,
              onPressed: isArchiving ? null : onToggleArchive,
              icon: Icon(
                isArchived ? Icons.unarchive_outlined : Icons.archive_outlined,
                size: 18,
                color: c.textSecondary,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _BotRoutineRow extends StatelessWidget {
  const _BotRoutineRow({
    required this.routine,
    required this.latestRun,
    required this.isToggling,
    required this.isRunning,
    required this.estopEngaged,
    required this.onToggle,
    required this.onRunNow,
  });

  final BotRoutineSummary routine;
  final BotRoutineRunSummary? latestRun;
  final bool isToggling;
  final bool isRunning;
  final bool estopEngaged;
  final ValueChanged<bool> onToggle;
  final VoidCallback onRunNow;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final scheduleLabel = _formatRoutineSchedule(routine);

    return Padding(
      key: ValueKey<String>('bot-routine-row-${routine.id}'),
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 12),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Row(
            children: <Widget>[
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      routine.name,
                      style: TextStyle(
                        fontSize: 14,
                        fontWeight: FontWeight.w500,
                        color: c.textPrimary,
                      ),
                    ),
                    const SizedBox(height: 2),
                    Text(
                      scheduleLabel,
                      style: TextStyle(fontSize: 12, color: c.textSecondary),
                    ),
                  ],
                ),
              ),
              const SizedBox(width: 8),
              OutlinedButton(
                key: ValueKey<String>('bot-routine-run-now-${routine.id}'),
                style: OutlinedButton.styleFrom(
                  minimumSize: const Size(0, 30),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 10,
                    vertical: 4,
                  ),
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: (isRunning || estopEngaged) ? null : onRunNow,
                child: Text(
                  isRunning ? '执行中…' : '立即运行',
                  style: const TextStyle(fontSize: 12),
                ),
              ),
              const SizedBox(width: 6),
              Switch(
                key: ValueKey<String>('bot-routine-switch-${routine.id}'),
                value: routine.enabled,
                onChanged: isToggling ? null : onToggle,
              ),
            ],
          ),
          if (latestRun != null) ...<Widget>[
            const SizedBox(height: 4),
            Text(
              '最近运行：${_routineRunStatusLabel(latestRun!.status)}',
              style: TextStyle(fontSize: 11.5, color: c.textMuted),
            ),
          ],
          if (routine.autoPausedReason != null &&
              routine.autoPausedReason!.trim().isNotEmpty) ...<Widget>[
            const SizedBox(height: 8),
            Container(
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
              decoration: BoxDecoration(
                color: c.warningTint,
                borderRadius: BorderRadius.circular(8),
                border: Border.all(color: c.warningBorder, width: 0.5),
              ),
              child: Text(
                '已自动暂停：${routine.autoPausedReason!}',
                style: TextStyle(fontSize: 12, color: c.warning),
              ),
            ),
          ],
        ],
      ),
    );
  }
}

class _CreateSideTaskSheet extends ConsumerStatefulWidget {
  const _CreateSideTaskSheet({
    required this.bot,
    required this.projects,
    this.worktreeMode,
  });

  final BotSummary bot;
  final List<ProjectSummary> projects;
  final BotCodeWorktreeMode? worktreeMode;

  @override
  ConsumerState<_CreateSideTaskSheet> createState() =>
      _CreateSideTaskSheetState();
}

class _CreateSideTaskSheetState extends ConsumerState<_CreateSideTaskSheet> {
  final TextEditingController _titleController = TextEditingController();
  final TextEditingController _promptController = TextEditingController();
  ProjectId? _selectedProjectId;
  bool? _userWorktreeOverride;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() {
      if (!mounted) return;
      final botsState = ref.read(botsProvider);
      if (botsState.detailForBot(widget.bot.id) == null &&
          !botsState.loadingBotIds.contains(widget.bot.id)) {
        unawaited(ref.read(botsProvider.notifier).loadBotDetails(widget.bot.id));
      }
    });
  }

  ProjectSummary? get _selectedProject {
    final pid = _selectedProjectId;
    if (pid == null) {
      return null;
    }
    for (final project in widget.projects) {
      if (project.id == pid) {
        return project;
      }
    }
    return null;
  }

  bool get _canUseWorktree {
    final proj = _selectedProject;
    if (proj == null) {
      return false;
    }
    return proj.isGit != false;
  }

  BotCodeWorktreeMode? _currentWorktreeMode(BotCodeWorktreeMode? liveMode) =>
      liveMode ?? widget.worktreeMode;

  /// Resolves the `useWorktree` parameter to submit to Host:
  /// - BotHome or non-Git project: always `null`.
  /// - Explicit user toggle: `_userWorktreeOverride`.
  /// - Loaded Bot policy: `true` for `auto`, `false` for `shared`.
  /// - Unloaded / failed Bot policy with no manual override: `null` so Host applies the
  ///   Bot's saved `codeTaskWorktreeMode` instead of guessing `true` (P2-3).
  bool? _resolveEffectiveUseWorktree(BotCodeWorktreeMode? liveMode) {
    if (!_canUseWorktree) {
      return null;
    }
    if (_userWorktreeOverride != null) {
      return _userWorktreeOverride;
    }
    final mode = _currentWorktreeMode(liveMode);
    if (mode == null) {
      return null;
    }
    return mode == BotCodeWorktreeMode.auto;
  }

  String _workingDirHint(
    BotCodeWorktreeMode? liveMode, {
    required bool isLoadingDetail,
  }) {
    final proj = _selectedProject;
    if (proj == null) {
      return '运行目录：Bot 专属主目录（BotHome），轻量直跑，无需 Git Worktree。';
    }
    if (proj.isGit == false) {
      return '运行目录：项目「${proj.name}」（非 Git 仓库，将直接运行，不支持 Worktree / Checkpoint）。';
    }
    final effective = _resolveEffectiveUseWorktree(liveMode);
    if (effective == true) {
      return '运行目录：项目「${proj.name}」（将创建独立 Git Worktree，支持改动审阅与 Checkpoint）。';
    }
    if (effective == false) {
      return '运行目录：项目「${proj.name}」（将在共享工作区直接运行，不创建 Worktree）。';
    }
    return isLoadingDetail
        ? '运行目录：项目「${proj.name}」（正在读取 Bot 策略，未手动指定时将由主机沿用该 Bot 已保存的 Worktree 策略）。'
        : '运行目录：项目「${proj.name}」（未能读取 Bot 策略，未手动指定时将由主机沿用该 Bot 已保存的 Worktree 策略）。';
  }

  @override
  void dispose() {
    _titleController.dispose();
    _promptController.dispose();
    super.dispose();
  }

  bool get _canSubmit =>
      _titleController.text.trim().isNotEmpty &&
      _promptController.text.trim().isNotEmpty;

  Future<void> _submit() async {
    if (!_canSubmit) {
      return;
    }
    final liveMode = ref
        .read(botsProvider)
        .detailForBot(widget.bot.id)
        ?.codeTaskWorktreeMode;
    final created = await ref
        .read(botsProvider.notifier)
        .createSideTask(
          botId: widget.bot.id,
          title: _titleController.text.trim(),
          prompt: _promptController.text.trim(),
          projectId: _selectedProjectId,
          useWorktree: _resolveEffectiveUseWorktree(liveMode),
        );
    if (created != null && mounted) {
      Navigator.of(context).pop(created);
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final connection = ref.watch(connectionProvider);
    final isCreating = ref.watch(
      botsProvider.select((s) => s.isCreatingTask(widget.bot.id)),
    );
    final liveWorktreeMode = ref.watch(
      botsProvider.select(
        (s) => s.detailForBot(widget.bot.id)?.codeTaskWorktreeMode,
      ),
    );
    final isLoadingDetail = ref.watch(
      botsProvider.select((s) => s.loadingBotIds.contains(widget.bot.id)),
    );
    final errorMessage = ref.watch(botsProvider.select((s) => s.errorMessage));
    final bottomInset = MediaQuery.of(context).viewInsets.bottom;
    final effectiveUseWorktree = _resolveEffectiveUseWorktree(liveWorktreeMode);

    return SingleChildScrollView(
      padding: EdgeInsets.fromLTRB(16, 16, 16, 16 + bottomInset),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Text(
            '新建侧线程 · ${widget.bot.name}',
            style: TextStyle(
              fontSize: 16,
              fontWeight: FontWeight.w600,
              color: c.textPrimary,
            ),
          ),
          if (!connection.isReady) ...<Widget>[
            const SizedBox(height: 10),
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              decoration: BoxDecoration(
                color: c.field,
                borderRadius: BorderRadius.circular(8),
                border: Border.all(color: c.hairline, width: 0.5),
              ),
              child: Text(
                '当前未连接到主机，恢复连接后才能创建侧线程。',
                style: TextStyle(fontSize: 12.5, color: c.textSecondary),
              ),
            ),
          ],
          if (errorMessage != null) ...<Widget>[
            const SizedBox(height: 10),
            _InlineErrorBanner(
              key: const ValueKey<String>('create-side-task-error-banner'),
              message: errorMessage,
              onDismiss: () => ref.read(botsProvider.notifier).clearError(),
            ),
          ],
          const SizedBox(height: 14),
          TextField(
            key: const ValueKey<String>('create-side-task-title-input'),
            controller: _titleController,
            enabled: !isCreating,
            onChanged: (_) => setState(() {}),
            decoration: const InputDecoration(
              labelText: '任务标题',
              hintText: '例如：排查 CI 失败原因',
            ),
          ),
          const SizedBox(height: 10),
          TextField(
            key: const ValueKey<String>('create-side-task-prompt-input'),
            controller: _promptController,
            enabled: !isCreating,
            minLines: 2,
            maxLines: 5,
            onChanged: (_) => setState(() {}),
            decoration: const InputDecoration(
              labelText: '任务说明',
              hintText: '描述要交给该 Bot 并行执行的任务…',
            ),
          ),
          if (widget.projects.isNotEmpty) ...<Widget>[
            const SizedBox(height: 10),
            DropdownButtonFormField<ProjectId?>(
              isExpanded: true,
              initialValue: _selectedProjectId,
              decoration: const InputDecoration(labelText: '关联项目（可选）'),
              items: <DropdownMenuItem<ProjectId?>>[
                const DropdownMenuItem<ProjectId?>(
                  value: null,
                  child: Text(
                    '不绑定项目（使用 Bot 主目录）',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
                for (final project in widget.projects)
                  DropdownMenuItem<ProjectId?>(
                    value: project.id,
                    child: Text(
                      project.isGit == false
                          ? '${project.name}（非 Git）'
                          : project.name,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
              ],
              onChanged: isCreating
                  ? null
                  : (value) {
                      setState(() {
                        _selectedProjectId = value;
                        if (!_canUseWorktree) {
                          _userWorktreeOverride = null;
                        }
                      });
                    },
            ),
            if (_canUseWorktree) ...<Widget>[
              const SizedBox(height: 6),
              if (effectiveUseWorktree != null)
                SwitchListTile.adaptive(
                  contentPadding: EdgeInsets.zero,
                  title: Text(
                    '使用隔离 Git Worktree',
                    style: TextStyle(fontSize: 13.5, color: c.textPrimary),
                  ),
                  value: effectiveUseWorktree,
                  onChanged: isCreating
                      ? null
                      : (val) {
                          setState(() {
                            _userWorktreeOverride = val;
                          });
                        },
                )
              else
                Column(
                  key: const ValueKey<String>(
                    'create-side-task-worktree-policy-pending',
                  ),
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      isLoadingDetail
                          ? '正在同步 Bot 的 Worktree 策略（提交时将沿用已保存策略，也可手动指定）：'
                          : '未能加载 Bot 默认策略（提交时将沿用主机已保存的 Worktree 策略，也可手动指定）：',
                      style: TextStyle(fontSize: 12, color: c.textSecondary),
                    ),
                    const SizedBox(height: 6),
                    Wrap(
                      spacing: 8,
                      runSpacing: 6,
                      children: <Widget>[
                        OutlinedButton(
                          key: const ValueKey<String>(
                            'create-side-task-force-worktree-btn',
                          ),
                          onPressed: isCreating
                              ? null
                              : () => setState(() {
                                    _userWorktreeOverride = true;
                                  }),
                          child: const Text('使用独立 Worktree'),
                        ),
                        OutlinedButton(
                          key: const ValueKey<String>(
                            'create-side-task-force-shared-btn',
                          ),
                          onPressed: isCreating
                              ? null
                              : () => setState(() {
                                    _userWorktreeOverride = false;
                                  }),
                          child: const Text('使用共享工作区'),
                        ),
                      ],
                    ),
                  ],
                ),
            ],
          ],
          const SizedBox(height: 10),
          Container(
            key: const ValueKey<String>('create-side-task-dir-hint'),
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
            decoration: BoxDecoration(
              color: c.field,
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: c.hairline, width: 0.5),
            ),
            child: Text(
              _workingDirHint(
                liveWorktreeMode,
                isLoadingDetail: isLoadingDetail,
              ),
              style: TextStyle(fontSize: 12, color: c.textSecondary, height: 1.4),
            ),
          ),
          const SizedBox(height: 14),
          FilledButton(
            key: const ValueKey<String>('create-side-task-submit-button'),
            onPressed: (connection.isReady && !isCreating && _canSubmit)
                ? _submit
                : null,
            child: Text(isCreating ? '创建中…' : '创建并开始'),
          ),
        ],
      ),
    );
  }
}

class _EstopConfirmDialog extends StatefulWidget {
  const _EstopConfirmDialog({this.hostName});

  final String? hostName;

  @override
  State<_EstopConfirmDialog> createState() => _EstopConfirmDialogState();
}

class _EstopConfirmDialogState extends State<_EstopConfirmDialog> {
  final TextEditingController _controller = TextEditingController();

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final trimmedHost = widget.hostName?.trim();
    final targetLabel = (trimmedHost != null && trimmedHost.isNotEmpty)
        ? '主机「$trimmedHost」上的'
        : '当前主机上的';
    return AlertDialog(
      title: const Text('开启全局急停（ESTOP）？'),
      content: SingleChildScrollView(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Text(
              '开启后，$targetLabel所有 Bot 定时例程与自动后台执行将立即暂停，直至手动解除。',
              style: TextStyle(fontSize: 13.5, color: c.textSecondary),
            ),
            const SizedBox(height: 12),
            TextField(
              key: const ValueKey<String>('bots-estop-reason-input'),
              controller: _controller,
              maxLines: 2,
              decoration: const InputDecoration(
                hintText: '可选：填写急停原因（例如夜间静音）',
                isDense: true,
              ),
            ),
          ],
        ),
      ),
      actions: <Widget>[
        TextButton(
          onPressed: () =>
              Navigator.of(context).pop((confirmed: false, reason: null)),
          child: const Text('取消'),
        ),
        FilledButton(
          key: const ValueKey<String>('bots-estop-confirm-button'),
          style: FilledButton.styleFrom(
            backgroundColor: c.danger,
            foregroundColor: Theme.of(context).colorScheme.onError,
          ),
          onPressed: () {
            final reason = _controller.text.trim();
            Navigator.of(
              context,
            ).pop((confirmed: true, reason: reason.isEmpty ? null : reason));
          },
          child: const Text('确认急停'),
        ),
      ],
    );
  }
}

class _EstopTogglePill extends StatelessWidget {
  const _EstopTogglePill({
    required this.engaged,
    required this.busy,
    required this.onTap,
  });

  final bool engaged;
  final bool busy;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return InkWell(
      key: const ValueKey<String>('bots-estop-button'),
      onTap: busy ? null : onTap,
      borderRadius: BorderRadius.circular(999),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
        decoration: BoxDecoration(
          color: engaged ? c.dangerTint : c.field,
          borderRadius: BorderRadius.circular(999),
          border: Border.all(
            color: engaged ? c.dangerBorder : c.controlBorder,
            width: 0.5,
          ),
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: <Widget>[
            Icon(
              engaged
                  ? Icons.pause_circle_filled_rounded
                  : Icons.stop_circle_outlined,
              size: 14,
              color: engaged ? c.danger : c.textSecondary,
            ),
            const SizedBox(width: 4),
            Text(
              engaged ? '急停中' : 'ESTOP',
              style: TextStyle(
                fontSize: 12,
                fontWeight: FontWeight.w600,
                color: engaged ? c.danger : c.textPrimary,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _EstopBanner extends StatelessWidget {
  const _EstopBanner({
    this.bannerKey = const ValueKey<String>('bots-estop-banner'),
    this.releaseButtonKey = const ValueKey<String>('bots-estop-release-button'),
    this.hostName,
    required this.estop,
    required this.busy,
    required this.onRelease,
  });

  final Key bannerKey;
  final Key releaseButtonKey;
  final String? hostName;
  final BotEstopStatus estop;
  final bool busy;
  final VoidCallback onRelease;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final reason = estop.reason?.trim();
    final title = hostName != null ? '全局急停已开启 · $hostName' : '全局急停已开启';
    return Container(
      key: bannerKey,
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
      decoration: BoxDecoration(
        color: c.dangerTint,
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: c.dangerBorder, width: 0.5),
      ),
      child: Row(
        children: <Widget>[
          Icon(Icons.warning_amber_rounded, size: 18, color: c.danger),
          const SizedBox(width: 10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(
                  title,
                  style: TextStyle(
                    fontSize: 13.5,
                    fontWeight: FontWeight.w600,
                    color: c.danger,
                  ),
                ),
                const SizedBox(height: 2),
                Text(
                  (reason != null && reason.isNotEmpty)
                      ? reason
                      : '所有定时例程与后台自动执行已暂停',
                  style: TextStyle(fontSize: 12, color: c.textSecondary),
                ),
              ],
            ),
          ),
          const SizedBox(width: 8),
          OutlinedButton(
            key: releaseButtonKey,
            style: OutlinedButton.styleFrom(
              foregroundColor: c.danger,
              side: BorderSide(color: c.dangerBorder, width: 0.8),
              minimumSize: const Size(0, 32),
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
              tapTargetSize: MaterialTapTargetSize.shrinkWrap,
            ),
            onPressed: busy ? null : onRelease,
            child: const Text('解除急停', style: TextStyle(fontSize: 12.5)),
          ),
        ],
      ),
    );
  }
}

class _BotPairingRequestCard extends StatelessWidget {
  const _BotPairingRequestCard({
    super.key,
    required this.request,
    required this.bot,
    this.hostName,
    required this.busy,
    required this.now,
    required this.onApprove,
    required this.onReject,
  });

  final BotConnectorPairingSummary request;
  final BotSummary? bot;
  final String? hostName;
  final bool busy;
  final DateTime now;
  final VoidCallback onApprove;
  final VoidCallback onReject;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final header = [
      bot?.name ?? 'Bot',
      _connectorKindLabel(request.kind),
      ?hostName,
    ].join(' · ');

    return Container(
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: c.elevated,
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: c.controlBorder, width: 0.5),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Row(
            children: <Widget>[
              PigcodeStatusDot(
                color: _parseAccentHex(bot?.avatar.accentHex) ?? c.warning,
                size: 7,
              ),
              const SizedBox(width: 7),
              Expanded(
                child: Text(
                  header,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: 12.5,
                    fontWeight: FontWeight.w600,
                    color: c.textPrimary,
                  ),
                ),
              ),
              const SizedBox(width: 8),
              Text(
                formatRelativeTimestamp(request.createdAt, now: now),
                style: TextStyle(fontSize: 11.5, color: c.textMuted),
              ),
            ],
          ),
          const SizedBox(height: 6),
          Text(
            '${request.senderLabel} 请求通过「${request.connectorName}」发起私聊',
            style: TextStyle(fontSize: 13.5, height: 1.4, color: c.textPrimary),
          ),
          const SizedBox(height: 8),
          Container(
            width: double.infinity,
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            decoration: BoxDecoration(
              color: c.codeInset,
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: c.hairline, width: 0.5),
            ),
            child: Row(
              children: <Widget>[
                Text(
                  '8 位配对码',
                  style: TextStyle(fontSize: 12, color: c.textSecondary),
                ),
                const SizedBox(width: 10),
                Expanded(
                  child: SelectableText(
                    request.code,
                    style: TextStyle(
                      fontSize: 16,
                      fontWeight: FontWeight.w700,
                      letterSpacing: 2.2,
                      fontFamily: 'monospace',
                      color: c.textPrimary,
                    ),
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 10),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: <Widget>[
              FilledButton(
                key: ValueKey<String>('bot-pairing-approve-${request.code}'),
                style: FilledButton.styleFrom(
                  backgroundColor: c.primaryBg,
                  foregroundColor: c.primaryFg,
                  minimumSize: const Size(0, 34),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 14,
                    vertical: 7,
                  ),
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: busy ? null : onApprove,
                child: const Text(
                  '批准加入白名单',
                  style: TextStyle(fontSize: 13, fontWeight: FontWeight.w500),
                ),
              ),
              OutlinedButton(
                key: ValueKey<String>('bot-pairing-reject-${request.code}'),
                style: OutlinedButton.styleFrom(
                  foregroundColor: c.textPrimary,
                  side: BorderSide(color: c.controlBorder, width: 0.5),
                  minimumSize: const Size(0, 34),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 14,
                    vertical: 7,
                  ),
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: busy ? null : onReject,
                child: const Text(
                  '拒绝',
                  style: TextStyle(fontSize: 13, fontWeight: FontWeight.w500),
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }
}

class _BotLearningProposalCard extends StatelessWidget {
  const _BotLearningProposalCard({
    super.key,
    required this.proposal,
    required this.bot,
    this.hostName,
    required this.busy,
    required this.now,
    required this.onApprove,
    required this.onReject,
  });

  final BotLearningProposal proposal;
  final BotSummary? bot;
  final String? hostName;
  final bool busy;
  final DateTime now;
  final VoidCallback onApprove;
  final VoidCallback onReject;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final header = [bot?.name ?? 'Bot', ?hostName].join(' · ');
    final targetLabel =
        proposal.skillSlug != null && proposal.skillSlug!.trim().isNotEmpty
        ? '技能：${proposal.skillSlug!.trim()}'
        : proposal.targetDoc;
    final oldText = proposal.oldText?.trim() ?? '';
    final proposedText = proposal.proposedText.trim();
    final skillDesc = proposal.skillDescription?.trim() ?? '';
    final isRemove = proposal.kind == BotLearningKind.memoryRemove;
    final hasRedactedContent =
        containsMobileRedactedContent(proposal.title) ||
        containsMobileRedactedContent(proposal.summary) ||
        containsMobileRedactedContent(oldText) ||
        containsMobileRedactedContent(proposedText) ||
        containsMobileRedactedContent(skillDesc);

    return Container(
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: c.elevated,
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: c.controlBorder, width: 0.5),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Row(
            children: <Widget>[
              PigcodeStatusDot(
                color: _parseAccentHex(bot?.avatar.accentHex) ?? c.warning,
                size: 7,
              ),
              const SizedBox(width: 7),
              Expanded(
                child: Text(
                  header,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: 12.5,
                    fontWeight: FontWeight.w600,
                    color: c.textPrimary,
                  ),
                ),
              ),
              const SizedBox(width: 6),
              _QuietTag(
                label: _learningKindLabel(proposal.kind),
                bg: c.field,
                fg: c.textSecondary,
                border: c.hairline,
              ),
              const SizedBox(width: 6),
              Text(
                formatRelativeTimestamp(proposal.updatedAt, now: now),
                style: TextStyle(fontSize: 11.5, color: c.textMuted),
              ),
            ],
          ),
          const SizedBox(height: 6),
          Text(
            proposal.title,
            style: TextStyle(
              fontSize: 14.5,
              height: 1.35,
              fontWeight: FontWeight.w600,
              color: c.textPrimary,
            ),
          ),
          const SizedBox(height: 3),
          Text(targetLabel, style: TextStyle(fontSize: 12, color: c.textMuted)),
          if (skillDesc.isNotEmpty) ...<Widget>[
            const SizedBox(height: 5),
            Text(
              '技能说明：$skillDesc',
              style: TextStyle(
                fontSize: 12.5,
                height: 1.4,
                color: c.textSecondary,
              ),
            ),
          ],
          if (proposal.summary.trim().isNotEmpty) ...<Widget>[
            const SizedBox(height: 6),
            Text(
              proposal.summary.trim(),
              style: TextStyle(
                fontSize: 13,
                height: 1.42,
                color: c.textSecondary,
              ),
            ),
          ],
          if (oldText.isNotEmpty) ...<Widget>[
            const SizedBox(height: 8),
            Container(
              width: double.infinity,
              padding: const EdgeInsets.all(10),
              decoration: BoxDecoration(
                color: c.dangerTint,
                borderRadius: BorderRadius.circular(8),
                border: Border.all(color: c.dangerBorder, width: 0.5),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Text(
                    '原内容',
                    style: TextStyle(
                      fontSize: 11,
                      fontWeight: FontWeight.w600,
                      color: c.danger,
                    ),
                  ),
                  const SizedBox(height: 3),
                  SelectableText(
                    oldText,
                    style: TextStyle(
                      fontSize: 12.5,
                      height: 1.45,
                      color: c.textBody,
                    ),
                  ),
                ],
              ),
            ),
          ],
          if (proposedText.isNotEmpty) ...<Widget>[
            const SizedBox(height: 8),
            Container(
              width: double.infinity,
              padding: const EdgeInsets.all(10),
              decoration: BoxDecoration(
                color: c.codeInset,
                borderRadius: BorderRadius.circular(8),
                border: Border.all(color: c.hairline, width: 0.5),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Text(
                    '建议写入内容',
                    style: TextStyle(
                      fontSize: 11,
                      fontWeight: FontWeight.w600,
                      color: c.textSecondary,
                    ),
                  ),
                  const SizedBox(height: 3),
                  SelectableText(
                    proposedText,
                    style: TextStyle(
                      fontSize: 12.5,
                      height: 1.45,
                      color: c.textPrimary,
                    ),
                  ),
                ],
              ),
            ),
          ],
          if (hasRedactedContent) ...<Widget>[
            const SizedBox(height: 8),
            Container(
              key: ValueKey<String>(
                'bot-learning-redacted-notice-${proposal.id}',
              ),
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
              decoration: BoxDecoration(
                color: c.warningTint,
                borderRadius: BorderRadius.circular(8),
                border: Border.all(color: c.warningBorder, width: 0.5),
              ),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Icon(Icons.privacy_tip_outlined, size: 14, color: c.warning),
                  const SizedBox(width: 6),
                  Expanded(
                    child: Text(
                      '包含已在手机端脱敏的本机路径，批准写入需在桌面端核对完整内容（手机端仍可拒绝）。',
                      style: TextStyle(
                        fontSize: 12,
                        height: 1.4,
                        color: c.textSecondary,
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ],
          const SizedBox(height: 10),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: <Widget>[
              FilledButton(
                key: ValueKey<String>('bot-learning-approve-${proposal.id}'),
                style: FilledButton.styleFrom(
                  backgroundColor: isRemove ? c.danger : c.primaryBg,
                  foregroundColor: isRemove
                      ? Theme.of(context).colorScheme.onError
                      : c.primaryFg,
                  minimumSize: const Size(0, 34),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 14,
                    vertical: 7,
                  ),
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: busy ? null : onApprove,
                child: Text(
                  isRemove ? '批准移除' : '批准写入',
                  style: const TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w500,
                  ),
                ),
              ),
              OutlinedButton(
                key: ValueKey<String>('bot-learning-reject-${proposal.id}'),
                style: OutlinedButton.styleFrom(
                  foregroundColor: c.textPrimary,
                  side: BorderSide(color: c.controlBorder, width: 0.5),
                  minimumSize: const Size(0, 34),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 14,
                    vertical: 7,
                  ),
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: busy ? null : onReject,
                child: const Text(
                  '拒绝',
                  style: TextStyle(fontSize: 13, fontWeight: FontWeight.w500),
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }
}

class _BotChannelRow extends StatelessWidget {
  const _BotChannelRow({
    required this.channel,
    this.hostName,
    required this.onTap,
  });

  final BotChannelSummary channel;
  final String? hostName;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final preview = channel.lastMessagePreview?.trim();
    final topic = channel.topic.trim();
    final subtitle = (preview != null && preview.isNotEmpty)
        ? preview
        : (topic.isNotEmpty
              ? topic
              : '${channel.memberBotIds.length} 个 Bot 成员');

    return InkWell(
      key: ValueKey<String>('bot-channel-row-${channel.id}'),
      onTap: onTap,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 12),
        child: Row(
          children: <Widget>[
            Container(
              width: 36,
              height: 36,
              alignment: Alignment.center,
              decoration: BoxDecoration(
                color: c.field,
                borderRadius: BorderRadius.circular(10),
                border: Border.all(color: c.hairline, width: 0.5),
              ),
              child: Icon(Icons.tag_rounded, size: 18, color: c.textPrimary),
            ),
            const SizedBox(width: 12),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Row(
                    children: <Widget>[
                      Flexible(
                        child: Text(
                          '#${channel.name}',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontSize: 14.5,
                            fontWeight: FontWeight.w500,
                            color: c.textPrimary,
                          ),
                        ),
                      ),
                      if (hostName != null) ...<Widget>[
                        const SizedBox(width: 6),
                        Flexible(
                          child: Text(
                            '· $hostName',
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(fontSize: 12, color: c.textMuted),
                          ),
                        ),
                      ],
                    ],
                  ),
                  const SizedBox(height: 2),
                  Text(
                    subtitle,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(fontSize: 12.5, color: c.textSecondary),
                  ),
                ],
              ),
            ),
            const SizedBox(width: 8),
            _QuietTag(
              label: '${channel.memberBotIds.length} Bot',
              bg: c.field,
              fg: c.textSecondary,
              border: c.hairline,
            ),
            const SizedBox(width: 4),
            Icon(Icons.chevron_right_rounded, size: 18, color: c.textMuted),
          ],
        ),
      ),
    );
  }
}

class _HostBadgeChip extends StatelessWidget {
  const _HostBadgeChip({required this.hostName, required this.badge});

  final String hostName;
  final ConnectionBadge badge;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
      decoration: BoxDecoration(
        color: c.field,
        borderRadius: BorderRadius.circular(999),
        border: Border.all(color: c.hairline, width: 0.5),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: <Widget>[
          PigcodeStatusDot(
            color: c.connectionDotColor(badge),
            hollow: c.connectionDotHollow(badge),
            size: 6,
          ),
          const SizedBox(width: 5),
          Flexible(
            child: Text(
              hostName,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(
                fontSize: 12,
                fontWeight: FontWeight.w500,
                color: c.textSecondary,
              ),
            ),
          ),
        ],
      ),
    );
  }
}

class _BotAvatarBox extends StatelessWidget {
  const _BotAvatarBox({required this.avatar, required this.size});

  final BotAvatarConfig avatar;
  final double size;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final accent = _parseAccentHex(avatar.accentHex);
    final bg = accent != null ? accent.withValues(alpha: 0.14) : c.field;
    final borderColor = accent != null
        ? accent.withValues(alpha: 0.35)
        : c.hairline;
    final emoji = avatar.emoji?.trim();

    return Container(
      width: size,
      height: size,
      alignment: Alignment.center,
      decoration: BoxDecoration(
        color: bg,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: borderColor, width: 0.5),
      ),
      child: emoji != null && emoji.isNotEmpty
          ? Text(emoji, style: TextStyle(fontSize: size * 0.48))
          : Icon(
              Icons.smart_toy_outlined,
              size: size * 0.52,
              color: accent ?? c.textPrimary,
            ),
    );
  }
}

class _QuietTag extends StatelessWidget {
  const _QuietTag({
    required this.label,
    required this.bg,
    required this.fg,
    required this.border,
  });

  final String label;
  final Color bg;
  final Color fg;
  final Color border;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
      decoration: BoxDecoration(
        color: bg,
        borderRadius: BorderRadius.circular(999),
        border: Border.all(color: border, width: 0.5),
      ),
      child: Text(
        label,
        style: TextStyle(fontSize: 11, fontWeight: FontWeight.w500, color: fg),
      ),
    );
  }
}

class _InlineErrorBanner extends StatelessWidget {
  const _InlineErrorBanner({
    super.key,
    required this.message,
    required this.onDismiss,
  });

  final String message;
  final VoidCallback onDismiss;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 9),
      decoration: BoxDecoration(
        color: c.dangerTint,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: c.dangerBorder, width: 0.5),
      ),
      child: Row(
        children: <Widget>[
          Icon(Icons.error_outline_rounded, size: 16, color: c.danger),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              message,
              style: TextStyle(fontSize: 12.5, color: c.danger),
            ),
          ),
          GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTap: onDismiss,
            child: Padding(
              padding: const EdgeInsets.all(6),
              child: Icon(Icons.close_rounded, size: 16, color: c.danger),
            ),
          ),
        ],
      ),
    );
  }
}

class _NoHostBotsView extends StatelessWidget {
  const _NoHostBotsView({this.onGoHosts});

  final VoidCallback? onGoHosts;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Center(
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 28),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: <Widget>[
            Icon(Icons.smart_toy_outlined, size: 38, color: c.textMuted),
            const SizedBox(height: 14),
            Text(
              '尚未连接任何主机',
              style: TextStyle(
                fontSize: 15,
                fontWeight: FontWeight.w500,
                color: c.textPrimary,
              ),
            ),
            const SizedBox(height: 6),
            Text(
              '配对并连接主机后，即可在此处理 Bot 待办决策与例程。',
              textAlign: TextAlign.center,
              style: TextStyle(
                fontSize: 13,
                height: 1.45,
                color: c.textSecondary,
              ),
            ),
            if (onGoHosts != null) ...<Widget>[
              const SizedBox(height: 18),
              FilledButton(
                key: const ValueKey<String>('bots-go-hosts-button'),
                onPressed: onGoHosts,
                child: const Text('前往主机'),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

Color? _parseAccentHex(String? raw) {
  if (raw == null) {
    return null;
  }
  final cleaned = raw.trim().replaceFirst('#', '');
  if (cleaned.length == 6) {
    final value = int.tryParse(cleaned, radix: 16);
    if (value != null) {
      return Color(0xFF000000 | value);
    }
  } else if (cleaned.length == 8) {
    final value = int.tryParse(cleaned, radix: 16);
    if (value != null) {
      return Color(value);
    }
  }
  return null;
}

String _botTaskStateLabel(BotTaskState state) {
  return switch (state) {
    BotTaskState.running => '运行中',
    BotTaskState.queued => '排队中',
    BotTaskState.idle => '空闲',
    BotTaskState.archived => '已归档',
    BotTaskState.unknown => '未知',
  };
}

String _formatRoutineSchedule(BotRoutineSummary routine) {
  final spec = routine.scheduleSpec?.trim();
  final base = switch (routine.triggerKind) {
    BotRoutineTriggerKind.cron =>
      spec != null && spec.isNotEmpty ? 'Cron · $spec' : '定时计划',
    BotRoutineTriggerKind.interval => _formatIntervalSchedule(spec),
    BotRoutineTriggerKind.once =>
      spec != null && spec.isNotEmpty ? '单次 · $spec' : '单次例程',
    BotRoutineTriggerKind.event => '事件触发',
    BotRoutineTriggerKind.unknown => '例程',
  };
  if (routine.timezone.trim().isNotEmpty) {
    return '$base (${routine.timezone})';
  }
  return base;
}

String _formatIntervalSchedule(String? spec) {
  if (spec == null || spec.isEmpty) {
    return '周期例程';
  }
  final secs = int.tryParse(spec);
  if (secs == null || secs <= 0) {
    return '周期 · $spec';
  }
  if (secs % 3600 == 0) {
    return '每 ${secs ~/ 3600} 小时';
  }
  if (secs % 60 == 0) {
    return '每 ${secs ~/ 60} 分钟';
  }
  return '每 $secs 秒';
}

String _routineRunStatusLabel(BotRoutineRunStatus status) {
  return switch (status) {
    BotRoutineRunStatus.skippedPrecheck => '条件跳过',
    BotRoutineRunStatus.skippedQuota => '配额跳过',
    BotRoutineRunStatus.skippedEstop => '急停跳过',
    BotRoutineRunStatus.running => '执行中',
    BotRoutineRunStatus.quietOk => '静默完成',
    BotRoutineRunStatus.notified => '已提醒',
    BotRoutineRunStatus.failed => '执行失败',
    BotRoutineRunStatus.unknown => '未知',
  };
}

String _learningKindLabel(BotLearningKind kind) {
  return switch (kind) {
    BotLearningKind.memoryAdd => '新增记忆',
    BotLearningKind.memoryReplace => '替换记忆',
    BotLearningKind.memoryRemove => '移除记忆',
    BotLearningKind.skillCreate => '新增技能',
    BotLearningKind.skillUpdate => '更新技能',
    BotLearningKind.unknown => '学习建议',
  };
}

String _connectorKindLabel(BotConnectorKind kind) {
  return switch (kind) {
    BotConnectorKind.webhook => 'Webhook',
    BotConnectorKind.telegram => 'Telegram',
    BotConnectorKind.feishu => '飞书',
    BotConnectorKind.slack => 'Slack',
    BotConnectorKind.discord => 'Discord',
    BotConnectorKind.mcpChannel => 'MCP 频道',
    BotConnectorKind.unknown => '连接器',
  };
}
