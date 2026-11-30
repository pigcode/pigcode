import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../core/formatters.dart';
import '../../state/providers.dart';

enum _PairingInputMode { scan, paste }

/// Five-stage Mobile pairing (or relay update) screen supporting both
/// `mobile_scanner` QR scanning and manual JSON pasting, followed by a
/// prominent 6-digit verification code waiting view.
class PairingPage extends ConsumerStatefulWidget {
  const PairingPage({
    super.key,
    this.updateHostId,
    this.updateHostName,
    this.initialPasteMode = false,
  });

  /// Non-null when updating Relay configuration for an already-paired Host.
  final HostId? updateHostId;
  final String? updateHostName;
  final bool initialPasteMode;

  bool get isRelayUpdate => updateHostId != null;

  @override
  ConsumerState<PairingPage> createState() => _PairingPageState();
}

class _PairingPageState extends ConsumerState<PairingPage> {
  late _PairingInputMode _mode;
  late final TextEditingController _jsonController;
  late final TextEditingController _deviceNameController;
  late final ConnectionNotifier _connectionNotifier;
  bool _hasPoppedOnSuccess = false;

  @override
  void initState() {
    super.initState();
    _mode = widget.initialPasteMode
        ? _PairingInputMode.paste
        : _PairingInputMode.scan;
    _jsonController = TextEditingController();
    _deviceNameController = TextEditingController(
      text: ref.read(deviceNameProvider),
    );
    _connectionNotifier = ref.read(connectionProvider.notifier);
    Future<void>.microtask(() {
      if (mounted) {
        _connectionNotifier.resetPairingState();
      }
    });
  }

  @override
  void dispose() {
    _jsonController.dispose();
    _deviceNameController.dispose();
    super.dispose();
  }

  Future<void> _submitRawPayload(String rawJson) async {
    if (ref.read(connectionProvider).pairing.isBusy) {
      return;
    }
    final trimmed = rawJson.trim();
    if (trimmed.isEmpty) {
      return;
    }
    final deviceName = _deviceNameController.text.trim();
    final HostProfile? result;
    if (widget.isRelayUpdate) {
      result = await _connectionNotifier.updateRelayWithRawJson(
        hostId: widget.updateHostId!,
        rawJson: trimmed,
        deviceName: deviceName,
      );
    } else {
      result = await _connectionNotifier.pairWithRawJson(
        trimmed,
        deviceName: deviceName,
      );
    }
    if (result != null && mounted && !_hasPoppedOnSuccess) {
      _hasPoppedOnSuccess = true;
      Navigator.of(context).pop<HostProfile>(result);
    }
  }

  @override
  Widget build(BuildContext context) {
    final pairing = ref.watch(connectionProvider.select((s) => s.pairing));
    final title = widget.isRelayUpdate
        ? '更新中继配置${widget.updateHostName != null ? ' · ${widget.updateHostName}' : ''}'
        : '配对新主机';

    return PopScope(
      onPopInvokedWithResult: (didPop, _) {
        if (didPop && ref.read(connectionProvider).pairing.isBusy) {
          unawaited(Future<void>.microtask(_connectionNotifier.cancelPairing));
        }
      },
      child: Scaffold(
        appBar: AppBar(title: Text(title)),
        body: SafeArea(
          child: switch (pairing.stage) {
            PairingStageStatus.connecting ||
            PairingStageStatus.awaitingApproval ||
            PairingStageStatus.completing => _VerificationWaitingView(
              pairing: pairing,
              onCancel: () {
                unawaited(_connectionNotifier.cancelPairing());
              },
            ),
            _ => _buildInputView(context, pairing),
          },
        ),
      ),
    );
  }

  Widget _buildInputView(BuildContext context, PairingSessionState pairing) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final scannerBuilder = ref.watch(qrScannerBuilderProvider);

