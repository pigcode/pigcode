import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/providers.dart';
import 'host_detail_page.dart';
import 'pairing_page.dart';

/// Paired Hosts list displaying live connection / `relay.watch` status dots,
/// revoked device alerts, quick host switching, and entry to pairing.
class HostListPage extends ConsumerWidget {
  const HostListPage({super.key, this.onHostActivated});

  /// Invoked after pairing or selecting an active Host so the parent shell can
  /// jump directly to the Threads tab.
  final VoidCallback? onHostActivated;

  Future<void> _openPairing(BuildContext context) async {
    final paired = await Navigator.of(context).push<HostProfile>(
      MaterialPageRoute<HostProfile>(builder: (_) => const PairingPage()),
    );
    if (paired != null) {
      onHostActivated?.call();
    }
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final profiles = ref.watch(hostProfilesProvider);
    final connection = ref.watch(connectionProvider);
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;

    return Scaffold(
      appBar: AppBar(
        title: const Text('主机'),
        actions: <Widget>[
          TextButton.icon(
            key: const ValueKey<String>('host-list-pair-button'),
            onPressed: () => _openPairing(context),
            icon: const Icon(Icons.qr_code_scanner, size: 18),
            label: const Text('配对主机'),
          ),
          const SizedBox(width: 4),
        ],
      ),
      body: profiles.isLoading && !profiles.initialized
          ? const Center(child: CircularProgressIndicator())
          : ListView(
              padding: const EdgeInsets.all(16),
              children: <Widget>[
                if (connection.revokedNotice != null) ...<Widget>[
                  _RevokedAlertCard(
                    notice: connection.revokedNotice!,
                    onCleanup: () {
                      unawaited(
                        ref
                            .read(connectionProvider.notifier)
                            .removeHostAndCleanup(
                              connection.revokedNotice!.hostId,
                            ),
                      );
                    },
                    onRepair: () => _openPairing(context),
                    onDismiss: () {
                      ref
                          .read(connectionProvider.notifier)
                          .dismissRevokedNotice();
                    },
                  ),
                  const SizedBox(height: 16),
                ],
                if (profiles.hosts.isEmpty)
                  _EmptyHostsView(onPair: () => _openPairing(context))
                else ...<Widget>[
                  Padding(
                    padding: const EdgeInsets.only(bottom: 10),
                    child: Text(
                      '已配对主机（${profiles.hosts.length}）',
                      style: theme.textTheme.labelLarge?.copyWith(
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                  ),
                  for (final host in profiles.hosts) ...<Widget>[
                    _HostCard(
                      host: host,
                      isActive: connection.activeHostId == host.hostId,
                      connection: connection,
                      onSelect: () async {
                        if (host.revoked) {
                          unawaited(
                            Navigator.of(context).push<void>(
                              MaterialPageRoute<void>(
                                builder: (_) =>
                                    HostDetailPage(hostId: host.hostId),
                              ),
                            ),
                          );
                          return;
                        }
                        unawaited(
                          ref
                              .read(connectionProvider.notifier)
                              .connectToHost(host.hostId),
                        );
                        onHostActivated?.call();
                      },
                      onOpenDetail: () {
                        unawaited(
                          Navigator.of(context).push<void>(
                            MaterialPageRoute<void>(
                              builder: (_) =>
                                  HostDetailPage(hostId: host.hostId),
                            ),
                          ),
                        );
                      },
                    ),
                    const SizedBox(height: 10),
                  ],
                ],
              ],
            ),
    );
  }
}

class _HostCard extends StatelessWidget {
  const _HostCard({
    required this.host,
    required this.isActive,
    required this.connection,
    required this.onSelect,
    required this.onOpenDetail,
  });

  final HostProfile host;
  final bool isActive;
  final HostConnectionState connection;
  final VoidCallback onSelect;
  final VoidCallback onOpenDetail;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final relayUpdate = connection.hostRelayStatuses[host.hostId];

    final Color dotColor;
    final String statusText;
    if (host.revoked) {
      dotColor = scheme.error;
      statusText = '已撤销';
    } else if (isActive &&
        connection.linkStatus != SecureLinkStatus.disconnected) {
      dotColor = switch (connection.badge) {
        ConnectionBadge.lan => const Color(0xFF16A34A),
        ConnectionBadge.relay => const Color(0xFF0284C7),
        ConnectionBadge.connecting => const Color(0xFF2563EB),
        ConnectionBadge.awaitingApproval => const Color(0xFFD97706),
        ConnectionBadge.revoked || ConnectionBadge.incompatible => scheme.error,
        ConnectionBadge.offline => scheme.outline,
      };
      statusText = connection.badge.label;
    } else {
      dotColor = relayHostStatusColor(relayUpdate?.state, scheme);
      statusText = relayHostStatusLabel(relayUpdate?.state);
    }

    return Card(
      key: ValueKey<String>('host-card-${host.hostId}'),
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(14),
        side: BorderSide(
          color: host.revoked
              ? scheme.error.withValues(alpha: 0.5)
              : (isActive ? scheme.primary : scheme.outlineVariant),
          width: isActive ? 1.5 : 1,
        ),
      ),
      child: InkWell(
        onTap: onSelect,
        borderRadius: BorderRadius.circular(14),
        child: Padding(
          padding: const EdgeInsets.all(14),
          child: Row(
            children: <Widget>[
              Container(
                width: 10,
                height: 10,
                decoration: BoxDecoration(
                  color: dotColor,
                  shape: BoxShape.circle,
                ),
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
                            host.hostName,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: theme.textTheme.titleSmall?.copyWith(
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                        ),
                        const SizedBox(width: 8),
                        if (isActive && !host.revoked)
                          ConnectionStatusChip(badge: connection.badge)
                        else
                          Text(
                            statusText,
                            style: theme.textTheme.labelSmall?.copyWith(
                              color: dotColor,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                      ],
                    ),
                    const SizedBox(height: 4),
                    Text(
                      '指纹 ${shortFingerprint(host.hostId)} · ${Uri.tryParse(host.relayUrl)?.host ?? host.relayUrl}',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: theme.textTheme.bodySmall?.copyWith(
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                  ],
                ),
              ),
              IconButton(
                key: ValueKey<String>('host-detail-btn-${host.hostId}'),
                tooltip: '主机详情',
                onPressed: onOpenDetail,
                icon: const Icon(Icons.chevron_right),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _RevokedAlertCard extends StatelessWidget {
  const _RevokedAlertCard({
    required this.notice,
    required this.onCleanup,
    required this.onRepair,
    required this.onDismiss,
  });

  final RevokedHostNotice notice;
  final VoidCallback onCleanup;
  final VoidCallback onRepair;
  final VoidCallback onDismiss;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    return Card(
      key: const ValueKey<String>('revoked-host-alert'),
      color: scheme.errorContainer,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(14),
        side: BorderSide(color: scheme.error.withValues(alpha: 0.45)),
      ),
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Row(
              children: <Widget>[
                Icon(Icons.gpp_bad_outlined, color: scheme.onErrorContainer),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    '设备权限已被撤销',
                    style: theme.textTheme.titleSmall?.copyWith(
                      color: scheme.onErrorContainer,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ),
                IconButton(
                  tooltip: '关闭提示',
                  onPressed: onDismiss,
                  icon: Icon(
                    Icons.close,
                    size: 18,
                    color: scheme.onErrorContainer,
                  ),
                ),
              ],
            ),
            const SizedBox(height: 6),
            Text(
              notice.message,
              style: theme.textTheme.bodySmall?.copyWith(
                color: scheme.onErrorContainer,
              ),
            ),
            const SizedBox(height: 10),
            Wrap(
              spacing: 8,
              runSpacing: 8,
              children: <Widget>[
                FilledButton(
                  key: const ValueKey<String>('revoked-cleanup-button'),
                  style: FilledButton.styleFrom(
                    backgroundColor: scheme.error,
                    foregroundColor: scheme.onError,
                  ),
                  onPressed: onCleanup,
                  child: const Text('清理该主机'),
                ),
                OutlinedButton(
                  onPressed: onRepair,
                  child: const Text('重新扫码配对'),
                ),
              ],
            ),
          ],
        ),
      ),
    );
  }
}

class _EmptyHostsView extends StatelessWidget {
  const _EmptyHostsView({required this.onPair});

  final VoidCallback onPair;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 48, horizontal: 16),
      child: Column(
        children: <Widget>[
          Icon(Icons.devices_other_outlined, size: 52, color: scheme.outline),
          const SizedBox(height: 16),
          Text(
            '尚未配对任何主机',
            style: theme.textTheme.titleMedium?.copyWith(
              fontWeight: FontWeight.w600,
            ),
          ),
          const SizedBox(height: 8),
          Text(
            '在运行 Pigcode 的桌面端或无界面主机上发起手机端配对，通过二维码建立 Noise IK 端到端加密通道。',
            textAlign: TextAlign.center,
            style: theme.textTheme.bodyMedium?.copyWith(
              color: scheme.onSurfaceVariant,
            ),
          ),
          const SizedBox(height: 20),
          FilledButton.icon(
            key: const ValueKey<String>('empty-hosts-pair-button'),
            onPressed: onPair,
            icon: const Icon(Icons.qr_code_scanner),
            label: const Text('扫码配对主机'),
          ),
        ],
      ),
    );
  }
}
