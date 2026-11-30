import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/providers.dart';
import 'pairing_page.dart';

/// Host details & settings screen displaying channel state, relay configuration,
/// revoke/remove actions, and D4 reserved extension slots (terminal & APNs).
class HostDetailPage extends ConsumerWidget {
  const HostDetailPage({super.key, required this.hostId});

  final HostId hostId;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final profiles = ref.watch(hostProfilesProvider);
    final connection = ref.watch(connectionProvider);
    final host = profiles.findById(hostId);

    if (host == null) {
      return Scaffold(
        appBar: AppBar(title: const Text('主机详情')),
        body: const Center(child: Text('该主机记录已移除。')),
      );
    }

    final isActive = connection.activeHostId == host.hostId;
    final relayStatus = connection.hostRelayStatuses[host.hostId];
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;

    return Scaffold(
      appBar: AppBar(title: Text(host.hostName)),
      body: ListView(
        padding: const EdgeInsets.all(16),
        children: <Widget>[
          if (host.revoked) ...<Widget>[
            Card(
              color: scheme.errorContainer,
              child: Padding(
                padding: const EdgeInsets.all(14),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Row(
                      children: <Widget>[
                        Icon(
                          Icons.block_outlined,
                          color: scheme.onErrorContainer,
                        ),
                        const SizedBox(width: 8),
                        Text(
                          '此设备权限已被主机撤销',
                          style: theme.textTheme.titleSmall?.copyWith(
                            color: scheme.onErrorContainer,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                      ],
                    ),
                    const SizedBox(height: 6),
                    Text(
                      '主机不再信任当前手机端连接。你可以移除该主机记录，或重新扫码配对恢复访问。',
                      style: theme.textTheme.bodySmall?.copyWith(
                        color: scheme.onErrorContainer,
                      ),
                    ),
                    const SizedBox(height: 10),
                    Wrap(
                      spacing: 8,
                      children: <Widget>[
                        FilledButton(
                          onPressed: () {
                            unawaited(
                              Navigator.of(context).push<HostProfile>(
                                MaterialPageRoute<HostProfile>(
                                  builder: (_) => const PairingPage(),
                                ),
                              ),
                            );
                          },
                          child: const Text('重新配对'),
                        ),
                        OutlinedButton(
                          onPressed: () =>
                              _confirmRemoveHost(context, ref, host),
                          child: const Text('移除主机'),
                        ),
                      ],
                    ),
                  ],
                ),
              ),
            ),
            const SizedBox(height: 16),
          ],
          Card(
            child: Padding(
              padding: const EdgeInsets.all(16),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Row(
                    children: <Widget>[
                      Text(
                        '连接状态',
                        style: theme.textTheme.titleSmall?.copyWith(
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      const Spacer(),
                      if (isActive)
                        ConnectionStatusChip(badge: connection.badge)
                      else
                        Text(
                          relayHostStatusLabel(relayStatus?.state),
                          style: theme.textTheme.labelMedium?.copyWith(
                            color: relayHostStatusColor(
                              relayStatus?.state,
                              scheme,
                            ),
                          ),
                        ),
                    ],
                  ),
                  const Divider(height: 24),
                  _MetaRow(label: '主机指纹', value: shortFingerprint(host.hostId)),
                  _MetaRow(label: '中继地址', value: host.relayUrl),
                  if (host.deviceId != null)
                    _MetaRow(
                      label: '本机设备 ID',
                      value: shortFingerprint(host.deviceId!),
                    ),
                  if (isActive && connection.welcome != null) ...<Widget>[
                    _MetaRow(
                      label: '协议版本',
                      value: 'v${connection.welcome!.version}',
                    ),
                    _MetaRow(
                      label: '主机运行时',
                      value: connection.welcome!.runtime,
                    ),
                  ],
                  if (host.lanAddresses.isNotEmpty)
                    _MetaRow(
                      label: '局域网候选地址',
                      value: host.lanAddresses.join('\n'),
                    ),
                  const SizedBox(height: 14),
                  Wrap(
                    spacing: 8,
                    runSpacing: 8,
                    children: <Widget>[
                      if (!host.revoked && (!isActive || !connection.isReady))
                        FilledButton.icon(
                          onPressed: () {
                            unawaited(
                              ref
                                  .read(connectionProvider.notifier)
                                  .connectToHost(host.hostId),
                            );
                          },
                          icon: const Icon(Icons.link),
                          label: const Text('连接主机'),
                        ),
                      if (isActive &&
                          connection.isReady &&
                          connection.activeChannel == TransportChannel.relay &&
                          host.lanAddresses.isNotEmpty)
                        FilledButton.tonalIcon(
                          onPressed: () async {
                            final switched = await ref
                                .read(connectionProvider.notifier)
                                .tryUpgradeToLan();
                            if (!context.mounted) {
                              return;
                            }
                            ScaffoldMessenger.of(context).showSnackBar(
                              SnackBar(
                                content: Text(
                                  switched
                                      ? '已无感切换至局域网直连（LAN）'
                                      : '当前局域网不可达，保持中继加密连接',
                                ),
                              ),
                            );
                          },
                          icon: const Icon(Icons.wifi),
                          label: const Text('尝试局域网直连'),
                        ),
                      if (isActive && connection.isReady)
                        OutlinedButton.icon(
                          onPressed: () {
                            unawaited(
                              ref
                                  .read(connectionProvider.notifier)
                                  .disconnect(),
                            );
                          },
                          icon: const Icon(Icons.link_off),
                          label: const Text('断开连接'),
                        ),
                      OutlinedButton.icon(
                        key: const ValueKey<String>(
                          'host-detail-update-relay-button',
                        ),
                        onPressed: () {
                          unawaited(
                            Navigator.of(context).push<HostProfile>(
                              MaterialPageRoute<HostProfile>(
                                builder: (_) => PairingPage(
                                  updateHostId: host.hostId,
                                  updateHostName: host.hostName,
                                ),
                              ),
                            ),
                          );
                        },
                        icon: const Icon(Icons.sync_alt),
                        label: const Text('更新中继配置'),
                      ),
                    ],
                  ),
                ],
              ),
            ),
          ),
          const SizedBox(height: 16),
          // D4 reserved extension slots (NO terminal or APNs implementation in M1).
          Card(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Padding(
                  padding: const EdgeInsets.fromLTRB(16, 14, 16, 4),
                  child: Text(
                    '后续能力预留（M2+ 扩展位）',
                    style: theme.textTheme.titleSmall?.copyWith(
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ),
                ListTile(
                  leading: Icon(
                    Icons.terminal_outlined,
                    color: scheme.onSurfaceVariant,
                  ),
                  title: const Text('远程终端'),
                  subtitle: const Text(
                    '协议已预留 terminal 扩展命名空间，M1 最小闭环暂不提供终端桥接。',
                  ),
                  trailing: const Chip(label: Text('预留')),
                  enabled: false,
                ),
                const Divider(height: 1),
                ListTile(
                  leading: Icon(
                    Icons.notifications_none_outlined,
                    color: scheme.onSurfaceVariant,
                  ),
                  title: const Text('离线推送提醒（APNs）'),
                  subtitle: const Text(
                    '中继协议已预留 push.apns 扩展位，M1 暂不启用离线推送，仅在线状态实时提醒。',
                  ),
                  trailing: const Chip(label: Text('预留')),
                  enabled: false,
                ),
              ],
            ),
          ),
          const SizedBox(height: 20),
          OutlinedButton.icon(
            key: const ValueKey<String>('host-detail-remove-button'),
            style: OutlinedButton.styleFrom(
              foregroundColor: scheme.error,
              side: BorderSide(color: scheme.error.withValues(alpha: 0.5)),
            ),
            onPressed: () => _confirmRemoveHost(context, ref, host),
            icon: const Icon(Icons.delete_outline),
            label: const Text('移除此主机并清理本地凭据'),
          ),
        ],
      ),
    );
  }

  Future<void> _confirmRemoveHost(
    BuildContext context,
    WidgetRef ref,
    HostProfile host,
  ) async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: const Text('移除已配对主机？'),
        content: Text('将从本机安全存储中删除「${host.hostName}」的中继令牌与主机记录。如需再次连接需重新配对。'),
        actions: <Widget>[
          TextButton(
            onPressed: () => Navigator.of(dialogContext).pop(false),
            child: const Text('取消'),
          ),
          FilledButton(
            style: FilledButton.styleFrom(
              backgroundColor: Theme.of(dialogContext).colorScheme.error,
              foregroundColor: Theme.of(dialogContext).colorScheme.onError,
            ),
            onPressed: () => Navigator.of(dialogContext).pop(true),
            child: const Text('确认移除'),
          ),
        ],
      ),
    );
    if (confirmed == true) {
      await ref
          .read(connectionProvider.notifier)
          .removeHostAndCleanup(host.hostId);
      if (context.mounted) {
        Navigator.of(context).pop();
      }
    }
  }
}

class _MetaRow extends StatelessWidget {
  const _MetaRow({required this.label, required this.value});

  final String label;
  final String value;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return Padding(
      padding: const EdgeInsets.only(bottom: 10),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          SizedBox(
            width: 96,
            child: Text(
              label,
              style: theme.textTheme.bodySmall?.copyWith(
                color: theme.colorScheme.onSurfaceVariant,
              ),
            ),
          ),
          Expanded(
            child: SelectableText(
              value,
              style: theme.textTheme.bodySmall?.copyWith(
                fontFamily: 'monospace',
              ),
            ),
          ),
        ],
      ),
    );
  }
}
