import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';
import 'package:xterm/xterm.dart';

import '../../app/theme.dart';
import '../../state/providers.dart';

/// Mobile Remote Terminal page powered by `xterm`'s VT100/ANSI emulator,
/// scoped strictly to Host projects/worktrees (`cwdLabel` only — zero raw host
/// filesystem paths) with a graphite monochrome mobile accessory key bar.
class TerminalPage extends ConsumerStatefulWidget {
  const TerminalPage({
    super.key,
    this.initialProjectId,
    this.initialWorktreeId,
  });

  final ProjectId? initialProjectId;
  final WorktreeId? initialWorktreeId;

  @override
  ConsumerState<TerminalPage> createState() => _TerminalPageState();
}

class _TerminalPageState extends ConsumerState<TerminalPage> {
  final Object _ownerToken = Object();
  late final TerminalNotifier _terminalNotifier;
  late final FocusNode _terminalFocusNode;
  ProjectId? _selectedProjectId;
  WorktreeId? _selectedWorktreeId;

  @override
  void initState() {
    super.initState();
    _terminalNotifier = ref.read(terminalProvider.notifier);
    _terminalFocusNode = FocusNode();
    final sidebar = ref.read(sidebarProvider);
    final projects = sidebar.activeProjects;
    _selectedProjectId =
        widget.initialProjectId ??
        sidebar.selectedProjectId ??
        (projects.isNotEmpty ? projects.first.id : null);
    _selectedWorktreeId = widget.initialWorktreeId;

    Future<void>.microtask(() {
      if (!mounted) {
        return;
      }
      final projectId = _selectedProjectId;
      if (projectId != null) {
        unawaited(
          _terminalNotifier.openSession(
            projectId: projectId,
            worktreeId: _selectedWorktreeId,
            owner: _ownerToken,
          ),
        );
      }
    });
  }

  @override
  void dispose() {
    _terminalFocusNode.dispose();
    unawaited(
      Future<void>.microtask(
        () => _terminalNotifier.closeSessionIfOwner(_ownerToken),
      ),
    );
    super.dispose();
  }

