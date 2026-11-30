import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../features/pairing/host_list_page.dart';
import '../features/sidebar/sidebar_page.dart';
import '../state/providers.dart';

/// Top-level two-tab shell coordinating paired Hosts and active Host Threads.
class AppShell extends ConsumerStatefulWidget {
  const AppShell({super.key, this.autoBootstrap = true, this.initialTab = 0});

  final bool autoBootstrap;
  final int initialTab;

  @override
  ConsumerState<AppShell> createState() => _AppShellState();
}

class _AppShellState extends ConsumerState<AppShell> {
  late int _selectedIndex;

  @override
  void initState() {
    super.initState();
    _selectedIndex = widget.initialTab;
    if (widget.autoBootstrap) {
      Future<void>.microtask(() async {
        if (!mounted) {
          return;
        }
        await ref.read(connectionProvider.notifier).bootstrap();
        if (!mounted) {
          return;
        }
        final hosts = ref.read(hostProfilesProvider).hosts;
        if (hosts.isEmpty && _selectedIndex == 0) {
          setState(() {
            _selectedIndex = 1;
          });
        }
      });
    }
  }

  void _switchTab(int index) {
    if (_selectedIndex != index) {
      setState(() {
        _selectedIndex = index;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final sidebar = ref.watch(sidebarProvider);
    final approval = ref.watch(approvalProvider);
    final connection = ref.watch(connectionProvider);
    final profiles = ref.watch(hostProfilesProvider);

    final threadBadgeCount = approval.pendingCount > 0
        ? approval.pendingCount
        : sidebar.totalUnreadThreads;
    final hasRevokedHost =
        connection.revokedNotice != null ||
        profiles.hosts.any((host) => host.revoked);

    return Scaffold(
      body: IndexedStack(
        index: _selectedIndex,
        children: <Widget>[
          SidebarPage(onNavigateToHosts: () => _switchTab(1)),
          HostListPage(onHostActivated: () => _switchTab(0)),
        ],
      ),
      bottomNavigationBar: NavigationBar(
        selectedIndex: _selectedIndex,
        onDestinationSelected: _switchTab,
        destinations: <NavigationDestination>[
          NavigationDestination(
            key: const ValueKey<String>('nav-threads-tab'),
            icon: Badge(
              isLabelVisible: threadBadgeCount > 0,
              label: Text('$threadBadgeCount'),
              child: const Icon(Icons.forum_outlined),
            ),
            selectedIcon: Badge(
              isLabelVisible: threadBadgeCount > 0,
              label: Text('$threadBadgeCount'),
              child: const Icon(Icons.forum),
            ),
            label: '会话',
          ),
          NavigationDestination(
            key: const ValueKey<String>('nav-hosts-tab'),
            icon: Badge(
              isLabelVisible: hasRevokedHost,
              child: const Icon(Icons.dns_outlined),
            ),
            selectedIcon: Badge(
              isLabelVisible: hasRevokedHost,
              child: const Icon(Icons.dns),
            ),
            label: '主机',
          ),
        ],
      ),
    );
  }
}
