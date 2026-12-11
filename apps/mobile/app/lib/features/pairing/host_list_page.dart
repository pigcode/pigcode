import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/providers.dart';
import 'host_detail_page.dart';
import 'pairing_page.dart';

/// Paired Hosts list using Pigcode's ChatGPT-style flat hairline grouping with
/// crisp online/offline/revoked status indicators and zero nested card clutter.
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
    final c = PigcodeColors.of(context);
    final profiles = ref.watch(hostProfilesProvider);
    final connection = ref.watch(connectionProvider);

    return Scaffold(
      backgroundColor: c.canvas,
      appBar: AppBar(
        backgroundColor: c.canvas,
        surfaceTintColor: Colors.transparent,
        elevation: 0,
        scrolledUnderElevation: 0,
        title: Text(
          '主机',
          style: TextStyle(
            fontSize: 17,
            fontWeight: FontWeight.w600,
            color: c.textPrimary,
          ),
        ),
        actions: <Widget>[
          Padding(
            padding: const EdgeInsets.only(right: 12),
            child: OutlinedButton.icon(
              key: const ValueKey<String>('host-list-pair-button'),
              style: OutlinedButton.styleFrom(
                foregroundColor: c.textPrimary,
                side: BorderSide(color: c.controlBorder, width: 0.5),
                shape: const StadiumBorder(),
                padding: const EdgeInsets.symmetric(
                  horizontal: 11,
                  vertical: 5,
                ),
                minimumSize: const Size(0, 30),
                tapTargetSize: MaterialTapTargetSize.shrinkWrap,
              ),
              onPressed: () => _openPairing(context),
              icon: const Icon(Icons.qr_code_scanner_rounded, size: 15),
              label: const Text(
                '配对主机',
                style: TextStyle(fontSize: 12.5, fontWeight: FontWeight.w500),
              ),
            ),
          ),
        ],
      ),
      body: profiles.isLoading && !profiles.initialized
          ? Center(
              child: SizedBox(
                width: 22,
                height: 22,
                child: CircularProgressIndicator(
                  strokeWidth: 2,
                  color: c.textPrimary,
                ),
              ),
            )
          : ListView(
              padding: const EdgeInsets.only(bottom: 32),
              children: <Widget>[
                if (connection.revokedNotice != null)
                  Padding(
                    padding: const EdgeInsets.fromLTRB(16, 14, 16, 4),
                    child: _RevokedAlertBanner(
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
                  ),
                if (profiles.hosts.isEmpty)
                  _EmptyHostsView(onPair: () => _openPairing(context))
                else ...<Widget>[
                  PigcodeSectionHeader(
                    title: '已配对主机（${profiles.hosts.length}）',
                    trailing: Text(
                      '点按切换连接',
                      style: TextStyle(fontSize: 11.5, color: c.textMuted),
                    ),
                  ),
                  for (var i = 0; i < profiles.hosts.length; i++) ...<Widget>[
                    if (i > 0) const PigcodeHairline(indent: 34, endIndent: 16),
                    _HostFlatRow(
                      host: profiles.hosts[i],
                      isActive:
                          connection.activeHostId == profiles.hosts[i].hostId,
                      connection: connection,
                      onSelect: () {
                        final host = profiles.hosts[i];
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
                        final host = profiles.hosts[i];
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
                  ],
                  const PigcodeHairline(indent: 16, endIndent: 16),
                  Padding(
                    padding: const EdgeInsets.fromLTRB(16, 12, 16, 0),
                    child: Text(
                      '手机端仅通过端到端加密通道连接已配对主机，中继只透传加密帧、不可见会话或文件明文。',
                      style: TextStyle(
                        fontSize: 12,
                        height: 1.5,
                        color: c.textMuted,
                      ),
                    ),
                  ),
                ],
              ],
            ),
    );
  }
}

class _HostFlatRow extends StatelessWidget {
  const _HostFlatRow({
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
    final c = PigcodeColors.of(context);
    final scheme = Theme.of(context).colorScheme;
    final relayUpdate = connection.hostRelayStatuses[host.hostId];

    final Color dotColor;
    final bool dotHollow;
    final String statusText;
    final bool isOfflineStyle;

    if (host.revoked) {
      dotColor = c.danger;
      dotHollow = false;
      statusText = '已撤销';
      isOfflineStyle = true;
    } else if (isActive &&
        connection.linkStatus != SecureLinkStatus.disconnected) {
      dotColor = c.connectionDotColor(connection.badge);
      dotHollow = c.connectionDotHollow(connection.badge);
      statusText = connection.badge.label;
      isOfflineStyle = false;
    } else {
      dotColor = relayHostStatusColor(relayUpdate?.state, scheme);
      dotHollow = relayHostStatusDotHollow(relayUpdate?.state);
      statusText = relayHostStatusLabel(relayUpdate?.state);
      isOfflineStyle = relayUpdate?.state != RelayHostStatusState.online;
    }

    final relayHost = Uri.tryParse(host.relayUrl)?.host;
    final relayLabel = (relayHost != null && relayHost.isNotEmpty)
        ? relayHost
        : host.relayUrl;

    return Material(
      key: ValueKey<String>('host-card-${host.hostId}'),
      color: isActive ? c.selected : Colors.transparent,
      child: InkWell(
        onTap: onSelect,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(16, 13, 8, 13),
          child: Row(
            children: <Widget>[
              PigcodeStatusDot(color: dotColor, hollow: dotHollow, size: 6),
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
                            style: TextStyle(
                              fontSize: 15,
                              height: 1.35,
                              fontWeight: isActive
                                  ? FontWeight.w600
                                  : FontWeight.w500,
                              color: isOfflineStyle
                                  ? c.textSecondary
                                  : c.textPrimary,
                            ),
                          ),
                        ),
                        const SizedBox(width: 8),
                        Text(
                          statusText,
                          style: TextStyle(
                            fontSize: 12,
                            fontWeight: FontWeight.w500,
                            color: host.revoked
                                ? c.danger
                                : (dotHollow ? c.textMuted : dotColor),
                          ),
                        ),
                      ],
                    ),
                    const SizedBox(height: 3),
                    Text(
                      '指纹 ${shortFingerprint(host.hostId)} · $relayLabel',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(fontSize: 12, color: c.textMuted),
                    ),
                  ],
                ),
              ),
              IconButton(
                key: ValueKey<String>('host-detail-btn-${host.hostId}'),
                tooltip: '主机详情',
                visualDensity: VisualDensity.compact,
                onPressed: onOpenDetail,
                icon: Icon(
                  Icons.chevron_right_rounded,
                  size: 20,
                  color: c.textMuted,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _RevokedAlertBanner extends StatelessWidget {
  const _RevokedAlertBanner({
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
    final c = PigcodeColors.of(context);
    return Container(
      key: const ValueKey<String>('revoked-host-alert'),
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: c.dangerTint,
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: c.dangerBorder, width: 0.5),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Row(
            children: <Widget>[
              Icon(Icons.gpp_bad_outlined, size: 17, color: c.danger),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  '设备权限已被撤销',
                  style: TextStyle(
                    fontSize: 14,
                    fontWeight: FontWeight.w600,
                    color: c.danger,
                  ),
                ),
              ),
              IconButton(
                tooltip: '关闭提示',
                visualDensity: VisualDensity.compact,
                constraints: const BoxConstraints(minWidth: 28, minHeight: 28),
                padding: EdgeInsets.zero,
                onPressed: onDismiss,
                icon: Icon(Icons.close_rounded, size: 16, color: c.danger),
              ),
            ],
          ),
          const SizedBox(height: 5),
          Text(
            notice.message,
            style: TextStyle(
              fontSize: 12.5,
              height: 1.45,
              color: c.textPrimary,
            ),
          ),
          const SizedBox(height: 12),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: <Widget>[
              FilledButton(
                key: const ValueKey<String>('revoked-cleanup-button'),
                style: FilledButton.styleFrom(
                  backgroundColor: c.danger,
                  foregroundColor: Colors.white,
                  shape: const StadiumBorder(),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 14,
                    vertical: 7,
                  ),
                  minimumSize: const Size(0, 32),
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: onCleanup,
                child: const Text('清理该主机', style: TextStyle(fontSize: 12.5)),
              ),
              OutlinedButton(
                style: OutlinedButton.styleFrom(
                  foregroundColor: c.textPrimary,
                  side: BorderSide(color: c.controlBorder, width: 0.5),
                  shape: const StadiumBorder(),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 14,
                    vertical: 7,
                  ),
                  minimumSize: const Size(0, 32),
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: onRepair,
                child: const Text('重新扫码配对', style: TextStyle(fontSize: 12.5)),
              ),
            ],
          ),
        ],
      ),
    );
  }
}

class _EmptyHostsView extends StatelessWidget {
  const _EmptyHostsView({required this.onPair});

  final VoidCallback onPair;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 72, horizontal: 32),
      child: Column(
        children: <Widget>[
          Icon(Icons.dns_outlined, size: 38, color: c.textMuted),
          const SizedBox(height: 14),
          Text(
            '尚未配对任何主机',
            style: TextStyle(
              fontSize: 16,
              fontWeight: FontWeight.w500,
              color: c.textPrimary,
            ),
          ),
          const SizedBox(height: 8),
          Text(
            '在桌面端或远程主机上发起手机端配对，可通过扫描二维码或粘贴配对 JSON 建立 Noise IK 端到端加密通道。',
            textAlign: TextAlign.center,
            style: TextStyle(
              fontSize: 13.5,
              height: 1.5,
              color: c.textSecondary,
            ),
          ),
          const SizedBox(height: 22),
          FilledButton.icon(
            key: const ValueKey<String>('empty-hosts-pair-button'),
            onPressed: onPair,
            icon: const Icon(Icons.phonelink_setup_rounded, size: 17),
            label: const Text('配对主机（扫码 / JSON）'),
          ),
        ],
      ),
    );
  }
}
