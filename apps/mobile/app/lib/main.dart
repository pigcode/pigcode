import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'app/app_shell.dart';
import 'app/theme.dart';

void main() {
  WidgetsFlutterBinding.ensureInitialized();
  runApp(const ProviderScope(child: PigcodeMobileApp()));
}

/// Root Flutter application widget for Pigcode Mobile (M1 minimum closed loop).
class PigcodeMobileApp extends StatelessWidget {
  const PigcodeMobileApp({
    super.key,
    this.autoBootstrap = true,
    this.initialTab = 0,
  });

  final bool autoBootstrap;
  final int initialTab;

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'Pigcode',
      debugShowCheckedModeBanner: false,
      theme: PigcodeTheme.light(),
      darkTheme: PigcodeTheme.dark(),
      home: AppShell(autoBootstrap: autoBootstrap, initialTab: initialTab),
    );
  }
}
