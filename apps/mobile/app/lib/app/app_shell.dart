import 'dart:async';
import 'dart:math' show max;

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../features/bots/bots_page.dart';
import '../features/kb/kb_workspace_page.dart';
import '../features/kb_poc/kb_poc_page.dart';
import '../features/pairing/host_list_page.dart';
import '../features/sidebar/sidebar_page.dart';
import '../features/thread/thread_page.dart';
import '../state/providers.dart';
import 'empty_state.dart';
import 'theme.dart';

/// Top-level shell coordinating threads, assistants, paired hosts and the knowledge base.
class AppShell extends ConsumerStatefulWidget {
  const AppShell({
    super.key,
    this.autoBootstrap = true,
    this.initialTab = threadsTab,
    this.enableKb = const bool.fromEnvironment(
      'PIGCODE_ENABLE_KB',
      defaultValue: true,
    ),
    this.launchKbDirectly = const bool.fromEnvironment(
      'PIGCODE_KB_INITIAL',
      defaultValue: false,
    ),
    this.showKbPocDevEntry = const bool.fromEnvironment(
      'PIGCODE_KB_POC_DEV',
      defaultValue: false,
    ),
  });

  static const int threadsTab = 0;
  static const int botsTab = 1;
  static const int hostsTab = 2;
  static const int kbTab = 3;

  static const String kbPocRouteName = '/dev/kb-poc';

  static const bool _launchKbPocDirectly = bool.fromEnvironment(
    'PIGCODE_KB_POC_INITIAL',
    defaultValue: false,
  );

  static Route<void> buildKbPocRoute({bool startInBenchMode = false}) {
    return MaterialPageRoute<void>(
      settings: const RouteSettings(name: kbPocRouteName),
      builder: (_) => KbPocPage(startInBenchMode: startInBenchMode),
    );
  }

  final bool autoBootstrap;
  final int initialTab;
  final bool enableKb;
  final bool launchKbDirectly;
  final bool showKbPocDevEntry;

  @override
  ConsumerState<AppShell> createState() => _AppShellState();
}

class _AppShellState extends ConsumerState<AppShell> {
  late int _selectedIndex;
  Future<void>? _bootstrapFuture;
  int _deepLinkSeq = 0;

  bool get _kbTabEnabled => widget.enableKb || widget.launchKbDirectly;

  int _visibleTab(int tab) {
    if (tab == AppShell.kbTab && _kbTabEnabled) return tab;
    if (tab == AppShell.botsTab || tab == AppShell.hostsTab) return tab;
    return AppShell.threadsTab;
  }

  @override
  void didUpdateWidget(covariant AppShell oldWidget) {
    super.didUpdateWidget(oldWidget);
    // A rebuilt shell can remove the currently selected tab without replacing
    // this State. Keep all other tabs stable when toggling the knowledge base.
    _selectedIndex = widget.launchKbDirectly && !oldWidget.launchKbDirectly
        ? AppShell.kbTab
        : _visibleTab(_selectedIndex);
  }

  @override
  void initState() {
    super.initState();
    _selectedIndex = widget.launchKbDirectly
        ? AppShell.kbTab
        : _visibleTab(widget.initialTab);
    if (widget.autoBootstrap) {
      _bootstrapFuture = Future<void>.microtask(_runBootstrap);
    }
  }

