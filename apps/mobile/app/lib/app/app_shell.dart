import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../features/pairing/host_list_page.dart';
import '../features/sidebar/sidebar_page.dart';
import '../state/providers.dart';
import 'theme.dart';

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
    final c = PigcodeColors.of(context);

    final hasPendingApprovals = approval.pendingCount > 0;
    final threadBadgeCount = hasPendingApprovals
        ? approval.pendingCount
        : sidebar.totalUnreadThreads;
    final hasRevokedHost =
        connection.revokedNotice != null ||
        profiles.hosts.any((host) => host.revoked);

    return Scaffold(
      backgroundColor: c.canvas,
      body: IndexedStack(
        index: _selectedIndex,
        children: <Widget>[
          SidebarPage(onNavigateToHosts: () => _switchTab(1)),
          HostListPage(onHostActivated: () => _switchTab(0)),
        ],
      ),
      bottomNavigationBar: _HairlineBottomBar(
        selectedIndex: _selectedIndex,
        onSelect: _switchTab,
        threadBadgeCount: threadBadgeCount,
        threadBadgeIsWarning: hasPendingApprovals,
        showHostAlertDot: hasRevokedHost,
      ),
    );
  }
}

class _HairlineBottomBar extends StatelessWidget {
  const _HairlineBottomBar({
    required this.selectedIndex,
    required this.onSelect,
    required this.threadBadgeCount,
    required this.threadBadgeIsWarning,
    required this.showHostAlertDot,
  });

  final int selectedIndex;
  final ValueChanged<int> onSelect;
  final int threadBadgeCount;
  final bool threadBadgeIsWarning;
  final bool showHostAlertDot;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return DecoratedBox(
      decoration: BoxDecoration(
        color: c.canvas,
        border: Border(top: BorderSide(color: c.hairline, width: 0.5)),
      ),
      child: SafeArea(
        top: false,
        child: SizedBox(
          height: 54,
          child: Row(
            children: <Widget>[
              Expanded(
                child: _BottomBarDestination(
                  key: const ValueKey<String>('nav-threads-tab'),
                  label: '会话',
                  icon: Icons.chat_bubble_outline_rounded,
                  selectedIcon: Icons.chat_bubble_rounded,
                  selected: selectedIndex == 0,
                  badgeCount: threadBadgeCount,
                  badgeColor: threadBadgeIsWarning ? c.warning : c.primaryBg,
                  badgeFg: threadBadgeIsWarning ? Colors.white : c.primaryFg,
                  onTap: () => onSelect(0),
                ),
              ),
              Expanded(
                child: _BottomBarDestination(
                  key: const ValueKey<String>('nav-hosts-tab'),
                  label: '主机',
                  icon: Icons.dns_outlined,
                  selectedIcon: Icons.dns_rounded,
                  selected: selectedIndex == 1,
                  showAlertDot: showHostAlertDot,
                  onTap: () => onSelect(1),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _BottomBarDestination extends StatelessWidget {
  const _BottomBarDestination({
    super.key,
    required this.label,
    required this.icon,
    required this.selectedIcon,
    required this.selected,
    required this.onTap,
    this.badgeCount = 0,
    this.badgeColor,
    this.badgeFg,
    this.showAlertDot = false,
  });

  final String label;
  final IconData icon;
  final IconData selectedIcon;
  final bool selected;
  final VoidCallback onTap;
  final int badgeCount;
  final Color? badgeColor;
  final Color? badgeFg;
  final bool showAlertDot;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final fg = selected ? c.textPrimary : c.textMuted;

    return Semantics(
      selected: selected,
      button: true,
      label: label,
      child: InkWell(
        onTap: onTap,
        splashColor: Colors.transparent,
        highlightColor: c.hover,
        child: Column(
          mainAxisAlignment: MainAxisAlignment.center,
          children: <Widget>[
            Stack(
              clipBehavior: Clip.none,
              children: <Widget>[
                Icon(selected ? selectedIcon : icon, size: 21, color: fg),
                if (badgeCount > 0)
                  Positioned(
                    right: -10,
                    top: -4,
                    child: Container(
                      constraints: const BoxConstraints(
                        minWidth: 16,
                        minHeight: 16,
                      ),
                      padding: const EdgeInsets.symmetric(horizontal: 4),
                      alignment: Alignment.center,
                      decoration: BoxDecoration(
                        color: badgeColor ?? c.primaryBg,
                        borderRadius: BorderRadius.circular(999),
                      ),
                      child: Text(
                        badgeCount > 99 ? '99+' : '$badgeCount',
                        style: TextStyle(
                          fontSize: 10,
                          height: 1.1,
                          fontWeight: FontWeight.w600,
                          color: badgeFg ?? c.primaryFg,
                        ),
                      ),
                    ),
                  )
                else if (showAlertDot)
                  Positioned(
                    right: -3,
                    top: -1,
                    child: PigcodeStatusDot(color: c.danger, size: 6),
                  ),
              ],
            ),
            const SizedBox(height: 3),
            Text(
              label,
              style: TextStyle(
                fontSize: 11,
                height: 1.2,
                fontWeight: selected ? FontWeight.w500 : FontWeight.w400,
                color: fg,
              ),
            ),
          ],
        ),
      ),
    );
  }
}
