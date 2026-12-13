import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/providers.dart';
import '../terminal/terminal_page.dart';
import 'pairing_page.dart';

/// Host detail & settings screen built with ChatGPT-style flat hairline
/// grouped sections (zero nested cards).
class HostDetailPage extends ConsumerWidget {
  const HostDetailPage({super.key, required this.hostId});

  final HostId hostId;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final c = PigcodeColors.of(context);
    final scheme = Theme.of(context).colorScheme;
    final profiles = ref.watch(hostProfilesProvider);
    final connection = ref.watch(connectionProvider);
    final pushState = ref.watch(pushProvider);
    final sidebar = ref.watch(sidebarProvider);
    final host = profiles.findById(hostId);

    if (host == null) {
      return Scaffold(
        backgroundColor: c.canvas,
        appBar: AppBar(title: const Text('主机详情')),
        body: Center(
          child: Text(
            '该主机记录已移除',
            style: TextStyle(fontSize: 14, color: c.textMuted),
          ),
        ),
      );
    }

    final isActive = connection.activeHostId == host.hostId;
    final relayStatus = connection.hostRelayStatuses[host.hostId];
    final relayDotColor = relayHostStatusColor(relayStatus?.state, scheme);
    final relayHollow = relayHostStatusDotHollow(relayStatus?.state);