  Future<void> _runBootstrap() async {
    if (!mounted) {
      return;
    }
    try {
      await ref.read(connectionProvider.notifier).bootstrap();
    } catch (_) {
      // HostProfilesNotifier already records the storage failure. Let the
      // user retry without exposing native diagnostics or losing a push tap.
      if (mounted && ref.read(hostProfilesProvider).errorMessage == null) {
        rethrow;
      }
      return;
    }
    if (!mounted) {
      return;
    }
    final hosts = ref.read(hostProfilesProvider).hosts;
    if (hosts.isEmpty && _selectedIndex == AppShell.threadsTab) {
      setState(() {
        _selectedIndex = AppShell.hostsTab;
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

  Future<void> _openPendingDeepLink() async {
    final bootstrap = _bootstrapFuture;
    if (bootstrap != null) {
      await bootstrap;
    }
    if (!mounted ||
        (widget.autoBootstrap && !ref.read(hostProfilesProvider).initialized)) {
      return;
    }
    // Read only after initialization. Notifications remain pending across
    // storage failure, and stale callbacks cannot consume a tap twice.
    final tap = ref.read(pushProvider.notifier).consumePendingDeepLink();
    if (tap == null) return;
    final seq = ++_deepLinkSeq;
    await ref.read(hostProfilesProvider.notifier).initialize();
    if (!mounted || seq != _deepLinkSeq) {
      return;
    }

    final isBotItemDeepLink =
        tap.requestId != null && tap.requestId!.startsWith('item_');

    if (isBotItemDeepLink) {
      final hostId = tap.hostId;
      var triggeredFreshConnect = false;
      var connectedTarget = true;
      var canFocusItem = true;
      String targetHostName = '';
      if (hostId != null && hostId.isNotEmpty) {
        final profiles = ref.read(hostProfilesProvider);
        final targetHost = profiles.findById(hostId);
        if (targetHost == null || targetHost.revoked) {
          ScaffoldMessenger.of(context).showSnackBar(
            SnackBar(
              content: Text(
                targetHost == null
                    ? '目标主机未配对或已被移除，无法打开对应决策卡片。'
                    : '主机「${targetHost.hostName}」设备权限已被撤销，无法打开对应决策卡片。',
              ),
            ),
          );
          return;
        }
        final connection = ref.read(connectionProvider);
        if (connection.activeHostId != hostId || !connection.isReady) {
          triggeredFreshConnect = true;
          await ref.read(connectionProvider.notifier).connectToHost(hostId);
        }
        if (!mounted || seq != _deepLinkSeq) {
          return;
        }
        final latestProfile = ref.read(hostProfilesProvider).findById(hostId);
        final latestConnection = ref.read(connectionProvider);
        final targetRevoked =
            latestProfile == null ||
            latestProfile.revoked ||
            (latestConnection.activeHostId == hostId &&
                latestConnection.linkStatus == SecureLinkStatus.revoked);
        if (targetRevoked) {
          ScaffoldMessenger.of(context).showSnackBar(
            SnackBar(
              content: Text(
                latestProfile == null
                    ? '目标主机未配对或已被移除，无法打开对应决策卡片。'
                    : '主机「${latestProfile.hostName}」设备权限已被撤销，无法打开对应决策卡片。',
              ),
            ),
          );
          return;
        }
        targetHostName = latestProfile.hostName;
        connectedTarget =
            latestConnection.activeHostId == hostId && latestConnection.isReady;
        canFocusItem = latestConnection.activeHostId == hostId;
      } else {
        final latestConnection = ref.read(connectionProvider);
        final profiles = ref.read(hostProfilesProvider);
        final activeHostId =
            latestConnection.activeHostId ?? profiles.selectedHostId;
        if (activeHostId == null) {
          ScaffoldMessenger.of(context).showSnackBar(
            const SnackBar(content: Text('尚未连接到可用主机，请先在「主机」页选择主机。')),
          );
          return;
        }
        final activeProfile = profiles.findById(activeHostId);
        final activeRevokedBefore =
            activeProfile == null ||
            activeProfile.revoked ||
            (latestConnection.activeHostId == activeHostId &&
                latestConnection.linkStatus == SecureLinkStatus.revoked);
        if (activeRevokedBefore) {
          ScaffoldMessenger.of(context).showSnackBar(
            SnackBar(
              content: Text(
                activeProfile == null
                    ? '目标主机未配对或已被移除，无法打开对应决策卡片。'
                    : '主机「${activeProfile.hostName}」设备权限已被撤销，无法打开对应决策卡片。',
              ),
            ),
          );
          return;
        }
        if (latestConnection.activeHostId != activeHostId ||
            !latestConnection.isReady) {
          triggeredFreshConnect = true;
          await ref
              .read(connectionProvider.notifier)
              .connectToHost(activeHostId);
          if (!mounted || seq != _deepLinkSeq) {
            return;
          }
          final refreshedProfile = ref
              .read(hostProfilesProvider)
              .findById(activeHostId);
          final after = ref.read(connectionProvider);
          final activeRevokedAfter =
              refreshedProfile == null ||
              refreshedProfile.revoked ||
              (after.activeHostId == activeHostId &&
                  after.linkStatus == SecureLinkStatus.revoked);
          if (activeRevokedAfter) {
            ScaffoldMessenger.of(context).showSnackBar(
              SnackBar(
                content: Text(
                  refreshedProfile == null
                      ? '目标主机未配对或已被移除，无法打开对应决策卡片。'
                      : '主机「${refreshedProfile.hostName}」设备权限已被撤销，无法打开对应决策卡片。',
                ),
              ),
            );
            return;
          }
          targetHostName = refreshedProfile.hostName;
          connectedTarget = after.activeHostId == activeHostId && after.isReady;
          canFocusItem = after.activeHostId == activeHostId;
        } else {
          targetHostName = activeProfile.hostName;
          connectedTarget = true;
          canFocusItem = true;
        }
      }
      if (!mounted || seq != _deepLinkSeq) {
        return;
      }
      if (!canFocusItem) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text(
              targetHostName.isEmpty
                  ? '无法连接到目标主机，暂无法打开对应决策卡片。'
                  : '无法连接到主机「$targetHostName」，暂无法打开对应决策卡片。',
            ),
          ),
        );
        return;
      }
      // Even when the Host is temporarily offline, still switch to the Bots tab
      // and highlight the cached decision card (only when activeHostId matches).
      _switchTab(AppShell.botsTab);
      ref.read(botsProvider.notifier).focusItem(tap.requestId);
      if (connectedTarget && !triggeredFreshConnect) {
        unawaited(ref.read(botsProvider.notifier).refresh());
      }
      Navigator.of(context).popUntil((route) => route.isFirst);
      return;
    }

    final hostId = tap.hostId;
    final threadId = tap.threadId;
    bool isKnownBotThreadForHost(HostId? resolvedHostId) {
      if (threadId == null || threadId.isEmpty) {
        return false;
      }
      final primaryBots = ref.read(botsProvider);
      if (resolvedHostId == null || primaryBots.hostId == resolvedHostId) {
        if (primaryBots.isBotThread(threadId)) {
          return true;
        }
      }
      return ref.read(botsInboxProvider).any((host) {
        if (resolvedHostId != null && host.profile.hostId != resolvedHostId) {
          return false;
        }
        return host.bots.isBotThread(threadId);
      });
    }

    HostId? resolvedHostId;
    if (hostId != null && hostId.isNotEmpty) {
      resolvedHostId = hostId;
      final profiles = ref.read(hostProfilesProvider);
      final targetHost = profiles.findById(hostId);
      if (targetHost == null || targetHost.revoked) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text(
              targetHost == null
                  ? '目标主机未配对或已被移除，无法打开对应会话。'
                  : '主机「${targetHost.hostName}」设备权限已被撤销，无法打开对应会话。',
            ),
          ),
        );
        return;
      }
      final connection = ref.read(connectionProvider);
      if (connection.activeHostId != hostId || !connection.isReady) {
        await ref.read(connectionProvider.notifier).connectToHost(hostId);
      }
      if (!mounted || seq != _deepLinkSeq) {
        return;
      }
      final latestProfile = ref.read(hostProfilesProvider).findById(hostId);
      final after = ref.read(connectionProvider);
      final targetRevoked =
          latestProfile == null ||
          latestProfile.revoked ||
          (after.activeHostId == hostId &&
              after.linkStatus == SecureLinkStatus.revoked);
      if (targetRevoked) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text(
              latestProfile == null
                  ? '目标主机未配对或已被移除，无法打开对应会话。'
                  : '主机「${latestProfile.hostName}」设备权限已被撤销，无法打开对应会话。',
            ),
          ),
        );
        return;
      }
      if (after.activeHostId != hostId || !after.isReady) {
        if (isKnownBotThreadForHost(hostId)) {
          _switchTab(AppShell.botsTab);
        }
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text('无法连接到主机「${latestProfile.hostName}」，暂无法打开会话。'),
          ),
        );
        return;
      }
    } else {
      final latestConnection = ref.read(connectionProvider);
      final profiles = ref.read(hostProfilesProvider);
      final activeHostId =
          latestConnection.activeHostId ?? profiles.selectedHostId;
      if (activeHostId == null) {
        ScaffoldMessenger.of(context).showSnackBar(
          const SnackBar(content: Text('尚未连接到可用主机，请先在「主机」页选择主机。')),
        );
        return;
      }
      resolvedHostId = activeHostId;
      final activeProfile = profiles.findById(activeHostId);
      if (activeProfile == null ||
          activeProfile.revoked ||
          (latestConnection.activeHostId == activeHostId &&
              latestConnection.linkStatus == SecureLinkStatus.revoked)) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text(
              activeProfile == null
                  ? '目标主机未配对或已被移除，无法打开对应会话。'
                  : '主机「${activeProfile.hostName}」设备权限已被撤销，无法打开对应会话。',
            ),
          ),
        );
        return;
      }
      if (latestConnection.activeHostId != activeHostId ||
          !latestConnection.isReady) {
        await ref.read(connectionProvider.notifier).connectToHost(activeHostId);
        if (!mounted || seq != _deepLinkSeq) {
          return;
        }
        final refreshedProfile = ref
            .read(hostProfilesProvider)
            .findById(activeHostId);
        final after = ref.read(connectionProvider);
        final activeRevoked =
            refreshedProfile == null ||
            refreshedProfile.revoked ||
            (after.activeHostId == activeHostId &&
                after.linkStatus == SecureLinkStatus.revoked);
        if (activeRevoked) {
          ScaffoldMessenger.of(context).showSnackBar(
            SnackBar(
              content: Text(
                refreshedProfile == null
                    ? '目标主机未配对或已被移除，无法打开对应会话。'
                    : '主机「${refreshedProfile.hostName}」设备权限已被撤销，无法打开对应会话。',
              ),
            ),
          );
          return;
        }
        if (after.activeHostId != activeHostId || !after.isReady) {
          if (isKnownBotThreadForHost(activeHostId)) {
            _switchTab(AppShell.botsTab);
          }
          ScaffoldMessenger.of(context).showSnackBar(
            SnackBar(
              content: Text('无法连接到主机「${refreshedProfile.hostName}」，暂无法打开会话。'),
            ),
          );
          return;
        }
      }
    }
    if (!mounted || seq != _deepLinkSeq) {
      return;
    }

    // On cold start, wait briefly for Bots hydration when the target thread is
    // not yet known so a Bot thread deep-link lands on `botsTab` instead of
    // transiently selecting `threadsTab`.
    if (threadId != null &&
        threadId.isNotEmpty &&
        !isKnownBotThreadForHost(resolvedHostId)) {
      final primaryBots = ref.read(botsProvider);
      final conn = ref.read(connectionProvider);
      if (conn.isReady &&
          conn.activeHostId == resolvedHostId &&
          !primaryBots.hasLoadedItems) {
        try {
          await ref
              .read(botsProvider.notifier)
              .refresh(coalesceInFlight: true)
              .timeout(const Duration(seconds: 2));
        } catch (_) {}
        if (!mounted || seq != _deepLinkSeq) {
          return;
        }
      }
    }

    _switchTab(
      isKnownBotThreadForHost(resolvedHostId)
          ? AppShell.botsTab
          : AppShell.threadsTab,
    );

    if (threadId != null && threadId.isNotEmpty) {
      final summary = ref.read(sidebarProvider).findThread(threadId);
      final navigator = Navigator.of(context);
      navigator.popUntil((route) => route.isFirst);
      await navigator.push<void>(
        MaterialPageRoute<void>(
          builder: (_) => ThreadPage(
            threadId: threadId,
            initialSummary: summary,
            verifyThreadState: true,
          ),
        ),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    if (kDebugMode && AppShell._launchKbPocDirectly) {
      return const KbPocPage();
    }
    ref.listen<PushState>(pushProvider, (previous, next) {
      if (next.pendingDeepLink != null &&
          next.pendingDeepLink != previous?.pendingDeepLink) {
        unawaited(_openPendingDeepLink());
      }
    });

    final sidebar = ref.watch(sidebarProvider);
    final bots = ref.watch(botsProvider);
    final inbox = ref.watch(botsInboxProvider);
    final approval = ref.watch(approvalProvider);
    final connection = ref.watch(connectionProvider);
    final profiles = ref.watch(hostProfilesProvider);
    final now = ref.watch(clockProvider)();
    final pushState = ref.watch(pushProvider);
    final c = PigcodeColors.of(context);
    // A locked or unavailable store says nothing about whether a device is
    // paired. Keep cold-start notification taps pending until profiles load.
    if (widget.autoBootstrap && !profiles.initialized) {
      return Scaffold(
        backgroundColor: c.canvas,
        body: SafeArea(
          child: profiles.errorMessage == null
              ? Center(
                  child: CircularProgressIndicator(
                    strokeWidth: 2,
                    color: c.textPrimary,
                  ),
                )
              : PigcodeEmptyState(
                  icon: Icons.lock_outline_rounded,
                  title: '无法读取主机配置',
                  message: '安全存储暂不可用，请解锁设备后重试。',
                  action: FilledButton(
                    onPressed: () => _bootstrapFuture = _runBootstrap(),
                    child: const Text('重新读取'),
                  ),
                ),
        ),
      );
    }

    if (pushState.pendingDeepLink != null) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) unawaited(_openPendingDeepLink());
      });
    }

    final botPendingApprovals = approval.allPending
        .where((request) => bots.isBotThread(request.threadId))
        .length;
    final threadPendingApprovals = approval.pendingCount - botPendingApprovals;
    final hasThreadPendingApprovals = threadPendingApprovals > 0;
    final threadBadgeCount = hasThreadPendingApprovals
        ? threadPendingApprovals
        : sidebar.unreadThreadCountExcluding(bots.isBotThread);
    final botsBadgeCount = inbox.fold(
      0,
      (count, host) =>
          count +
          host.bots.needsYouCount(now) +
          host.botRequests.length +
          host.bots.pendingLearningCount +
          host.bots.activePendingPairingCount(now),
    );
    final hasRevokedHost =
        connection.revokedNotice != null ||
        profiles.hosts.any((host) => host.revoked);

    return Scaffold(
      backgroundColor: c.canvas,
      body: IndexedStack(
        index: _selectedIndex,
        children: <Widget>[
          SidebarPage(
            onNavigateToHosts: () => _switchTab(AppShell.hostsTab),
            isBotThread: bots.isBotThread,
          ),
          BotsPage(onNavigateToHosts: () => _switchTab(AppShell.hostsTab)),
          HostListPage(
            onHostActivated: () => _switchTab(
              widget.launchKbDirectly ? AppShell.kbTab : AppShell.threadsTab,
            ),
          ),
          if (_kbTabEnabled)
            KbWorkspacePage(
              onNavigateToHosts: () => _switchTab(AppShell.hostsTab),
              onNavigateToThreads: () => _switchTab(AppShell.threadsTab),
            ),
        ],
      ),
      bottomNavigationBar: _HairlineBottomBar(
        selectedIndex: _selectedIndex,
        onSelect: _switchTab,
        threadBadgeCount: threadBadgeCount,
        threadBadgeIsWarning: hasThreadPendingApprovals,
        botsBadgeCount: botsBadgeCount,
        showHostAlertDot: hasRevokedHost,
        showKbTab: _kbTabEnabled,
        onOpenKbPocDev: kDebugMode && widget.showKbPocDevEntry
            ? () => unawaited(
                Navigator.of(context).push<void>(AppShell.buildKbPocRoute()),
              )
            : null,
        showKbPocDevButton: kDebugMode && widget.showKbPocDevEntry,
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
    required this.botsBadgeCount,
    required this.showHostAlertDot,
    this.showKbTab = false,
    this.onOpenKbPocDev,
    this.showKbPocDevButton = false,
  });

  final int selectedIndex;
  final ValueChanged<int> onSelect;
  final int threadBadgeCount;
  final bool threadBadgeIsWarning;
  final int botsBadgeCount;
  final bool showHostAlertDot;
  final bool showKbTab;
  final VoidCallback? onOpenKbPocDev;
  final bool showKbPocDevButton;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final warningBadgeFg = Theme.of(context).brightness == Brightness.dark
        ? const Color(0xFF181818)
        : Colors.white;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: c.canvas,
        border: Border(top: BorderSide(color: c.hairline, width: 0.5)),
      ),
      child: SafeArea(
        top: false,
        child: SizedBox(
          // Room for the icon, gap and padding plus one scaled label line.
          height: max(
            54,
            36 + MediaQuery.textScalerOf(context).scale(11) * 1.2,
          ),
          child: Row(
            children: <Widget>[
              Expanded(
                child: _BottomBarDestination(
                  key: const ValueKey<String>('nav-threads-tab'),
                  label: '会话',
                  icon: Icons.chat_bubble_outline_rounded,
                  selectedIcon: Icons.chat_bubble_rounded,
                  selected: selectedIndex == AppShell.threadsTab,
                  badgeCount: threadBadgeCount,
                  badgeColor: threadBadgeIsWarning ? c.warning : c.primaryBg,
                  badgeFg: threadBadgeIsWarning ? warningBadgeFg : c.primaryFg,
                  onTap: () => onSelect(AppShell.threadsTab),
                ),
              ),
              Expanded(
                child: _BottomBarDestination(
                  key: const ValueKey<String>('nav-bots-tab'),
                  label: '助手',
                  icon: Icons.smart_toy_outlined,
                  selectedIcon: Icons.smart_toy_rounded,
                  selected: selectedIndex == AppShell.botsTab,
                  badgeCount: botsBadgeCount,
                  badgeColor: c.warning,
                  badgeFg: warningBadgeFg,
                  onTap: () => onSelect(AppShell.botsTab),
                ),
              ),
              if (showKbTab)
                Expanded(
                  child: _BottomBarDestination(
                    key: const ValueKey<String>('nav-kb-tab'),
                    label: '知识库',
                    icon: Icons.library_books_outlined,
                    selectedIcon: Icons.library_books_rounded,
                    selected: selectedIndex == AppShell.kbTab,
                    onTap: () => onSelect(AppShell.kbTab),
                  ),
                ),
              Expanded(
                child: _BottomBarDestination(
                  key: const ValueKey<String>('nav-hosts-tab'),
                  label: '主机',
                  icon: Icons.dns_outlined,
                  selectedIcon: Icons.dns_rounded,
                  selected: selectedIndex == AppShell.hostsTab,
                  showAlertDot: showHostAlertDot,
                  onTap: () => onSelect(AppShell.hostsTab),
                ),
              ),
              if (showKbPocDevButton && onOpenKbPocDev != null)
                Expanded(
                  child: _BottomBarDestination(
                    key: const ValueKey<String>('dev-open-kb-poc'),
                    label: 'KB PoC',
                    icon: Icons.edit_note_outlined,
                    selectedIcon: Icons.edit_note_rounded,
                    selected: false,
                    onTap: onOpenKbPocDev!,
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
                        maxHeight: 20,
                      ),
                      padding: const EdgeInsets.symmetric(horizontal: 4),
                      alignment: Alignment.center,
                      decoration: BoxDecoration(
                        color: badgeColor ?? c.primaryBg,
                        borderRadius: BorderRadius.circular(999),
                      ),
                      child: FittedBox(
                        fit: BoxFit.scaleDown,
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
            FittedBox(
              fit: BoxFit.scaleDown,
              child: Text(
                label,
                style: TextStyle(
                  fontSize: 11,
                  height: 1.2,
                  fontWeight: FontWeight.w500,
                  color: fg,
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}