  Future<void> _selectProject(List<ProjectSummary> projects) async {
    if (projects.isEmpty) {
      return;
    }
    final c = PigcodeColors.of(context);
    final picked = await showModalBottomSheet<ProjectSummary>(
      context: context,
      useSafeArea: true,
      builder: (sheetContext) => Container(
        decoration: BoxDecoration(
          color: c.elevated,
          borderRadius: const BorderRadius.vertical(top: Radius.circular(20)),
        ),
        child: SafeArea(
          top: false,
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              const SizedBox(height: 10),
              Center(
                child: Container(
                  width: 36,
                  height: 4,
                  decoration: BoxDecoration(
                    color: c.controlBorder,
                    borderRadius: BorderRadius.circular(2),
                  ),
                ),
              ),
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 12, 16, 10),
                child: Text(
                  '选择终端项目',
                  style: TextStyle(
                    fontSize: 15.5,
                    fontWeight: FontWeight.w600,
                    color: c.textPrimary,
                  ),
                ),
              ),
              const PigcodeHairline(),
              for (var i = 0; i < projects.length; i++) ...<Widget>[
                if (i > 0) const PigcodeHairline(indent: 16, endIndent: 16),
                InkWell(
                  key: ValueKey<String>(
                    'terminal-project-option-${projects[i].id}',
                  ),
                  onTap: () => Navigator.of(sheetContext).pop(projects[i]),
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 16,
                      vertical: 13,
                    ),
                    child: Row(
                      children: <Widget>[
                        Icon(
                          Icons.folder_outlined,
                          size: 18,
                          color: c.textSecondary,
                        ),
                        const SizedBox(width: 10),
                        Expanded(
                          child: Text(
                            projects[i].name,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              fontSize: 14.5,
                              fontWeight: projects[i].id == _selectedProjectId
                                  ? FontWeight.w600
                                  : FontWeight.w400,
                              color: c.textPrimary,
                            ),
                          ),
                        ),
                        if (projects[i].id == _selectedProjectId)
                          Icon(
                            Icons.check_rounded,
                            size: 18,
                            color: c.textPrimary,
                          ),
                      ],
                    ),
                  ),
                ),
              ],
              const SizedBox(height: 8),
            ],
          ),
        ),
      ),
    );
    if (picked != null && mounted && picked.id != _selectedProjectId) {
      setState(() {
        _selectedProjectId = picked.id;
        _selectedWorktreeId = null;
      });
      await _terminalNotifier.openSession(
        projectId: picked.id,
        owner: _ownerToken,
      );
    }
  }

  TerminalTheme _buildTerminalTheme(PigcodeColors c, bool isDark) {
    if (isDark) {
      return TerminalTheme(
        cursor: c.textPrimary,
        selection: const Color(0x558B949E),
        foreground: const Color(0xFFEDEDED),
        background: const Color(0xFF161618),
        black: const Color(0xFF1D1D1D),
        red: const Color(0xFFF87171),
        green: const Color(0xFF4ADE80),
        yellow: const Color(0xFFFBBF24),
        blue: const Color(0xFF60A5FA),
        magenta: const Color(0xFFC084FC),
        cyan: const Color(0xFF22D3EE),
        white: const Color(0xFFE5E5E7),
        brightBlack: const Color(0xFF71717A),
        brightRed: const Color(0xFFFCA5A5),
        brightGreen: const Color(0xFF86EFAC),
        brightYellow: const Color(0xFFFDE68A),
        brightBlue: const Color(0xFF93C5FD),
        brightMagenta: const Color(0xFFD8B4FE),
        brightCyan: const Color(0xFF67E8F9),
        brightWhite: const Color(0xFFFFFFFF),
        searchHitBackground: const Color(0x55F59E0B),
        searchHitBackgroundCurrent: const Color(0x99F59E0B),
        searchHitForeground: const Color(0xFFFFFFFF),
      );
    }
    return TerminalTheme(
      cursor: c.textPrimary,
      selection: const Color(0x33262626),
      foreground: const Color(0xFF262626),
      background: const Color(0xFFF6F6F7),
      black: const Color(0xFF262626),
      red: const Color(0xFFE03131),
      green: const Color(0xFF1E8A3E),
      yellow: const Color(0xFFB45309),
      blue: const Color(0xFF2563EB),
      magenta: const Color(0xFF7C3AED),
      cyan: const Color(0xFF0E7490),
      white: const Color(0xFFD4D4D8),
      brightBlack: const Color(0xFF71717A),
      brightRed: const Color(0xFFDC2626),
      brightGreen: const Color(0xFF16A34A),
      brightYellow: const Color(0xFFD97706),
      brightBlue: const Color(0xFF3B82F6),
      brightMagenta: const Color(0xFF9333EA),
      brightCyan: const Color(0xFF0891B2),
      brightWhite: const Color(0xFFFFFFFF),
      searchHitBackground: const Color(0x44D97706),
      searchHitBackgroundCurrent: const Color(0x88D97706),
      searchHitForeground: const Color(0xFF262626),
    );
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final termState = ref.watch(terminalProvider);
    final sidebar = ref.watch(sidebarProvider);
    final connection = ref.watch(connectionProvider);
    final projects = sidebar.activeProjects;

    final selectedProject = _selectedProjectId != null
        ? sidebar.findProject(_selectedProjectId!)
        : null;
    // Strictly show cwdLabel or project name — never raw host filesystem paths.
    final titleLabel = (termState.cwdLabel?.trim().isNotEmpty == true)
        ? termState.cwdLabel!.trim()
        : (selectedProject?.name ?? '远程终端');

    final (
      String statusLabel,
      Color dotColor,
      bool dotHollow,
    ) = switch (termState.status) {
      RemoteTerminalStatus.running => ('运行中', c.success, false),
      RemoteTerminalStatus.opening => ('正在启动…', c.textMuted, true),
      RemoteTerminalStatus.exited => (
        termState.exitCode != null ? '已退出（${termState.exitCode}）' : '已退出',
        c.textMuted,
        true,
      ),
      RemoteTerminalStatus.disconnected => ('连接已断开', c.warning, false),
      RemoteTerminalStatus.error => ('启动失败', c.danger, false),
      RemoteTerminalStatus.idle => ('未启动', c.textMuted, true),
    };

    final canPickProject = projects.length > 1;
    final canRestart = connection.isReady && _selectedProjectId != null;

    return Scaffold(
      backgroundColor: c.canvas,
      appBar: AppBar(
        backgroundColor: c.canvas,
        surfaceTintColor: Colors.transparent,
        elevation: 0,
        scrolledUnderElevation: 0,
        titleSpacing: Navigator.canPop(context) ? 0 : 16,
        title: InkWell(
          key: const ValueKey<String>('terminal-project-picker'),
          onTap: canPickProject
              ? () => unawaited(_selectProject(projects))
              : null,
          borderRadius: BorderRadius.circular(8),
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 4),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Row(
                  mainAxisSize: MainAxisSize.min,
                  children: <Widget>[
                    Flexible(
                      child: Text(
                        titleLabel,
                        key: const ValueKey<String>('terminal-cwd-label'),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 15,
                          fontWeight: FontWeight.w600,
                          color: c.textPrimary,
                        ),
                      ),
                    ),
                    if (canPickProject) ...<Widget>[
                      const SizedBox(width: 2),
                      Icon(
                        Icons.keyboard_arrow_down_rounded,
                        size: 16,
                        color: c.textMuted,
                      ),
                    ],
                  ],
                ),
                const SizedBox(height: 1),
                Row(
                  mainAxisSize: MainAxisSize.min,
                  children: <Widget>[
                    PigcodeStatusDot(
                      color: dotColor,
                      hollow: dotHollow,
                      size: 5.5,
                    ),
                    const SizedBox(width: 5),
                    Text(
                      '$statusLabel · ${termState.cols}×${termState.rows}',
                      style: TextStyle(
                        fontSize: 11.5,
                        fontFeatures: const <FontFeature>[
                          FontFeature.tabularFigures(),
                        ],
                        color: c.textMuted,
                      ),
                    ),
                  ],
                ),
              ],
            ),
          ),
        ),
        actions: <Widget>[
          IconButton(
            key: const ValueKey<String>('terminal-clear-button'),
            tooltip: '清屏',
            visualDensity: VisualDensity.compact,
            onPressed: _terminalNotifier.clearScreen,
            icon: Icon(
              Icons.cleaning_services_outlined,
              size: 18,
              color: c.textSecondary,
            ),
          ),
          IconButton(
            key: const ValueKey<String>('terminal-restart-button'),
            tooltip: '重启终端',
            visualDensity: VisualDensity.compact,
            onPressed: canRestart
                ? () {
                    unawaited(
                      _terminalNotifier.openSession(
                        projectId: _selectedProjectId!,
                        worktreeId: _selectedWorktreeId,
                        owner: _ownerToken,
                      ),
                    );
                  }
                : null,
            icon: Icon(
              Icons.refresh_rounded,
              size: 20,
              color: canRestart ? c.textSecondary : c.textMuted,
            ),
          ),
          const SizedBox(width: 6),
        ],
      ),
      body: Column(
        children: <Widget>[
          const PigcodeHairline(),
          if (termState.errorMessage != null)
            Container(
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
              decoration: BoxDecoration(
                color: c.dangerTint,
                border: Border(
                  bottom: BorderSide(color: c.dangerBorder, width: 0.5),
                ),
              ),
              child: Row(
                children: <Widget>[
                  Icon(Icons.error_outline_rounded, size: 15, color: c.danger),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      termState.errorMessage!,
                      style: TextStyle(fontSize: 12.5, color: c.danger),
                    ),
                  ),
                ],
              ),
            )
          else if (termState.status == RemoteTerminalStatus.exited &&
              canRestart)
            Container(
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 7),
              decoration: BoxDecoration(
                color: c.field,
                border: Border(
                  bottom: BorderSide(color: c.hairline, width: 0.5),
                ),
              ),
              child: Row(
                children: <Widget>[
                  Expanded(
                    child: Text(
                      '终端进程已退出',
                      style: TextStyle(fontSize: 12.5, color: c.textSecondary),
                    ),
                  ),
                  TextButton(
                    style: TextButton.styleFrom(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 10,
                        vertical: 4,
                      ),
                      minimumSize: const Size(0, 28),
                      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    ),
                    onPressed: () {
                      unawaited(_terminalNotifier.restartSession());
                    },
                    child: const Text('重启终端', style: TextStyle(fontSize: 12.5)),
                  ),
                ],
              ),
            ),
          Expanded(
            child: _selectedProjectId == null
                ? Center(
                    child: Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 28),
                      child: Text(
                        '当前主机暂无可用项目，请先在桌面端添加项目。',
                        textAlign: TextAlign.center,
                        style: TextStyle(fontSize: 13.5, color: c.textMuted),
                      ),
                    ),
                  )
                : TerminalView(
                    _terminalNotifier.terminal,
                    key: const ValueKey<String>('remote-terminal-view'),
                    focusNode: _terminalFocusNode,
                    autofocus: false,
                    autoResize: true,
                    theme: _buildTerminalTheme(c, isDark),
                    textStyle: const TerminalStyle(
                      fontSize: 13,
                      height: 1.28,
                      fontFamily: 'monospace',
                    ),
                    keyboardAppearance: isDark
                        ? Brightness.dark
                        : Brightness.light,
                    padding: const EdgeInsets.fromLTRB(10, 8, 10, 8),
                  ),
          ),
          _MobileTerminalAccessoryBar(
            ctrlArmed: termState.ctrlArmed,
            enabled: termState.isActive,
            onToggleCtrl: _terminalNotifier.toggleCtrl,
            onSendRaw: (seq) => unawaited(_terminalNotifier.writeRaw(seq)),
            onSendChar: (ch) => unawaited(_terminalNotifier.sendInput(ch)),
          ),
        ],
      ),
    );
  }
}

