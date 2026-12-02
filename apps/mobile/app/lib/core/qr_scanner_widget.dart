import 'dart:async';

import 'package:flutter/material.dart';
import 'package:mobile_scanner/mobile_scanner.dart';

import '../app/theme.dart';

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
    final c = PigcodeColors.of(context);
    return Stack(
      fit: StackFit.expand,
      children: <Widget>[
        MobileScanner(
          controller: _controller,
          onDetect: _handleCapture,
          errorBuilder: (context, error) {
            return ColoredBox(
              color: c.field,
              child: Center(
                child: Padding(
                  padding: const EdgeInsets.all(24),
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    children: <Widget>[
                      Icon(
                        Icons.videocam_off_outlined,
                        size: 32,
                        color: c.textMuted,
                      ),
                      const SizedBox(height: 12),
                      Text(
                        '无法访问相机（${error.errorCode.name}）',
                        textAlign: TextAlign.center,
                        style: TextStyle(
                          fontSize: 14,
                          fontWeight: FontWeight.w500,
                          color: c.textPrimary,
                        ),
                      ),
                      const SizedBox(height: 6),
                      Text(
                        '请授予相机权限，或切换到「粘贴配对 JSON」完成配对。',
                        textAlign: TextAlign.center,
                        style: TextStyle(
                          fontSize: 12.5,
                          height: 1.45,
                          color: c.textSecondary,
                        ),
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
            child: SizedBox(
              width: 210,
              height: 210,
              child: CustomPaint(
                painter: _ViewfinderCornersPainter(
                  color: Colors.white.withValues(alpha: 0.9),
                ),
              ),
            ),
          ),
        ),
        Positioned(
          right: 12,
          bottom: 12,
          child: Material(
            color: const Color(0xFF181818).withValues(alpha: 0.72),
            shape: const CircleBorder(),
            child: IconButton(
              tooltip: _torchOn ? '关闭闪光灯' : '打开闪光灯',
              onPressed: () async {
                await _controller.toggleTorch();
                if (mounted) {
                  setState(() {
                    _torchOn = !_torchOn;
                  });
                }
              },
              icon: Icon(
                _torchOn ? Icons.flash_on_rounded : Icons.flash_off_rounded,
                size: 18,
                color: Colors.white,
              ),
            ),
          ),
        ),
      ],
    );
  }
}

class _ViewfinderCornersPainter extends CustomPainter {
  const _ViewfinderCornersPainter({required this.color});

  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    final paint = Paint()
      ..color = color
      ..strokeWidth = 2.2
      ..style = PaintingStyle.stroke
      ..strokeCap = StrokeCap.round;

    const arm = 24.0;
    const r = 12.0;

    // Top-left
    canvas.drawPath(
      Path()
        ..moveTo(0, arm)
        ..lineTo(0, r)
        ..quadraticBezierTo(0, 0, r, 0)
        ..lineTo(arm, 0),
      paint,
    );
    // Top-right
    canvas.drawPath(
      Path()
        ..moveTo(size.width - arm, 0)
        ..lineTo(size.width - r, 0)
        ..quadraticBezierTo(size.width, 0, size.width, r)
        ..lineTo(size.width, arm),
      paint,
    );
    // Bottom-left
    canvas.drawPath(
      Path()
        ..moveTo(0, size.height - arm)
        ..lineTo(0, size.height - r)
        ..quadraticBezierTo(0, size.height, r, size.height)
        ..lineTo(arm, size.height),
      paint,
    );
    // Bottom-right
    canvas.drawPath(
      Path()
        ..moveTo(size.width - arm, size.height)
        ..lineTo(size.width - r, size.height)
        ..quadraticBezierTo(
          size.width,
          size.height,
          size.width,
          size.height - r,
        )
        ..lineTo(size.width, size.height - arm),
      paint,
    );
  }

  @override
  bool shouldRepaint(covariant _ViewfinderCornersPainter oldDelegate) {
    return oldDelegate.color != color;
  }
}
