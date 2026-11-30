import 'dart:async';

import 'package:flutter/material.dart';
import 'package:mobile_scanner/mobile_scanner.dart';

/// Builder signature for injecting a QR scanner widget (defaulting to
/// [MobileScanner] in production and replaceable in widget tests).
typedef QrScannerViewBuilder =
    Widget Function(
      BuildContext context,
      void Function(String rawValue) onDetected,
    );

/// Default production QR scanner powered by `mobile_scanner`.
Widget defaultQrScannerBuilder(
  BuildContext context,
  void Function(String rawValue) onDetected,
) {
  return _MobileQrScannerView(onDetected: onDetected);
}

class _MobileQrScannerView extends StatefulWidget {
  const _MobileQrScannerView({required this.onDetected});

  final void Function(String rawValue) onDetected;

  @override
  State<_MobileQrScannerView> createState() => _MobileQrScannerViewState();
}

class _MobileQrScannerViewState extends State<_MobileQrScannerView> {
  late final MobileScannerController _controller;
  bool _handled = false;
  bool _torchOn = false;

  @override
  void initState() {
    super.initState();
    _controller = MobileScannerController(
      formats: const <BarcodeFormat>[BarcodeFormat.qrCode],
      detectionSpeed: DetectionSpeed.noDuplicates,
    );
  }

  @override
  void dispose() {
    unawaited(_controller.dispose());
    super.dispose();
  }

  void _handleCapture(BarcodeCapture capture) {
    if (_handled) {
      return;
    }
    for (final barcode in capture.barcodes) {
      final raw = barcode.rawValue;
      if (raw != null && raw.trim().isNotEmpty) {
        _handled = true;
        widget.onDetected(raw);
        return;
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final colorScheme = Theme.of(context).colorScheme;
    return ClipRRect(
      borderRadius: BorderRadius.circular(16),
      child: Stack(
        fit: StackFit.expand,
        children: <Widget>[
          MobileScanner(
            controller: _controller,
            onDetect: _handleCapture,
            errorBuilder: (context, error) {
              return ColoredBox(
                color: colorScheme.surfaceContainerHighest,
                child: Center(
                  child: Padding(
                    padding: const EdgeInsets.all(20),
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      children: <Widget>[
                        Icon(
                          Icons.videocam_off_outlined,
                          size: 36,
                          color: colorScheme.onSurfaceVariant,
                        ),
                        const SizedBox(height: 12),
                        Text(
                          '无法访问相机（${error.errorCode.name}）',
                          textAlign: TextAlign.center,
                          style: Theme.of(context).textTheme.titleSmall,
                        ),
                        const SizedBox(height: 6),
                        Text(
                          '请授予相机权限，或切换到「粘贴配对 JSON」完成配对。',
                          textAlign: TextAlign.center,
                          style: Theme.of(context).textTheme.bodySmall
                              ?.copyWith(color: colorScheme.onSurfaceVariant),
                        ),
                      ],
                    ),
                  ),
                ),
              );
            },
          ),
          IgnorePointer(
            child: Center(
              child: Container(
                width: 220,
                height: 220,
                decoration: BoxDecoration(
                  borderRadius: BorderRadius.circular(16),
                  border: Border.all(
                    color: Colors.white.withValues(alpha: 0.85),
                    width: 2,
                  ),
                ),
              ),
            ),
          ),
          Positioned(
            right: 12,
            bottom: 12,
            child: IconButton.filledTonal(
              tooltip: _torchOn ? '关闭闪光灯' : '打开闪光灯',
              onPressed: () async {
                await _controller.toggleTorch();
                if (mounted) {
                  setState(() {
                    _torchOn = !_torchOn;
                  });
                }
              },
              icon: Icon(_torchOn ? Icons.flash_on : Icons.flash_off),
            ),
          ),
        ],
      ),
    );
  }
}