    return ListView(
      padding: const EdgeInsets.all(16),
      children: <Widget>[
        Text(
          widget.isRelayUpdate
              ? '请扫描或粘贴目标主机生成的最新中继配对二维码（手机端配对仅经中继验证可达性）。'
              : '请在桌面端或无界面主机上发起手机端配对，扫描二维码或粘贴配对 JSON。',
          style: theme.textTheme.bodyMedium?.copyWith(
            color: scheme.onSurfaceVariant,
          ),
        ),
        const SizedBox(height: 16),
        SegmentedButton<_PairingInputMode>(
          key: const ValueKey<String>('pairing-mode-switch'),
          segments: const <ButtonSegment<_PairingInputMode>>[
            ButtonSegment<_PairingInputMode>(
              value: _PairingInputMode.scan,
              icon: Icon(Icons.qr_code_scanner),
              label: Text('扫码配对'),
            ),
            ButtonSegment<_PairingInputMode>(
              value: _PairingInputMode.paste,
              icon: Icon(Icons.content_paste_outlined),
              label: Text('粘贴配对 JSON'),
            ),
          ],
          selected: <_PairingInputMode>{_mode},
          onSelectionChanged: (selection) {
            setState(() {
              _mode = selection.first;
            });
          },
        ),
        const SizedBox(height: 16),
        TextField(
          key: const ValueKey<String>('pairing-device-name-field'),
          controller: _deviceNameController,
          decoration: const InputDecoration(
            labelText: '本机设备名称',
            hintText: '将显示在目标主机的已配对设备列表中',
            prefixIcon: Icon(Icons.smartphone_outlined),
          ),
        ),
        const SizedBox(height: 16),
        if (pairing.stage == PairingStageStatus.failed &&
            pairing.errorMessage != null) ...<Widget>[
          _ErrorBanner(message: pairing.errorMessage!),
          const SizedBox(height: 16),
        ],
        if (_mode == _PairingInputMode.scan) ...<Widget>[
          SizedBox(
            height: 300,
            child: scannerBuilder(context, (raw) {
              unawaited(_submitRawPayload(raw));
            }),
          ),
          const SizedBox(height: 12),
          Text(
            '将目标主机显示的手机端配对二维码置于取景框内，识别后将自动进入 6 位核对码确认步骤。',
            textAlign: TextAlign.center,
            style: theme.textTheme.bodySmall?.copyWith(
              color: scheme.onSurfaceVariant,
            ),
          ),
        ] else ...<Widget>[
          TextField(
            key: const ValueKey<String>('pairing-json-input'),
            controller: _jsonController,
            minLines: 6,
            maxLines: 12,
            style: theme.textTheme.bodySmall?.copyWith(fontFamily: 'monospace'),
            decoration: const InputDecoration(
              labelText: '配对载荷 JSON（pigcode.mobilePair）',
              hintText: '{"type":"pigcode.mobilePair","version":1,...}',
              alignLabelWithHint: true,
            ),
          ),
          const SizedBox(height: 14),
          FilledButton.icon(
            key: const ValueKey<String>('pairing-submit-json-button'),
            onPressed: () {
              unawaited(_submitRawPayload(_jsonController.text));
            },
            icon: const Icon(Icons.link),
            label: Text(widget.isRelayUpdate ? '开始更新中继' : '开始配对'),
          ),
        ],
      ],
    );
  }
}

class _VerificationWaitingView extends StatelessWidget {
  const _VerificationWaitingView({
    required this.pairing,
    required this.onCancel,
  });

  final PairingSessionState pairing;
  final VoidCallback onCancel;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final code = pairing.verificationCode;

    final String headline = switch (pairing.stage) {
      PairingStageStatus.connecting => '正在连接中继并建立加密通道…',
      PairingStageStatus.awaitingApproval => '请在主机确认 6 位核对码',
      PairingStageStatus.completing => '主机已确认，正在完成会话握手…',
      _ => '正在配对…',
    };

    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(24),
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 420),
          child: Card(
            child: Padding(
              padding: const EdgeInsets.all(24),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  Icon(
                    code != null ? Icons.verified_user_outlined : Icons.sync,
                    size: 40,
                    color: scheme.primary,
                  ),
                  const SizedBox(height: 14),
                  Text(
                    headline,
                    textAlign: TextAlign.center,
                    style: theme.textTheme.titleMedium?.copyWith(
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  if (pairing.hostName != null) ...<Widget>[
                    const SizedBox(height: 6),
                    Text(
                      '目标主机：${pairing.hostName}',
                      style: theme.textTheme.bodyMedium?.copyWith(
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                  ],
                  const SizedBox(height: 24),
                  if (code != null) ...<Widget>[
                    Container(
                      width: double.infinity,
                      padding: const EdgeInsets.symmetric(
                        horizontal: 20,
                        vertical: 22,
                      ),
                      decoration: BoxDecoration(
                        color: scheme.primaryContainer.withValues(alpha: 0.45),
                        borderRadius: BorderRadius.circular(16),
                        border: Border.all(
                          color: scheme.primary.withValues(alpha: 0.35),
                        ),
                      ),
                      child: Column(
                        children: <Widget>[
                          Text(
                            '6 位配对核对码',
                            style: theme.textTheme.labelMedium?.copyWith(
                              color: scheme.onSurfaceVariant,
                            ),
                          ),
                          const SizedBox(height: 8),
                          SelectableText(
                            formatVerificationCode(code),
                            key: const ValueKey<String>(
                              'pairing-verification-code',
                            ),
                            textAlign: TextAlign.center,
                            style: theme.textTheme.displaySmall?.copyWith(
                              fontFamily: 'monospace',
                              fontWeight: FontWeight.w700,
                              letterSpacing: 4,
                              color: scheme.primary,
                            ),
                          ),
                        ],
                      ),
                    ),
                    const SizedBox(height: 16),
                    Text(
                      '请确认主机界面显示的核对码与此完全一致，然后在主机端点击确认批准本次配对。核对码由双方本地独立计算，绝不经网络传输。',
                      textAlign: TextAlign.center,
                      style: theme.textTheme.bodySmall?.copyWith(
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                  ] else ...<Widget>[
                    const Padding(
                      padding: EdgeInsets.symmetric(vertical: 16),
                      child: CircularProgressIndicator(),
                    ),
                  ],
                  const SizedBox(height: 24),
                  OutlinedButton.icon(
                    key: const ValueKey<String>('pairing-cancel-button'),
                    onPressed: onCancel,
                    icon: const Icon(Icons.close),
                    label: const Text('取消配对'),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _ErrorBanner extends StatelessWidget {
  const _ErrorBanner({required this.message});

  final String message;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Container(
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: scheme.errorContainer,
        borderRadius: BorderRadius.circular(12),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Icon(Icons.error_outline, size: 18, color: scheme.onErrorContainer),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              message,
              style: Theme.of(
                context,
              ).textTheme.bodySmall?.copyWith(color: scheme.onErrorContainer),
            ),
          ),
        ],
      ),
    );
  }
}