    return Scaffold(
      backgroundColor: c.canvas,
      appBar: AppBar(
        backgroundColor: c.canvas,
        surfaceTintColor: Colors.transparent,
        elevation: 0,
        scrolledUnderElevation: 0,
        title: Text(
          host.hostName,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
        ),
      ),
      body: ListView(
        padding: const EdgeInsets.only(bottom: 40),
        children: <Widget>[
          if (host.revoked)
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 14, 16, 4),
              child: Container(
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
                        Icon(Icons.block_outlined, size: 17, color: c.danger),
                        const SizedBox(width: 8),
                        Expanded(
                          child: Text(
                            '此设备权限已被主机撤销',
                            style: TextStyle(
                              fontSize: 14,
                              fontWeight: FontWeight.w600,
                              color: c.danger,
                            ),
                          ),
                        ),
                      ],
                    ),
                    const SizedBox(height: 6),
                    Text(
                      '主机不再信任当前手机端连接。你可以移除该主机记录，或重新扫码配对恢复访问。',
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

          // Section 1: Connection & Relay
          PigcodeSectionHeader(
            title: '连接与中继',
            trailing: isActive
                ? ConnectionStatusChip(
                    badge: connection.badge,
                    showBorder: false,
                  )
                : Row(
                    mainAxisSize: MainAxisSize.min,
                    children: <Widget>[
                      PigcodeStatusDot(
                        color: relayDotColor,
                        hollow: relayHollow,
                        size: 6,
                      ),
                      const SizedBox(width: 6),
                      Text(
                        relayHostStatusLabel(relayStatus?.state),
                        style: TextStyle(fontSize: 12, color: c.textSecondary),
                      ),
                    ],
                  ),
          ),
          _FlatMetaRow(
            label: '主机指纹',
            value: shortFingerprint(host.hostId),
            copyValue: host.hostId,
          ),
          const PigcodeHairline(indent: 16, endIndent: 16),
          _FlatMetaRow(
            label: '中继地址',
            subtitle: '仅透传端到端加密帧，不可见明文',
            value: host.relayUrl,
          ),
          if (host.deviceId != null) ...<Widget>[
            const PigcodeHairline(indent: 16, endIndent: 16),
            _FlatMetaRow(
              label: '本机设备 ID',
              value: shortFingerprint(host.deviceId!),
              copyValue: host.deviceId,
            ),
          ],
          if (isActive && connection.welcome != null) ...<Widget>[
            const PigcodeHairline(indent: 16, endIndent: 16),
            _FlatMetaRow(
              label: '协议版本',
              value: 'v${connection.welcome!.version}',
            ),
            const PigcodeHairline(indent: 16, endIndent: 16),
            _FlatMetaRow(label: '主机运行时', value: connection.welcome!.runtime),
          ],
          if (host.lanAddresses.isNotEmpty) ...<Widget>[
            const PigcodeHairline(indent: 16, endIndent: 16),
            _FlatMetaRow(label: '局域网地址', value: host.lanAddresses.join('\n')),
          ],
          const PigcodeHairline(indent: 16, endIndent: 16),
          Padding(
            padding: const EdgeInsets.fromLTRB(16, 14, 16, 6),
            child: Wrap(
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
                    icon: const Icon(Icons.link_rounded, size: 16),
                    label: const Text('连接主机'),
                  ),
                if (isActive &&
                    connection.isReady &&
                    connection.activeChannel == TransportChannel.relay &&
                    host.lanAddresses.isNotEmpty)
                  OutlinedButton.icon(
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
                            switched ? '已无感切换至局域网直连（LAN）' : '当前局域网不可达，保持中继加密连接',
                          ),
                        ),
                      );
                    },
                    icon: const Icon(Icons.wifi_rounded, size: 16),
                    label: const Text('尝试局域网直连'),
                  ),
                if (isActive && connection.isReady)
                  OutlinedButton.icon(
                    onPressed: () {
                      unawaited(
                        ref.read(connectionProvider.notifier).disconnect(),
                      );
                    },
                    icon: const Icon(Icons.link_off_rounded, size: 16),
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
                  icon: const Icon(Icons.sync_alt_rounded, size: 16),
                  label: const Text('更新中继配置'),
                ),
              ],
            ),
          ),

          // Section 2: Remote Terminal & APNs Offline Push
          const PigcodeSectionHeader(
            title: '远程终端与推送',
            padding: EdgeInsets.fromLTRB(16, 24, 16, 0),
          ),
          _RemoteTerminalActionRow(
            enabled:
                !host.revoked &&
                isActive &&
                connection.isReady &&
                (connection.hostStatus == null ||
                    connection.hostStatus!.remoteTerminalEnabled),
            isConnectedToHost: isActive && connection.isReady,
            hostSupported:
                connection.hostStatus == null ||
                connection.hostStatus!.remoteTerminalEnabled,
            onTap: () {
              final initialProjectId =
                  sidebar.selectedProjectId ??
                  (sidebar.activeProjects.isNotEmpty
                      ? sidebar.activeProjects.first.id
                      : null);
              unawaited(
                Navigator.of(context).push<void>(
                  MaterialPageRoute<void>(
                    builder: (_) =>
                        TerminalPage(initialProjectId: initialProjectId),
                  ),
                ),
              );
            },
          ),
          const PigcodeHairline(indent: 16, endIndent: 16),
          _ApnsPushSection(
            host: host,
            isConnectedToHost: isActive && connection.isReady,
            hostStatus: isActive ? connection.hostStatus : null,
            pushState: pushState,
            onToggleEnabled: (next) {
              unawaited(
                ref
                    .read(pushProvider.notifier)
                    .setHostPushEnabled(host.hostId, next),
              );
            },
            onUpdatePreferences:
                ({
                  bool? notifyApprovals,
                  bool? notifyRunCompleted,
                  bool? notifyRunFailed,
                }) {
                  unawaited(
                    ref
                        .read(pushProvider.notifier)
                        .updateHostPreferences(
                          host.hostId,
                          notifyApprovals: notifyApprovals,
                          notifyRunCompleted: notifyRunCompleted,
                          notifyRunFailed: notifyRunFailed,
                        ),
                  );
                },
          ),
          const PigcodeHairline(indent: 16, endIndent: 16),

          // Section 3: Remove host
          const PigcodeSectionHeader(
            title: '设备凭据',
            padding: EdgeInsets.fromLTRB(16, 24, 16, 0),
          ),
          InkWell(
            key: const ValueKey<String>('host-detail-remove-button'),
            onTap: () => _confirmRemoveHost(context, ref, host),
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 14),
              child: Row(
                children: <Widget>[
                  Icon(Icons.delete_outline_rounded, size: 18, color: c.danger),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: <Widget>[
                        Text(
                          '移除此主机并清理本地凭据',
                          style: TextStyle(
                            fontSize: 14,
                            fontWeight: FontWeight.w500,
                            color: c.danger,
                          ),
                        ),
                        const SizedBox(height: 2),
                        Text(
                          '删除本地保存的中继令牌与主机记录，重新连接需再次配对',
                          style: TextStyle(fontSize: 12, color: c.textMuted),
                        ),
                      ],
                    ),
                  ),
                ],
              ),
            ),
          ),
          const PigcodeHairline(indent: 16, endIndent: 16),
        ],
      ),
    );
  }

  Future<void> _confirmRemoveHost(
    BuildContext context,
    WidgetRef ref,
    HostProfile host,
  ) async {
    final c = PigcodeColors.of(context);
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
              backgroundColor: c.danger,
              foregroundColor: Colors.white,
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

class _FlatMetaRow extends StatelessWidget {
  const _FlatMetaRow({
    required this.label,
    required this.value,
    this.subtitle,
    this.copyValue,
  });

  final String label;
  final String? subtitle;
  final String value;
  final String? copyValue;

  Future<void> _copy(BuildContext context) async {
    var message = '已复制到剪贴板';
    try {
      await Clipboard.setData(ClipboardData(text: copyValue!));
    } on PlatformException {
      message = '复制失败，请稍后重试。';
    }
    if (context.mounted) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(message), duration: const Duration(seconds: 1)),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final heading = Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          label,
          style: TextStyle(
            fontSize: 13.5,
            fontWeight: FontWeight.w500,
            color: c.textPrimary,
          ),
        ),
        if (subtitle != null) ...[
          const SizedBox(height: 2),
          Text(
            subtitle!,
            style: TextStyle(fontSize: 11, height: 1.35, color: c.textMuted),
          ),
        ],
      ],
    );
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 12),
      child: LayoutBuilder(
        builder: (context, constraints) {
          // Preserve room for the fingerprint and its copy action. At larger
          // scales, give the value the full line instead of wrapping the label.
          final labelWidth = MediaQuery.textScalerOf(context).scale(13.5) * 8;
          final stacked = constraints.maxWidth < labelWidth * 3;
          final content = Row(
            children: [
              Expanded(
                child: SelectableText(
                  value,
                  textAlign: stacked ? TextAlign.start : TextAlign.end,
                  style: TextStyle(
                    fontSize: 13,
                    height: 1.4,
                    color: c.textSecondary,
                  ),
                ),
              ),
              if (copyValue != null)
                IconButton(
                  tooltip: '复制$label',
                  icon: Icon(Icons.copy_rounded, size: 16, color: c.textMuted),
                  visualDensity: VisualDensity.compact,
                  onPressed: () => unawaited(_copy(context)),
                ),
            ],
          );
          if (stacked) {
            return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [heading, const SizedBox(height: 4), content],
            );
          }
          return Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              SizedBox(width: labelWidth, child: heading),
              const SizedBox(width: 12),
              Expanded(child: content),
            ],
          );
        },
      ),
    );
  }
}