class _MobileTerminalAccessoryBar extends StatelessWidget {
  const _MobileTerminalAccessoryBar({
    required this.ctrlArmed,
    required this.enabled,
    required this.onToggleCtrl,
    required this.onSendRaw,
    required this.onSendChar,
  });

  final bool ctrlArmed;
  final bool enabled;
  final VoidCallback onToggleCtrl;
  final ValueChanged<String> onSendRaw;
  final ValueChanged<String> onSendChar;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return DecoratedBox(
      key: const ValueKey<String>('terminal-accessory-bar'),
      decoration: BoxDecoration(
        color: c.elevated,
        border: Border(top: BorderSide(color: c.hairline, width: 0.5)),
      ),
      child: SafeArea(
        top: false,
        child: SizedBox(
          height: 44,
          child: ListView(
            scrollDirection: Axis.horizontal,
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
            children: <Widget>[
              _AccessoryKeyButton(
                key: const ValueKey<String>('terminal-key-esc'),
                label: 'ESC',
                enabled: enabled,
                onTap: () => onSendRaw('\x1b'),
              ),
              const SizedBox(width: 6),
              _AccessoryKeyButton(
                key: const ValueKey<String>('terminal-key-tab'),
                label: 'TAB',
                enabled: enabled,
                onTap: () => onSendRaw('\t'),
              ),
              const SizedBox(width: 6),
              _AccessoryKeyButton(
                key: const ValueKey<String>('terminal-key-ctrl'),
                label: 'CTRL',
                active: ctrlArmed,
                enabled: enabled,
                onTap: onToggleCtrl,
              ),
              if (ctrlArmed) ...<Widget>[
                const SizedBox(width: 6),
                _AccessoryKeyButton(
                  key: const ValueKey<String>('terminal-key-ctrl-c'),
                  label: '^C',
                  enabled: enabled,
                  onTap: () => onSendChar('c'),
                ),
                const SizedBox(width: 6),
                _AccessoryKeyButton(
                  key: const ValueKey<String>('terminal-key-ctrl-d'),
                  label: '^D',
                  enabled: enabled,
                  onTap: () => onSendChar('d'),
                ),
                const SizedBox(width: 6),
                _AccessoryKeyButton(
                  key: const ValueKey<String>('terminal-key-ctrl-l'),
                  label: '^L',
                  enabled: enabled,
                  onTap: () => onSendChar('l'),
                ),
                const SizedBox(width: 6),
                _AccessoryKeyButton(
                  key: const ValueKey<String>('terminal-key-ctrl-z'),
                  label: '^Z',
                  enabled: enabled,
                  onTap: () => onSendChar('z'),
                ),
              ],
              const SizedBox(width: 6),
              _AccessoryKeyButton(
                key: const ValueKey<String>('terminal-key-up'),
                label: '↑',
                enabled: enabled,
                onTap: () => onSendRaw('\x1b[A'),
              ),
              const SizedBox(width: 6),
              _AccessoryKeyButton(
                key: const ValueKey<String>('terminal-key-down'),
                label: '↓',
                enabled: enabled,
                onTap: () => onSendRaw('\x1b[B'),
              ),
              const SizedBox(width: 6),
              _AccessoryKeyButton(
                key: const ValueKey<String>('terminal-key-left'),
                label: '←',
                enabled: enabled,
                onTap: () => onSendRaw('\x1b[D'),
              ),
              const SizedBox(width: 6),
              _AccessoryKeyButton(
                key: const ValueKey<String>('terminal-key-right'),
                label: '→',
                enabled: enabled,
                onTap: () => onSendRaw('\x1b[C'),
              ),
              const SizedBox(width: 6),
              _AccessoryKeyButton(
                key: const ValueKey<String>('terminal-key-pipe'),
                label: '|',
                enabled: enabled,
                onTap: () => onSendChar('|'),
              ),
              const SizedBox(width: 6),
              _AccessoryKeyButton(
                key: const ValueKey<String>('terminal-key-slash'),
                label: '/',
                enabled: enabled,
                onTap: () => onSendChar('/'),
              ),
              const SizedBox(width: 6),
              _AccessoryKeyButton(
                key: const ValueKey<String>('terminal-key-dash'),
                label: '-',
                enabled: enabled,
                onTap: () => onSendChar('-'),
              ),
              const SizedBox(width: 6),
              _AccessoryKeyButton(
                key: const ValueKey<String>('terminal-key-tilde'),
                label: '~',
                enabled: enabled,
                onTap: () => onSendChar('~'),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _AccessoryKeyButton extends StatelessWidget {
  const _AccessoryKeyButton({
    super.key,
    required this.label,
    required this.enabled,
    required this.onTap,
    this.active = false,
  });

  final String label;
  final bool enabled;
  final bool active;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Material(
      color: active ? c.primaryBg : c.field,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(7),
        side: active
            ? BorderSide.none
            : BorderSide(color: c.controlBorder, width: 0.5),
      ),
      child: InkWell(
        onTap: enabled ? onTap : null,
        borderRadius: BorderRadius.circular(7),
        child: Container(
          constraints: const BoxConstraints(minWidth: 36),
          padding: const EdgeInsets.symmetric(horizontal: 10),
          alignment: Alignment.center,
          child: Text(
            label,
            style: TextStyle(
              fontSize: 12.5,
              fontFamily: 'monospace',
              fontWeight: FontWeight.w500,
              color: !enabled
                  ? c.textMuted
                  : (active ? c.primaryFg : c.textPrimary),
            ),
          ),
        ),
      ),
    );
  }
}
