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

  Future<void> _pasteFromClipboard() async {
    final data = await Clipboard.getData(Clipboard.kTextPlain);
    final text = data?.text?.trim();
    if (text != null && text.isNotEmpty && mounted) {
      _jsonController.text = text;
      setState(() {});
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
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
        backgroundColor: c.canvas,
        appBar: AppBar(
          backgroundColor: c.canvas,
          surfaceTintColor: Colors.transparent,
          elevation: 0,
          scrolledUnderElevation: 0,
          title: Text(title),
        ),
        body: SafeArea(
          child: switch (pairing.stage) {
            PairingStageStatus.connecting ||
            PairingStageStatus.awaitingApproval ||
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
      padding: const EdgeInsets.fromLTRB(16, 16, 16, 28),
      children: <Widget>[
        Text(
          widget.isRelayUpdate
              ? '请扫描或粘贴目标主机生成的最新中继配对二维码（手机端配对仅经中继验证可达性）。'
              : '手机端配对需先在主机启用并配置中继，再扫描二维码或粘贴配对 JSON。',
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
          onChanged: (value) {
            setState(() {
              _mode = value;
              if (_mode != _PairingInputMode.scan) {
                _cameraArmed = false;
              }
            });
          },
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
          style: TextStyle(fontSize: 14, color: c.textPrimary),
          decoration: InputDecoration(
            hintText: '将显示在目标主机的已配对设备列表中',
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
            height: 296,
            decoration: BoxDecoration(
              color: c.field,
              borderRadius: BorderRadius.circular(16),
              border: Border.all(color: c.hairline, width: 0.5),
            ),
            clipBehavior: Clip.antiAlias,
            child: _cameraArmed
                ? scannerBuilder(context, (raw) {
                    unawaited(_submitRawPayload(raw));
                  })
                : Center(
                    child: Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 24),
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
                            '点击下方按钮后才请求相机权限',
                            textAlign: TextAlign.center,
                            style: TextStyle(
                              fontSize: 14,
                              fontWeight: FontWeight.w600,
                              color: c.textPrimary,
                            ),
                          ),
                          const SizedBox(height: 6),
                          Text(
                            '相机仅用于扫描主机配对二维码；如不方便授予权限，可直接切换到「粘贴配对 JSON」。',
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
                            onPressed: () {
                              setState(() {
                                _mode = _PairingInputMode.paste;
                                _cameraArmed = false;
                              });
                            },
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
          const SizedBox(height: 12),
          Text(
            _cameraArmed
                ? '将主机显示的手机端配对二维码置于取景框内，识别后自动进入 6 位核对码确认步骤。'
                : '进入页面不会自动弹出相机权限；你可按需开启扫码，或随时粘贴主机复制的配对 JSON。',
            textAlign: TextAlign.center,
            style: TextStyle(fontSize: 12.5, height: 1.5, color: c.textMuted),
          ),
        ] else ...<Widget>[
          Row(
            children: <Widget>[
              Text(
                '配对载荷 JSON（pigcode.mobilePair）',
                style: TextStyle(
                  fontSize: 12.5,
                  fontWeight: FontWeight.w500,
                  color: c.textSecondary,
                ),
              ),
              const Spacer(),
              TextButton(
                style: TextButton.styleFrom(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 8,
                    vertical: 2,
                  ),
                  minimumSize: const Size(0, 26),
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: () => unawaited(_pasteFromClipboard()),
                child: Text(
                  '粘贴剪贴板',
                  style: TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w500,
                    color: c.textPrimary,
                  ),
                ),
              ),
            ],
          ),
          const SizedBox(height: 6),
          TextField(
            key: const ValueKey<String>('pairing-json-input'),
            controller: _jsonController,
            minLines: 6,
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
              hintText: '{"type":"pigcode.mobilePair","version":1,...}',
              hintStyle: TextStyle(
                fontFamily: 'monospace',
                fontSize: 12,
                color: c.textMuted,
              ),
            ),
          ),
          const SizedBox(height: 16),
          SizedBox(
            height: 44,
            child: FilledButton(
              key: const ValueKey<String>('pairing-submit-json-button'),
              onPressed: () {
                unawaited(_submitRawPayload(_jsonController.text));
              },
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
    final code = pairing.verificationCode;

    final String stepLabel = switch (pairing.stage) {
      PairingStageStatus.connecting => '步骤 1 / 2 · 建立加密连接',
      PairingStageStatus.awaitingApproval => '步骤 2 / 2 · 核对确认码',
      PairingStageStatus.completing => '步骤 2 / 2 · 完成会话握手',
      _ => '正在配对',
    };

    final String headline = switch (pairing.stage) {
      PairingStageStatus.connecting => '正在连接中继并建立加密通道…',
      PairingStageStatus.awaitingApproval => '请在主机确认 6 位核对码',
      PairingStageStatus.completing => '主机已确认，正在完成会话握手…',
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
                      SelectableText(
                        formatVerificationCode(code),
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
                            Text(
                              '有效期剩余 ${formatCountdownDuration(_remaining!)}',
                              style: TextStyle(
                                fontSize: 12,
                                fontFeatures: const <FontFeature>[
                                  FontFeature.tabularFigures(),
                                ],
                                color: c.textSecondary,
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
                  '请确认主机界面显示的 6 位核对码与此完全一致，然后在主机端点击批准本次配对。核对码由双方本地独立计算，绝不经网络传输。',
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
              const SizedBox(height: 28),
              OutlinedButton(
                key: const ValueKey<String>('pairing-cancel-button'),
                style: OutlinedButton.styleFrom(
                  minimumSize: const Size(140, 40),
                ),
                onPressed: widget.onCancel,
                child: const Text('取消配对'),
              ),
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