class _RemoteTerminalActionRow extends StatelessWidget {
  const _RemoteTerminalActionRow({
    required this.enabled,
    required this.isConnectedToHost,
    required this.hostSupported,
    required this.onTap,
  });

  final bool enabled;
  final bool isConnectedToHost;
  final bool hostSupported;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final String subtitle;
    final String badgeLabel;
    if (!isConnectedToHost) {
      subtitle = '连接此主机后可直接打开项目远程 Shell 终端。';
      badgeLabel = '需连接';
    } else if (!hostSupported) {
      subtitle = '当前主机未启用远程终端能力。';
      badgeLabel = '未启用';
    } else {
      subtitle = '按主机项目与 Worktree 隔离打开加密 PTY 终端。';
      badgeLabel = '可用';
    }

    return InkWell(
      key: const ValueKey<String>('host-detail-terminal-row'),
      onTap: enabled ? onTap : null,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 13),
        child: Row(
          children: <Widget>[
            Icon(
              Icons.terminal_rounded,
              size: 18,
              color: enabled ? c.textPrimary : c.textMuted,
            ),
            const SizedBox(width: 12),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Text(
                    '远程终端',
                    style: TextStyle(
                      fontSize: 14,
                      fontWeight: FontWeight.w500,
                      color: enabled ? c.textPrimary : c.textSecondary,
                    ),
                  ),
                  const SizedBox(height: 2),
                  Text(
                    subtitle,
                    style: TextStyle(
                      fontSize: 12,
                      height: 1.4,
                      color: c.textMuted,
                    ),
                  ),
                ],
              ),
            ),
            const SizedBox(width: 10),
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
              decoration: BoxDecoration(
                color: c.field,
                borderRadius: BorderRadius.circular(999),
                border: Border.all(color: c.hairline, width: 0.5),
              ),
              child: Text(
                badgeLabel,
                style: TextStyle(
                  fontSize: 11,
                  color: enabled ? c.textSecondary : c.textMuted,
                ),
              ),
            ),
            if (enabled) ...<Widget>[
              const SizedBox(width: 4),
              Icon(Icons.chevron_right_rounded, size: 18, color: c.textMuted),
            ],
          ],
        ),
      ),
    );
  }
}

