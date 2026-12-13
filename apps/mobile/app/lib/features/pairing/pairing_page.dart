import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/providers.dart';

enum _PairingInputMode { scan, paste }

/// Five-stage Mobile pairing (or relay update) screen featuring a quiet inline
/// QR / JSON switcher, flat hairline device-name field, and centered tabular
/// 6-digit verification code waiting view with countdown.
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
  bool _cameraArmed = false;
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
    FocusScope.of(context).unfocus();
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

  void _clearInputError() {
    if (ref.read(connectionProvider).pairing.stage ==
        PairingStageStatus.failed) {
      _connectionNotifier.resetPairingState();
    }
  }

  void _changeMode(_PairingInputMode mode) {
    if (_mode == mode) return;
    FocusScope.of(context).unfocus();
    _clearInputError();
    setState(() {
      _mode = mode;
      _cameraArmed = false;
    });
  }

  Future<void> _pasteFromClipboard() async {
    final previousInput = _jsonController.text;
    String? text;
    try {
      final data = await Clipboard.getData(Clipboard.kTextPlain);
      text = data?.text?.trim();
    } on PlatformException {
      if (!mounted) return;
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(const SnackBar(content: Text('无法读取剪贴板，请在输入框中手动粘贴。')));
      return;
    }
    if (!mounted ||
        _mode != _PairingInputMode.paste ||
        _jsonController.text != previousInput ||
        ref.read(connectionProvider).pairing.isBusy) {
      return;
    }
    if (text == null || text.isEmpty) {
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(const SnackBar(content: Text('剪贴板中没有可粘贴的文本。')));
      return;
    }
    _clearInputError();
    _jsonController.text = text;
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final pairing = ref.watch(connectionProvider.select((s) => s.pairing));
    final title = widget.isRelayUpdate
        ? '更新中继配置${widget.updateHostName != null ? ' · ${widget.updateHostName}' : ''}'
        : '配对新主机';

    return PopScope(
      canPop: !pairing.isSaving,
      onPopInvokedWithResult: (didPop, _) {
        if (didPop && ref.read(connectionProvider).pairing.isBusy) {
          unawaited(Future<void>.microtask(_connectionNotifier.cancelPairing));
        }
      },
      child: Scaffold(
        backgroundColor: c.canvas,
        appBar: AppBar(
          automaticallyImplyLeading: !pairing.isSaving,
          backgroundColor: c.canvas,
          surfaceTintColor: Colors.transparent,
          elevation: 0,
          scrolledUnderElevation: 0,
          title: Text(title, maxLines: 1, overflow: TextOverflow.ellipsis),
        ),
        body: SafeArea(
          child: switch (pairing.stage) {
            PairingStageStatus.connecting ||
            PairingStageStatus.awaitingApproval ||
            PairingStageStatus.saving ||
            PairingStageStatus.completing => _VerificationWaitingView(
              pairing: pairing,
              nowProvider: ref.read(clockProvider),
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
    final c = PigcodeColors.of(context);
    final scannerBuilder = ref.watch(qrScannerBuilderProvider);

    return ListView(
      keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
      padding: const EdgeInsets.fromLTRB(16, 16, 16, 28),
      children: <Widget>[
        Text(
          widget.isRelayUpdate
              ? '请使用主机新生成的二维码或配对 JSON。'
              : '在电脑的「设置 → 手机端」生成配对码。',
          style: TextStyle(fontSize: 13.5, height: 1.5, color: c.textSecondary),
        ),
        const SizedBox(height: 16),
        PigcodeInlineChoiceBar<_PairingInputMode>(
          key: const ValueKey<String>('pairing-mode-switch'),
          selected: _mode,
          options:
              const <({_PairingInputMode value, String label, IconData? icon})>[
                (
                  value: _PairingInputMode.scan,
                  label: '扫码配对',
                  icon: Icons.qr_code_scanner_rounded,
                ),
                (
                  value: _PairingInputMode.paste,
                  label: '粘贴配对 JSON',
                  icon: Icons.content_paste_outlined,
                ),
              ],
          onChanged: _changeMode,
        ),
        const SizedBox(height: 18),
        Text(
          '本机设备名称',
          style: TextStyle(
            fontSize: 12.5,
            fontWeight: FontWeight.w500,
            color: c.textSecondary,
          ),
        ),
        const SizedBox(height: 6),
        TextField(
          key: const ValueKey<String>('pairing-device-name-field'),
          controller: _deviceNameController,
          onChanged: (_) => _clearInputError(),
          style: TextStyle(fontSize: 14, color: c.textPrimary),
          decoration: InputDecoration(
            hintText: '在电脑上显示的名称',
            hintStyle: TextStyle(fontSize: 13.5, color: c.textMuted),
            prefixIcon: Icon(
              Icons.smartphone_outlined,
              size: 18,
              color: c.textMuted,
            ),
          ),
        ),
        const SizedBox(height: 18),
        if (pairing.stage == PairingStageStatus.failed &&
            pairing.errorMessage != null) ...<Widget>[
          _ErrorBanner(message: pairing.errorMessage!),
          const SizedBox(height: 16),
        ],
        if (_mode == _PairingInputMode.scan) ...<Widget>[
          Container(
            // Only the live preview needs a fixed viewport. Instructions and
            // actions must grow with the system font.
            height: _cameraArmed ? 296 : null,
            constraints: const BoxConstraints(minHeight: 268),
            decoration: BoxDecoration(
              color: c.field,
              borderRadius: BorderRadius.circular(16),
              border: Border.all(color: c.hairline, width: 0.5),
            ),
            clipBehavior: Clip.antiAlias,
            child: _cameraArmed
                ? scannerBuilder(context, (raw) {
                    if (!mounted || !_cameraArmed) return;
                    // Dispose the single-shot scanner even when payload parsing
                    // fails before the waiting view can be presented.
                    setState(() => _cameraArmed = false);
                    unawaited(_submitRawPayload(raw));
                  })
                : Center(
                    child: Padding(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 20,
                        vertical: 24,
                      ),
                      child: Column(
                        mainAxisSize: MainAxisSize.min,
                        children: <Widget>[
                          Icon(
                            Icons.qr_code_scanner_rounded,
                            size: 40,
                            color: c.textSecondary,
                          ),
                          const SizedBox(height: 12),
                          Text(
                            '扫描主机配对码',
                            textAlign: TextAlign.center,
                            style: TextStyle(
                              fontSize: 14,
                              fontWeight: FontWeight.w600,
                              color: c.textPrimary,
                            ),
                          ),
                          const SizedBox(height: 6),
                          Text(
                            '仅在扫码时申请相机权限。',
                            textAlign: TextAlign.center,
                            style: TextStyle(
                              fontSize: 12.5,
                              height: 1.45,
                              color: c.textSecondary,
                            ),
                          ),
                          const SizedBox(height: 16),
                          FilledButton.icon(
                            key: const ValueKey<String>(
                              'pairing-enable-camera-button',
                            ),
                            onPressed: () {
                              _connectionNotifier.resetPairingState();
                              setState(() {
                                _cameraArmed = true;
                              });
                            },
                            icon: const Icon(
                              Icons.photo_camera_outlined,
                              size: 17,
                            ),
                            label: const Text('开启相机扫码'),
                          ),
                          const SizedBox(height: 6),
                          TextButton(
                            key: const ValueKey<String>(
                              'pairing-switch-to-paste-button',
                            ),
                            onPressed: () =>
                                _changeMode(_PairingInputMode.paste),
                            child: Text(
                              '改用粘贴配对 JSON',
                              style: TextStyle(
                                fontSize: 12.5,
                                color: c.textSecondary,
                              ),
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
          ),
          if (_cameraArmed) ...[
            const SizedBox(height: 12),
            Text(
              '对准二维码后，请核对两端的 6 位确认码。',
              textAlign: TextAlign.center,
              style: TextStyle(fontSize: 12.5, height: 1.5, color: c.textMuted),
            ),
          ],
        ] else ...<Widget>[
          Wrap(
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            spacing: 8,
            children: <Widget>[
              Text(
                '配对 JSON',
                style: TextStyle(
                  fontSize: 12.5,
                  fontWeight: FontWeight.w500,
                  color: c.textSecondary,
                ),
              ),
              TextButton.icon(
                key: const ValueKey<String>('pairing-paste-button'),
                onPressed: () => unawaited(_pasteFromClipboard()),
                icon: const Icon(Icons.content_paste_rounded, size: 16),
                label: Text(
                  '从剪贴板粘贴',
                  style: TextStyle(fontSize: 12.5, color: c.textPrimary),
                ),
              ),
            ],
          ),
          const SizedBox(height: 6),
          TextField(
            key: const ValueKey<String>('pairing-json-input'),
            controller: _jsonController,
            onChanged: (_) => _clearInputError(),
            autocorrect: false,
            enableSuggestions: false,
            smartDashesType: SmartDashesType.disabled,
            smartQuotesType: SmartQuotesType.disabled,
            minLines: 5,
            maxLines: 10,
            style: TextStyle(
              fontFamily: 'monospace',
              fontSize: 12,
              height: 1.5,
              color: c.textPrimary,
            ),
            decoration: InputDecoration(
              filled: true,
              fillColor: c.codeInset,
              hintText: '在这里粘贴主机生成的配对 JSON',
              hintStyle: TextStyle(
                fontFamily: 'monospace',
                fontSize: 12,
                color: c.textMuted,
              ),
            ),
          ),
          const SizedBox(height: 16),
          ValueListenableBuilder<TextEditingValue>(
            valueListenable: _jsonController,
            builder: (context, value, _) => FilledButton(
              key: const ValueKey<String>('pairing-submit-json-button'),
              style: FilledButton.styleFrom(minimumSize: const Size(0, 44)),
              onPressed: value.text.trim().isEmpty
                  ? null
                  : () => unawaited(_submitRawPayload(value.text)),
              child: Text(widget.isRelayUpdate ? '开始更新中继' : '开始配对'),
            ),
          ),
        ],
      ],
    );
  }
}

class _VerificationWaitingView extends StatefulWidget {
  const _VerificationWaitingView({
    required this.pairing,
    required this.nowProvider,
    required this.onCancel,
  });

  final PairingSessionState pairing;
  final DateTime Function() nowProvider;
  final VoidCallback onCancel;

  @override
  State<_VerificationWaitingView> createState() =>
      _VerificationWaitingViewState();
}

class _VerificationWaitingViewState extends State<_VerificationWaitingView> {
  Timer? _countdownTimer;
  Duration? _remaining;

  @override
  void initState() {
    super.initState();
    _syncCountdown();
  }

  @override
  void didUpdateWidget(covariant _VerificationWaitingView oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.pairing.expiresAtMs != widget.pairing.expiresAtMs) {
      _syncCountdown();
    }
  }

  @override
  void dispose() {
    _countdownTimer?.cancel();
    super.dispose();
  }

  void _syncCountdown() {
    _countdownTimer?.cancel();
    _countdownTimer = null;
    final expiresAtMs = widget.pairing.expiresAtMs;
    if (expiresAtMs == null) {
      _remaining = null;
      return;
    }

    Duration computeRemaining() {
      final nowMs = widget.nowProvider().millisecondsSinceEpoch;
      final diffMs = expiresAtMs - nowMs;
      return diffMs <= 0 ? Duration.zero : Duration(milliseconds: diffMs);
    }

    _remaining = computeRemaining();
    _countdownTimer = Timer.periodic(const Duration(seconds: 1), (_) {
      if (!mounted) {
        return;
      }
      final next = computeRemaining();
      setState(() {
        _remaining = next;
      });
      if (next <= Duration.zero) {
        _countdownTimer?.cancel();
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final pairing = widget.pairing;
    final code = pairing.stage == PairingStageStatus.awaitingApproval
        ? pairing.verificationCode
        : null;

    final String stepLabel = switch (pairing.stage) {
      PairingStageStatus.connecting => '步骤 1 / 2 · 建立加密连接',
      PairingStageStatus.awaitingApproval => '步骤 2 / 2 · 核对确认码',
      PairingStageStatus.completing => '步骤 2 / 2 · 完成会话握手',
      PairingStageStatus.saving => '步骤 2 / 2 · 主机已确认',
      _ => '正在配对',
    };

    final String headline = switch (pairing.stage) {
      PairingStageStatus.connecting => '正在连接中继并建立加密通道…',
      PairingStageStatus.awaitingApproval => '请在主机确认 6 位核对码',
      PairingStageStatus.completing => '主机已确认，正在完成会话握手…',
      PairingStageStatus.saving => '正在保存配对信息…',
      _ => '正在配对…',
    };

    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.symmetric(horizontal: 24, vertical: 28),
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 380),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.center,
            children: <Widget>[
              Container(
                padding: const EdgeInsets.symmetric(
                  horizontal: 10,
                  vertical: 4,
                ),
                decoration: BoxDecoration(
                  color: c.field,
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: c.hairline, width: 0.5),
                ),
                child: Text(
                  stepLabel,
                  style: TextStyle(
                    fontSize: 11.5,
                    fontWeight: FontWeight.w500,
                    color: c.textSecondary,
                  ),
                ),
              ),
              const SizedBox(height: 18),
              Text(
                headline,
                textAlign: TextAlign.center,
                style: TextStyle(
                  fontSize: 19,
                  height: 1.35,
                  fontWeight: FontWeight.w600,
                  color: c.textPrimary,
                ),
              ),
              if (pairing.hostName != null) ...<Widget>[
                const SizedBox(height: 6),
                Text(
                  '目标主机 · ${pairing.hostName}',
                  style: TextStyle(fontSize: 13.5, color: c.textSecondary),
                ),
              ],
              const SizedBox(height: 28),
              if (code != null) ...<Widget>[
                Container(
                  width: double.infinity,
                  padding: const EdgeInsets.symmetric(
                    horizontal: 20,
                    vertical: 26,
                  ),
                  decoration: BoxDecoration(
                    color: c.codeInset,
                    borderRadius: BorderRadius.circular(16),
                    border: Border.all(color: c.controlBorder, width: 0.5),
                  ),
                  child: Column(
                    children: <Widget>[
                      Text(
                        '6 位配对核对码',
                        style: TextStyle(fontSize: 12, color: c.textMuted),
                      ),
                      const SizedBox(height: 10),
                      FittedBox(
                        fit: BoxFit.scaleDown,
                        child: SelectableText(
                          formatVerificationCode(code),
                          maxLines: 1,
                          key: const ValueKey<String>(
                            'pairing-verification-code',
                          ),
                          textAlign: TextAlign.center,
                          style: TextStyle(
                            fontFamily: 'monospace',
                            fontSize: 36,
                            height: 1.15,
                            fontWeight: FontWeight.w600,
                            letterSpacing: 6,
                            fontFeatures: const <FontFeature>[
                              FontFeature.tabularFigures(),
                            ],
                            color: c.textPrimary,
                          ),
                        ),
                      ),
                      if (_remaining != null) ...<Widget>[
                        const SizedBox(height: 14),
                        Row(
                          mainAxisSize: MainAxisSize.min,
                          children: <Widget>[
                            PigcodeStatusDot(
                              color: _remaining! <= const Duration(seconds: 30)
                                  ? c.warning
                                  : c.success,
                              size: 5.5,
                            ),
                            const SizedBox(width: 6),
                            Flexible(
                              child: Text(
                                '有效期剩余 ${formatCountdownDuration(_remaining!)}',
                                style: TextStyle(
                                  fontSize: 12,
                                  fontFeatures: const <FontFeature>[
                                    FontFeature.tabularFigures(),
                                  ],
                                  color: c.textSecondary,
                                ),
                              ),
                            ),
                          ],
                        ),
                      ],
                    ],
                  ),
                ),
                const SizedBox(height: 18),
                Text(
                  '请对照主机上显示的 6 位核对码。两边一致时，再在主机上批准配对。',
                  textAlign: TextAlign.center,
                  style: TextStyle(
                    fontSize: 12.5,
                    height: 1.55,
                    color: c.textMuted,
                  ),
                ),
              ] else ...<Widget>[
                Padding(
                  padding: const EdgeInsets.symmetric(vertical: 28),
                  child: SizedBox(
                    width: 24,
                    height: 24,
                    child: CircularProgressIndicator(
                      strokeWidth: 2,
                      color: c.textPrimary,
                    ),
                  ),
                ),
              ],
              if (!pairing.isSaving) ...[
                const SizedBox(height: 28),
                OutlinedButton(
                  key: const ValueKey<String>('pairing-cancel-button'),
                  style: OutlinedButton.styleFrom(
                    minimumSize: const Size(140, 40),
                  ),
                  onPressed: widget.onCancel,
                  child: Text(
                    pairing.stage == PairingStageStatus.completing
                        ? '停止连接'
                        : '取消配对',
                  ),
                ),
              ],
            ],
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
    final c = PigcodeColors.of(context);
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
      decoration: BoxDecoration(
        color: c.dangerTint,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: c.dangerBorder, width: 0.5),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Padding(
            padding: const EdgeInsets.only(top: 1),
            child: Icon(Icons.error_outline_rounded, size: 16, color: c.danger),
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              message,
              style: TextStyle(fontSize: 12.5, height: 1.45, color: c.danger),
            ),
          ),
        ],
      ),
    );
  }
}
