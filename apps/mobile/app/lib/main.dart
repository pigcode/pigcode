import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

void main() {
  runApp(const ProviderScope(child: PigcodeMobileApp()));
}

/// Minimal placeholder shell for Pigcode Mobile (UI features land in M1-14).
class PigcodeMobileApp extends StatelessWidget {
  const PigcodeMobileApp({super.key});

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'Pigcode Mobile',
      home: Scaffold(
        appBar: AppBar(title: const Text('Pigcode Mobile')),
        body: const Center(
          child: Text('Pigcode Mobile (protocol v$transportProtocolVersion)'),
        ),
      ),
    );
  }
}