class _ApnsPushSection extends StatelessWidget {
  const _ApnsPushSection({
    required this.host,
    required this.isConnectedToHost,
    required this.hostStatus,
    required this.pushState,
    required this.onToggleEnabled,
    required this.onUpdatePreferences,
  });

  final HostProfile host;
  final bool isConnectedToHost;
  final HostStatusResult? hostStatus;
  final PushState pushState;
  final ValueChanged<bool> onToggleEnabled;
  final void Function({
    bool? notifyApprovals,
    bool? notifyRunCompleted,
    bool? notifyRunFailed,
  })
  onUpdatePreferences;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final prefs = pushState.preferencesFor(host.hostId);
    final isBusy = pushState.isBusy(host.hostId);
    final apnsEnabled = hostStatus?.apnsEnabled == true;
    final envs = hostStatus?.apnsEnvironments ?? const <RelayApnsEnvironment>[];
    final envLabel = envs
        .where((e) => e != RelayApnsEnvironment.unknown)
        .map((e) => e.wireValue)
        .join(' / ');

    final String availabilityText;
    if (!isConnectedToHost) {
      availabilityText = '连接主机后自动同步中继 APNs 状态并注册令牌。';
    } else if (apnsEnabled) {
      availabilityText = envLabel.isNotEmpty
          ? '中继 APNs 已就绪（$envLabel），仅在离线时发送隐私摘要提醒。'
          : '中继 APNs 已就绪，仅在离线时发送隐私摘要提醒。';
    } else {
      availabilityText = '当前中继尚未开启 APNs 推送，可先保存偏好待中继启用后生效。';
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Padding(
          padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 12),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.center,
            children: <Widget>[
              Icon(
                Icons.notifications_none_rounded,
                size: 18,
                color: host.revoked ? c.textMuted : c.textPrimary,
              ),
              const SizedBox(width: 12),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Wrap(
                      crossAxisAlignment: WrapCrossAlignment.center,
                      spacing: 8,
                      runSpacing: 2,
                      children: <Widget>[
                        Text(
                          '离线推送提醒（APNs）',
                          style: TextStyle(
                            fontSize: 14,
                            fontWeight: FontWeight.w500,
                            color: host.revoked ? c.textMuted : c.textPrimary,
                          ),
                        ),
                        if (isConnectedToHost)
                          Row(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              PigcodeStatusDot(
                                color: apnsEnabled ? c.success : c.textMuted,
                                hollow: !apnsEnabled,
                                size: 5.5,
                              ),
                              const SizedBox(width: 4),
                              Flexible(
                                child: Text(
                                  apnsEnabled ? '中继可用' : '中继未启用',
                                  style: TextStyle(
                                    fontSize: 11,
                                    color: apnsEnabled
                                        ? c.success
                                        : c.textMuted,
                                  ),
                                ),
                              ),
                            ],
                          ),
                      ],
                    ),
                    const SizedBox(height: 2),
                    Text(
                      availabilityText,
                      style: TextStyle(
                        fontSize: 12,
                        height: 1.4,
                        color: c.textMuted,
                      ),
                    ),
                  ],
                ),
              ),
              const SizedBox(width: 10),
              if (isBusy)
                SizedBox(
                  width: 18,
                  height: 18,
                  child: CircularProgressIndicator(
                    strokeWidth: 1.8,
                    color: c.textPrimary,
                  ),
                )
              else
                Switch(
                  key: const ValueKey<String>('host-detail-apns-enable-switch'),
                  value: prefs.enabled,
                  onChanged: host.revoked ? null : onToggleEnabled,
                  materialTapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
            ],
          ),
        ),
        if (prefs.enabled) ...<Widget>[
          const PigcodeHairline(indent: 46, endIndent: 16),
          _ApnsFilterSwitchRow(
            switchKey: const ValueKey<String>(
              'host-detail-apns-approvals-switch',
            ),
            title: '工具审批与提问提醒',
            subtitle: 'Agent 请求受保护工具审批或等待回答时推送',
            value: prefs.notifyApprovals,
            onChanged: host.revoked
                ? null
                : (v) => onUpdatePreferences(notifyApprovals: v),
          ),
          const PigcodeHairline(indent: 46, endIndent: 16),
          _ApnsFilterSwitchRow(
            switchKey: const ValueKey<String>(
              'host-detail-apns-completed-switch',
            ),
            title: '任务完成提醒',
            subtitle: '后台运行正常结束时发送通知',
            value: prefs.notifyRunCompleted,
            onChanged: host.revoked
                ? null
                : (v) => onUpdatePreferences(notifyRunCompleted: v),
          ),
          const PigcodeHairline(indent: 46, endIndent: 16),
          _ApnsFilterSwitchRow(
            switchKey: const ValueKey<String>('host-detail-apns-failed-switch'),
            title: '任务失败提醒',
            subtitle: '运行异常终止时及时通知查看详情',
            value: prefs.notifyRunFailed,
            onChanged: host.revoked
                ? null
                : (v) => onUpdatePreferences(notifyRunFailed: v),
          ),
        ],
        if (pushState.errorMessage != null)
          Padding(
            padding: const EdgeInsets.fromLTRB(46, 0, 16, 12),
            child: Text(
              pushState.errorMessage!,
              key: const ValueKey<String>('host-detail-apns-error'),
              style: TextStyle(fontSize: 12, color: c.danger),
            ),
          )
        else if (pushState.statusNotice != null)
          Padding(
            padding: const EdgeInsets.fromLTRB(46, 0, 16, 12),
            child: Text(
              pushState.statusNotice!,
              key: const ValueKey<String>('host-detail-apns-notice'),
              style: TextStyle(fontSize: 12, color: c.textMuted),
            ),
          ),
      ],
    );
  }
}

class _ApnsFilterSwitchRow extends StatelessWidget {
  const _ApnsFilterSwitchRow({
    required this.switchKey,
    required this.title,
    required this.subtitle,
    required this.value,
    required this.onChanged,
  });

  final Key switchKey;
  final String title;
  final String subtitle;
  final bool value;
  final ValueChanged<bool>? onChanged;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Padding(
      padding: const EdgeInsets.fromLTRB(46, 10, 16, 10),
      child: Row(
        children: <Widget>[
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(
                  title,
                  style: TextStyle(
                    fontSize: 13.5,
                    fontWeight: FontWeight.w400,
                    color: c.textPrimary,
                  ),
                ),
                const SizedBox(height: 1),
                Text(
                  subtitle,
                  style: TextStyle(fontSize: 11.5, color: c.textMuted),
                ),
              ],
            ),
          ),
          const SizedBox(width: 10),
          Switch(
            key: switchKey,
            value: value,
            onChanged: onChanged,
            materialTapTargetSize: MaterialTapTargetSize.shrinkWrap,
          ),
        ],
      ),
    );
  }
}
