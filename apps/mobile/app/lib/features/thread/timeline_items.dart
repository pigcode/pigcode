import 'dart:async';
import 'dart:math';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:gpt_markdown/gpt_markdown.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/thread.dart';
import 'attachment_widgets.dart';
import 'timeline_turns.dart';

export 'timeline_turns.dart';

/// Priority icon for a `SummaryGroup` header or tool row (zero emoji, zero
/// sparkle icons).
IconData timelineToolIcon(TimelineToolKind? kind) => switch (kind) {
  TimelineToolKind.read => Icons.description_outlined,
  TimelineToolKind.search => Icons.search_rounded,
  TimelineToolKind.fetch => Icons.public_rounded,
  TimelineToolKind.edit => Icons.edit_outlined,
  TimelineToolKind.command => Icons.terminal_rounded,
  TimelineToolKind.browser => Icons.language_rounded,
  TimelineToolKind.mcp => Icons.hub_outlined,
  TimelineToolKind.skill => Icons.extension_outlined,
  TimelineToolKind.task => Icons.task_alt_outlined,
  TimelineToolKind.plan => Icons.checklist_rounded,
  TimelineToolKind.ask => Icons.help_outline_rounded,
  TimelineToolKind.other => Icons.build_outlined,
  null => Icons.psychology_outlined,
};

/// Icon for the collapsed/expanded `SummaryGroup` header (matching
/// `summary_group.dart`: `read`/`search`/`fetch` collapse to search icon).
IconData timelineSummaryGroupIcon(TimelineToolKind? kind) => switch (kind) {
  TimelineToolKind.read ||
  TimelineToolKind.search ||
  TimelineToolKind.fetch => Icons.search_rounded,
  TimelineToolKind.edit => Icons.edit_outlined,
  TimelineToolKind.command => Icons.terminal_rounded,
  TimelineToolKind.browser => Icons.language_rounded,
  TimelineToolKind.mcp => Icons.hub_outlined,
  TimelineToolKind.skill => Icons.extension_outlined,
  TimelineToolKind.task => Icons.task_alt_outlined,
  TimelineToolKind.plan => Icons.checklist_rounded,
  TimelineToolKind.ask => Icons.help_outline_rounded,
  TimelineToolKind.other || null => Icons.psychology_outlined,
};

/// Renders a complete Layer-1 [TimelineTurn]: user bubble, collapsible
/// `WorkHeader` + Layer-2 `SummaryGroup` work list, outside-work notices,
/// unboxed final Markdown answer (or live streaming answer), error/interrupt
/// banner, and quiet active loading indicator.
class TimelineTurnTile extends StatefulWidget {
  const TimelineTurnTile({
    super.key,
    required this.turn,
    this.nowProvider,
    this.forceExpandWork = false,
    this.forceExpandSummaryGroups = false,
    this.attachmentCache = const <AttachmentId, CachedAttachmentEntry>{},
    this.onLoadAttachment,
    this.onDistillTurn,
  });

  final TimelineTurn turn;
  final DateTime Function()? nowProvider;

  /// Optional inspection flag to expand Layer-1 `WorkHeader` initially.
  final bool forceExpandWork;

  /// Optional inspection flag to expand Layer-2 `SummaryGroup`s initially.
  final bool forceExpandSummaryGroups;

  /// Cached image attachment bytes/status from `ThreadNotifier`.
  final Map<AttachmentId, CachedAttachmentEntry> attachmentCache;

  /// Callback to lazily fetch an uncached attachment via `attachment.read`.
  final void Function(AttachmentId id, {bool forceRetry})? onLoadAttachment;

  /// Optional callback to distill this assistant turn into the Knowledge Base.
  final void Function(TimelineTurn turn)? onDistillTurn;

  @override
  State<TimelineTurnTile> createState() => _TimelineTurnTileState();
}

class _TimelineTurnTileState extends State<TimelineTurnTile> {
  late bool _workExpanded;
  bool _userToggledWork = false;
  final Set<String> _expandedSummaryGroups = <String>{};

  @override
  void initState() {
    super.initState();
    _workExpanded = widget.forceExpandWork || !widget.turn.defaultFolded;
  }

  @override
  void didUpdateWidget(covariant TimelineTurnTile oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.turn.key != widget.turn.key) {
      _userToggledWork = false;
      _expandedSummaryGroups.clear();
      _workExpanded = widget.forceExpandWork || !widget.turn.defaultFolded;
      return;
    }
    if (!_userToggledWork &&
        oldWidget.turn.defaultFolded != widget.turn.defaultFolded) {
      _workExpanded = widget.forceExpandWork || !widget.turn.defaultFolded;
    }
  }

  void _toggleWork() {
    setState(() {
      _userToggledWork = true;
      _workExpanded = !_workExpanded;
    });
  }

  void _toggleSummaryGroup(String groupKey) {
    setState(() {
      if (!_expandedSummaryGroups.remove(groupKey)) {
        _expandedSummaryGroups.add(groupKey);
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final turn = widget.turn;
    final workEntries = groupTurnWork(turn.work, turnEnded: turn.isEnded);
    final showWorkBody =
        workEntries.isNotEmpty && (!turn.showWorkHeader || _workExpanded);
    final hasStreamingText =
        turn.streamingText != null && turn.streamingText!.isNotEmpty;
    final showLoadingRow = !turn.isEnded && !turn.hasPendingRequest;

    final children = <Widget>[];

    void addBlock(Widget child, {double topGap = 12}) {
      if (children.isNotEmpty && topGap > 0) {
        children.add(SizedBox(height: topGap));
      }
      children.add(child);
    }

    if ((turn.userText != null && turn.userText!.isNotEmpty) ||
        turn.userAttachments.isNotEmpty) {
      addBlock(
        _UserMessageBubble(
          text: turn.userText,
          attachments: turn.userAttachments,
          attachmentCache: widget.attachmentCache,
          onLoadAttachment: widget.onLoadAttachment,
        ),
        topGap: 0,
      );
    }

    if (turn.showWorkHeader) {
      addBlock(
        TimelineWorkHeader(
          turn: turn,
          open: _workExpanded,
          canToggle: workEntries.isNotEmpty,
          onToggle: workEntries.isNotEmpty ? _toggleWork : null,
        ),
        topGap: 14,
      );
    }

    if (showWorkBody) {
      final workChildren = <Widget>[];
      for (var i = 0; i < workEntries.length; i++) {
        if (i > 0) {
          workChildren.add(const SizedBox(height: 10));
        }
        final entry = workEntries[i];
        final isTail = i == workEntries.length - 1;
        switch (entry) {
          case WorkSummaryGroupEntry():
            final expanded =
                widget.forceExpandSummaryGroups ||
                _expandedSummaryGroups.contains(entry.key);
            final growing = !turn.isEnded && isTail && !hasStreamingText;
            workChildren.add(
              TimelineSummaryGroupTile(
                key: ValueKey<String>('summary-group-${entry.key}'),
                entry: entry,
                expanded: expanded,
                growing: growing,
                turnEnded: turn.isEnded,
                onToggle: () => _toggleSummaryGroup(entry.key),
              ),
            );
          case WorkSingleEntry(:final item):
            workChildren.add(
              _TurnWorkItemView(
                key: ValueKey<String>('work-item-${item.key}'),
                item: item,
                turnEnded: turn.isEnded,
              ),
            );
        }
      }
      addBlock(
        Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: workChildren,
        ),
        topGap: turn.showWorkHeader ? 10 : 14,
      );
    }

    // Notices always render outside `turn.work` so they stay visible when folded.
    for (final notice in turn.notices) {
      addBlock(
        _NoticeBanner(
          key: ValueKey<String>('thread-notice-${notice.seq}'),
          level: notice.level,
          message: notice.message,
        ),
        topGap: 10,
      );
    }

    // Only manual checkpoints render (baseline/final checkpoints are excluded).
    for (final cp in turn.manualCheckpoints) {
      addBlock(
        _CheckpointDivider(
          key: ValueKey<String>('thread-checkpoint-${cp.seq}'),
          label: cp.label,
          phase: cp.phase,
        ),
        topGap: 10,
      );
    }

    if (turn.answer != null && turn.answer!.isNotEmpty) {
      addBlock(
        _AssistantMessageView(
          key: turn.answerSeq != null
              ? ValueKey<String>('thread-event-${turn.answerSeq}')
              : null,
          turnKey: turn.key,
          text: turn.answer!,
          timestamp: turn.answerAt ?? turn.endedAt ?? '',
          onDistill: widget.onDistillTurn != null
              ? () => widget.onDistillTurn!(turn)
              : null,
        ),
        topGap: turn.showWorkHeader && !_workExpanded ? 12 : 14,
      );
    }

    if (hasStreamingText) {
      addBlock(_StreamingAnswerView(text: turn.streamingText!), topGap: 12);
    }

    if (turn.status == TimelineTurnStatus.failed) {
      final msg = (turn.error != null && turn.error!.trim().isNotEmpty)
          ? '运行失败：${turn.error!.trim()}'
          : '运行失败';
      addBlock(
        _NoticeBanner(level: NoticeLevel.error, message: msg),
        topGap: 12,
      );
    } else if (turn.status == TimelineTurnStatus.interrupted) {
      final reason = turn.interruptedReason?.trim();
      final msg = (reason != null && reason.isNotEmpty)
          ? '运行已中断：$reason'
          : '运行已中断';
      addBlock(
        _NoticeBanner(level: NoticeLevel.warning, message: msg),
        topGap: 12,
      );
    }

    if (showLoadingRow) {
      addBlock(
        _TurnLoadingRow(
          queued: turn.status == TimelineTurnStatus.queued,
          startedAt: turn.startedAt != null
              ? DateTime.tryParse(turn.startedAt!)
              : null,
          nowProvider: widget.nowProvider,
        ),
        topGap: 10,
      );
    }

    if (children.isEmpty) {
      return const SizedBox.shrink();
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: children,
    );
  }
}

/// Layer-1 outer collapsible `WorkHeader` (`用时 N 秒 >` / `已停止` / `已处理`),
/// matching `pigcode-electron`'s `work_header.dart` with 0.5px hairline divider.
class TimelineWorkHeader extends StatelessWidget {
  const TimelineWorkHeader({
    super.key,
    required this.turn,
    required this.open,
    required this.canToggle,
    this.onToggle,
  });

  final TimelineTurn turn;
  final bool open;
  final bool canToggle;
  final VoidCallback? onToggle;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final label = timelineWorkHeaderLabel(turn);

    final row = DecoratedBox(
      decoration: BoxDecoration(
        border: Border(bottom: BorderSide(color: c.hairline, width: 0.5)),
      ),
      child: Padding(
        padding: const EdgeInsets.only(bottom: 8),
        child: Row(
          children: <Widget>[
            Flexible(
              child: Text(
                label,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  fontSize: 13.5,
                  height: 1.4,
                  fontWeight: FontWeight.w400,
                  fontFeatures: const <FontFeature>[
                    FontFeature.tabularFigures(),
                  ],
                  color: c.textSecondary,
                ),
              ),
            ),
            if (canToggle) ...<Widget>[
              const SizedBox(width: 6),
              AnimatedRotation(
                turns: open ? 0.25 : 0,
                duration: MediaQuery.disableAnimationsOf(context)
                    ? Duration.zero
                    : const Duration(milliseconds: 180),
                curve: Curves.easeOut,
                child: Icon(
                  Icons.chevron_right_rounded,
                  size: 16,
                  color: c.textMuted,
                ),
              ),
            ],
          ],
        ),
      ),
    );

    if (!canToggle) {
      return SelectionContainer.disabled(child: row);
    }

    return SelectionContainer.disabled(
      child: Semantics(
        button: true,
        expanded: open,
        label: label,
        child: InkWell(
          key: ValueKey<String>('work-header-${turn.key}'),
          onTap: onToggle,
          borderRadius: BorderRadius.circular(6),
          child: ConstrainedBox(
            constraints: const BoxConstraints(minHeight: 36),
            child: Align(
              alignment: AlignmentDirectional.centerStart,
              child: row,
            ),
          ),
        ),
      ),
    );
  }
}

/// Layer-2 collapsible `SummaryGroup` inside a turn's `WorkList`:
/// - Collapsed at the tail of an active turn (no streaming text yet) -> shows
///   quiet live preview of the active/latest step.
/// - Collapsed or expanded otherwise -> shows concise stats (`已查阅 X 项，已执行 Y 命令，已修改 Z 文件`
///   or `思考过程`) with priority icon and animated chevron.
/// - Expanded -> renders items along a 1px vertical guide line inside a
///   height-capped scrollable box so 20-command runs remain tidy on mobile.
class TimelineSummaryGroupTile extends StatelessWidget {
  const TimelineSummaryGroupTile({
    super.key,
    required this.entry,
    required this.expanded,
    required this.growing,
    required this.turnEnded,
    required this.onToggle,
  });

  final WorkSummaryGroupEntry entry;
  final bool expanded;
  final bool growing;
  final bool turnEnded;
  final VoidCallback onToggle;

  static const double _maxExpandedBodyHeight = 320;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final items = entry.items;

    // Live tail preview while the turn is still running (and no streaming text yet).
    if (!expanded && growing) {
      final preview = activeSummaryWorkItem(items) ?? items.last;
      if (preview is TurnWorkTool) {
        return _ToolLineRow(
          tool: preview,
          turnEnded: false,
          showIcon: true,
          onTapOverride: onToggle,
        );
      }
      if (preview is TurnWorkReasoning) {
        return _LiveReasoningPreviewRow(text: preview.text, onTap: onToggle);
      }
    }

    final summary = summarizeWorkGroup(items, finished: !growing);
    final hasError = items.any((item) => item is TurnWorkTool && item.isError);
    final iconColor = hasError ? c.danger : c.textMuted;
    final labelColor = hasError ? c.danger : c.textSecondary;

    final String headerText;
    if (!expanded && summary.filesOnly && summary.files.isNotEmpty) {
      final names = summary.files
          .take(2)
          .map((p) => p.replaceAll('\\', '/').split('/').last)
          .join('、');
      final extra = summary.files.length > 2
          ? ' +${summary.files.length - 2}'
          : '';
      headerText = summary.singleFileLabel != null
          ? '${summary.singleFileLabel} $names'
          : '${summary.label} · $names$extra';
    } else {
      headerText = summary.label;
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: <Widget>[
        SelectionContainer.disabled(
          child: Semantics(
            button: true,
            expanded: expanded,
            label: headerText,
            child: InkWell(
              key: ValueKey<String>('summary-group-head-${entry.key}'),
              onTap: onToggle,
              borderRadius: BorderRadius.circular(6),
              child: ConstrainedBox(
                constraints: const BoxConstraints(minHeight: 32),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: <Widget>[
                    Icon(
                      timelineSummaryGroupIcon(summary.iconKind),
                      size: 15,
                      color: iconColor,
                    ),
                    const SizedBox(width: 7),
                    Flexible(
                      child: Text(
                        headerText,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 13.5,
                          height: 1.4,
                          fontWeight: FontWeight.w400,
                          color: labelColor,
                        ),
                      ),
                    ),
                    const SizedBox(width: 4),
                    AnimatedRotation(
                      turns: expanded ? 0.25 : 0,
                      duration: MediaQuery.disableAnimationsOf(context)
                          ? Duration.zero
                          : const Duration(milliseconds: 180),
                      curve: Curves.easeOut,
                      child: Icon(
                        Icons.chevron_right_rounded,
                        size: 15,
                        color: c.textMuted,
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
        if (expanded)
          Padding(
            padding: const EdgeInsets.only(left: 7, top: 6),
            child: DecoratedBox(
              decoration: BoxDecoration(
                border: Border(left: BorderSide(color: c.hairline, width: 1)),
              ),
              child: Padding(
                padding: const EdgeInsets.only(left: 12),
                child: ConstrainedBox(
                  constraints: const BoxConstraints(
                    maxHeight: _maxExpandedBodyHeight,
                  ),
                  child: SingleChildScrollView(
                    key: ValueKey<String>('summary-group-body-${entry.key}'),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      mainAxisSize: MainAxisSize.min,
                      children: <Widget>[
                        for (var i = 0; i < items.length; i++) ...<Widget>[
                          if (i > 0) const SizedBox(height: 7),
                          _TurnWorkItemView(
                            key: ValueKey<String>(
                              'summary-member-${items[i].key}',
                            ),
                            item: items[i],
                            turnEnded: turnEnded,
                            compact: true,
                          ),
                        ],
                      ],
                    ),
                  ),
                ),
              ),
            ),
          ),
      ],
    );
  }
}

class _TurnWorkItemView extends StatelessWidget {
  const _TurnWorkItemView({
    super.key,
    required this.item,
    required this.turnEnded,
    this.compact = false,
  });

  final TurnWorkItem item;
  final bool turnEnded;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return switch (item) {
      TurnWorkMessage(:final text) => GptMarkdown(
        text,
        style: TextStyle(
          fontSize: 15,
          height: 24 / 15,
          fontWeight: FontWeight.w400,
          color: c.textBody,
        ),
        styleSheet: c.markdownStyleSheet(),
        codeBuilder: (context, name, code, closed) =>
            _PigcodeCodeBlock(language: name, code: code),
      ),
      TurnWorkReasoning(:final text, :final streaming) => _ReasoningWorkTile(
        text: text,
        streaming: streaming,
        compact: compact,
      ),
      TurnWorkTool() => _ToolLineRow(
        tool: item as TurnWorkTool,
        turnEnded: turnEnded,
        showIcon: !compact,
      ),
      TurnWorkSubagent() => _SubagentRow(subagent: item as TurnWorkSubagent),
      TurnWorkQuestion(:final questionCount, :final answered) => Row(
        children: <Widget>[
          Icon(Icons.help_outline_rounded, size: 14, color: c.textMuted),
          const SizedBox(width: 7),
          Text(
            answered ? '已回答提问（$questionCount 项）' : '等待回答提问（$questionCount 项）',
            style: TextStyle(fontSize: 13, color: c.textSecondary),
          ),
        ],
      ),
      TurnWorkPlan(:final steps) => _PlanView(steps: steps),
    };
  }
}

class _LiveReasoningPreviewRow extends StatelessWidget {
  const _LiveReasoningPreviewRow({required this.text, required this.onTap});

  final String text;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final firstLine = text
        .trim()
        .split('\n')
        .firstWhere((line) => line.trim().isNotEmpty, orElse: () => '');
    return SelectionContainer.disabled(
      child: InkWell(
        onTap: onTap,
        borderRadius: BorderRadius.circular(6),
        child: Padding(
          padding: const EdgeInsets.symmetric(vertical: 4),
          child: Row(
            children: <Widget>[
              Icon(Icons.psychology_outlined, size: 15, color: c.textMuted),
              const SizedBox(width: 7),
              Expanded(
                child: Text(
                  firstLine.isEmpty ? '正在思考…' : '思考中 · $firstLine',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(fontSize: 13, color: c.textSecondary),
                ),
              ),
              Icon(Icons.chevron_right_rounded, size: 15, color: c.textMuted),
            ],
          ),
        ),
      ),
    );
  }
}

class _ReasoningWorkTile extends StatefulWidget {
  const _ReasoningWorkTile({
    required this.text,
    required this.streaming,
    required this.compact,
  });

  final String text;
  final bool streaming;
  final bool compact;

  @override
  State<_ReasoningWorkTile> createState() => _ReasoningWorkTileState();
}

class _ReasoningWorkTileState extends State<_ReasoningWorkTile> {
  late bool _expanded;

  @override
  void initState() {
    super.initState();
    _expanded = widget.streaming;
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    if (widget.compact) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          SelectionContainer.disabled(
            child: Text(
              widget.streaming ? '正在思考' : '思考过程',
              style: TextStyle(
                fontSize: 11.5,
                fontWeight: FontWeight.w500,
                color: c.textMuted,
              ),
            ),
          ),
          const SizedBox(height: 2),
          Text(
            widget.text,
            style: TextStyle(
              fontSize: 12.5,
              height: 1.5,
              color: c.textSecondary,
            ),
          ),
        ],
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: <Widget>[
        SelectionContainer.disabled(
          child: InkWell(
            onTap: () => setState(() => _expanded = !_expanded),
            borderRadius: BorderRadius.circular(6),
            child: Padding(
              padding: const EdgeInsets.symmetric(vertical: 3),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  Icon(Icons.psychology_outlined, size: 15, color: c.textMuted),
                  const SizedBox(width: 7),
                  Text(
                    widget.streaming ? '正在思考' : '思考过程',
                    style: TextStyle(fontSize: 13.5, color: c.textSecondary),
                  ),
                  const SizedBox(width: 4),
                  AnimatedRotation(
                    turns: _expanded ? 0.25 : 0,
                    duration: MediaQuery.disableAnimationsOf(context)
                        ? Duration.zero
                        : const Duration(milliseconds: 160),
                    child: Icon(
                      Icons.chevron_right_rounded,
                      size: 15,
                      color: c.textMuted,
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
        if (_expanded)
          Padding(
            padding: const EdgeInsets.only(left: 7, top: 4),
            child: DecoratedBox(
              decoration: BoxDecoration(
                border: Border(left: BorderSide(color: c.hairline, width: 1)),
              ),
              child: Padding(
                padding: const EdgeInsets.only(left: 12),
                child: Text(
                  widget.text,
                  style: TextStyle(
                    fontSize: 13,
                    height: 1.5,
                    color: c.textSecondary,
                  ),
                ),
              ),
            ),
          ),
      ],
    );
  }
}

class _ToolLineRow extends StatefulWidget {
  const _ToolLineRow({
    required this.tool,
    required this.turnEnded,
    required this.showIcon,
    this.onTapOverride,
  });

  final TurnWorkTool tool;
  final bool turnEnded;
  final bool showIcon;
  final VoidCallback? onTapOverride;

  @override
  State<_ToolLineRow> createState() => _ToolLineRowState();
}

class _ToolLineRowState extends State<_ToolLineRow> {
  bool _detailExpanded = false;

  String _actionLabel(TurnWorkTool tool) {
    final running = tool.isRunning && !widget.turnEnded;
    if (tool.isError) {
      return '执行失败';
    }
    if (tool.isStopped) {
      return '已停止';
    }
    final verb = switch (tool.kind) {
      TimelineToolKind.read => '读取',
      TimelineToolKind.search => '搜索',
      TimelineToolKind.fetch => '抓取',
      TimelineToolKind.edit =>
        tool.toolName.trim().toLowerCase() == 'write' ? '写入' : '修改',
      TimelineToolKind.command => '执行',
      TimelineToolKind.browser => '浏览',
      TimelineToolKind.mcp => '调用',
      TimelineToolKind.skill => '使用',
      TimelineToolKind.task => '处理',
      _ => tool.toolName,
    };
    if (tool.kind == TimelineToolKind.other ||
        tool.kind == TimelineToolKind.plan ||
        tool.kind == TimelineToolKind.ask) {
      return running ? '正在调用 $verb' : '已调用 $verb';
    }
    return running ? '正在$verb' : '已$verb';
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final tool = widget.tool;
    final detail = extractToolDetail(tool);
    final formattedInput = formatCompactJson(tool.input);
    final outputText = (tool.output ?? tool.liveOutput ?? '').trim();
    final hasDetailPanel = formattedInput.isNotEmpty || outputText.isNotEmpty;
    final action = _actionLabel(tool);
    final lineText = (detail != null && detail.isNotEmpty)
        ? '$action $detail'
        : action;
    final fgColor = tool.isError
        ? c.danger
        : (tool.pendingApproval ? c.warning : c.textSecondary);

    final VoidCallback? onTap =
        widget.onTapOverride ??
        (hasDetailPanel
            ? () => setState(() => _detailExpanded = !_detailExpanded)
            : null);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: <Widget>[
        SelectionContainer.disabled(
          child: InkWell(
            onTap: onTap,
            borderRadius: BorderRadius.circular(6),
            child: Padding(
              padding: const EdgeInsets.symmetric(vertical: 2),
              child: Row(
                children: <Widget>[
                  if (widget.showIcon) ...<Widget>[
                    Icon(timelineToolIcon(tool.kind), size: 14, color: fgColor),
                    const SizedBox(width: 7),
                  ],
                  Expanded(
                    child: Text(
                      lineText,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 13,
                        height: 1.4,
                        color: fgColor,
                      ),
                    ),
                  ),
                  if (tool.pendingApproval) ...<Widget>[
                    const SizedBox(width: 6),
                    Text(
                      '等待审批',
                      style: TextStyle(
                        fontSize: 11,
                        fontWeight: FontWeight.w500,
                        color: c.warning,
                      ),
                    ),
                  ] else if (widget.onTapOverride != null) ...<Widget>[
                    const SizedBox(width: 4),
                    Icon(
                      Icons.chevron_right_rounded,
                      size: 15,
                      color: c.textMuted,
                    ),
                  ] else if (hasDetailPanel) ...<Widget>[
                    const SizedBox(width: 4),
                    AnimatedRotation(
                      turns: _detailExpanded ? 0.25 : 0,
                      duration: MediaQuery.disableAnimationsOf(context)
                          ? Duration.zero
                          : const Duration(milliseconds: 160),
                      curve: Curves.easeOut,
                      child: Icon(
                        Icons.chevron_right_rounded,
                        size: 15,
                        color: c.textMuted,
                      ),
                    ),
                  ],
                ],
              ),
            ),
          ),
        ),
        if (widget.onTapOverride == null &&
            (_detailExpanded ||
                (tool.isRunning &&
                    tool.liveOutput != null &&
                    tool.liveOutput!.isNotEmpty)) &&
            hasDetailPanel) ...<Widget>[
          const SizedBox(height: 6),
          Container(
            width: double.infinity,
            padding: const EdgeInsets.all(10),
            decoration: BoxDecoration(
              color: c.codeInset,
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: c.hairline, width: 0.5),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                if (formattedInput.isNotEmpty) ...<Widget>[
                  Text(
                    formattedInput,
                    style: TextStyle(
                      fontFamily: 'monospace',
                      fontSize: 11.5,
                      height: 1.5,
                      color: c.textSecondary,
                    ),
                  ),
                  if (outputText.isNotEmpty) ...<Widget>[
                    const SizedBox(height: 8),
                    const PigcodeHairline(),
                    const SizedBox(height: 8),
                  ],
                ],
                if (outputText.isNotEmpty)
                  Text(
                    outputText,
                    style: TextStyle(
                      fontFamily: 'monospace',
                      fontSize: 11.5,
                      height: 1.5,
                      color: tool.isError ? c.danger : c.textPrimary,
                    ),
                  ),
              ],
            ),
          ),
        ],
      ],
    );
  }
}

class _SubagentRow extends StatelessWidget {
  const _SubagentRow({required this.subagent});

  final TurnWorkSubagent subagent;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final statusLabel = subagent.interrupted
        ? '已停止'
        : (!subagent.completed ? '运行中' : (subagent.isError ? '失败' : '完成'));
    final title = (subagent.name != null && subagent.name!.trim().isNotEmpty)
        ? subagent.name!.trim()
        : '子 Agent';
    final detail = subagent.summary ?? subagent.prompt;
    return Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: <Widget>[
        Padding(
          padding: const EdgeInsets.only(top: 2),
          child: Icon(
            Icons.account_tree_outlined,
            size: 14,
            color: subagent.isError ? c.danger : c.textMuted,
          ),
        ),
        const SizedBox(width: 7),
        Expanded(
          child: Text(
            '$title · $statusLabel${detail != null && detail.isNotEmpty ? ' · $detail' : ''}',
            style: TextStyle(
              fontSize: 13,
              height: 1.4,
              color: subagent.isError ? c.danger : c.textSecondary,
            ),
          ),
        ),
      ],
    );
  }
}

/// Quiet active turn loading indicator (`工作中 Ns` / `排队中`), hidden when
/// waiting on user approval or question. Uses a clean 1s timer without infinite
/// animation loops so `pumpAndSettle()` in tests settles deterministically.
class _TurnLoadingRow extends StatefulWidget {
  const _TurnLoadingRow({
    required this.queued,
    this.startedAt,
    this.nowProvider,
  });

  final bool queued;
  final DateTime? startedAt;
  final DateTime Function()? nowProvider;

  @override
  State<_TurnLoadingRow> createState() => _TurnLoadingRowState();
}

class _TurnLoadingRowState extends State<_TurnLoadingRow> {
  Timer? _timer;
  Duration _elapsed = Duration.zero;

  @override
  void initState() {
    super.initState();
    _syncTimer();
  }

  @override
  void didUpdateWidget(covariant _TurnLoadingRow oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.queued != widget.queued ||
        oldWidget.startedAt != widget.startedAt) {
      _syncTimer();
    }
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  Duration _computeElapsed() {
    final start = widget.startedAt;
    if (start == null) {
      return Duration.zero;
    }
    final now = (widget.nowProvider ?? DateTime.now)();
    final diff = now.difference(start);
    return diff.isNegative ? Duration.zero : diff;
  }

  void _syncTimer() {
    _timer?.cancel();
    _timer = null;
    _elapsed = _computeElapsed();
    if (!widget.queued && widget.startedAt != null) {
      _timer = Timer.periodic(const Duration(seconds: 1), (_) {
        if (mounted) {
          setState(() {
            _elapsed = _computeElapsed();
          });
        }
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final label = widget.queued ? '排队中' : '工作中';
    final elapsedText = !widget.queued && widget.startedAt != null
        ? ' ${formatTimelineDuration(_elapsed)}'
        : '';

    return SelectionContainer.disabled(
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: <Widget>[
          PigcodeStatusDot(
            color: widget.queued ? c.textMuted : c.success,
            hollow: widget.queued,
            size: 6,
          ),
          const SizedBox(width: 7),
          Text(
            '$label$elapsedText',
            style: TextStyle(
              fontSize: 13,
              fontFeatures: const <FontFeature>[FontFeature.tabularFigures()],
              color: c.textMuted,
            ),
          ),
        ],
      ),
    );
  }
}

class _StreamingAnswerView extends StatelessWidget {
  const _StreamingAnswerView({required this.text});

  final String text;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Column(
      key: const ValueKey<String>('streaming-assistant-bubble'),
      crossAxisAlignment: CrossAxisAlignment.start,
      children: <Widget>[
        GptMarkdown(
          text,
          style: TextStyle(
            fontSize: 15,
            height: 24 / 15,
            fontWeight: FontWeight.w400,
            color: c.textBody,
          ),
          styleSheet: c.markdownStyleSheet(),
          codeBuilder: (context, name, code, closed) =>
              _PigcodeCodeBlock(language: name, code: code),
        ),
      ],
    );
  }
}

class _UserMessageBubble extends StatelessWidget {
  const _UserMessageBubble({
    this.text,
    this.attachments = const <ImageAttachmentRef>[],
    this.attachmentCache = const <AttachmentId, CachedAttachmentEntry>{},
    this.onLoadAttachment,
  });

  final String? text;
  final List<ImageAttachmentRef> attachments;
  final Map<AttachmentId, CachedAttachmentEntry> attachmentCache;
  final void Function(AttachmentId id, {bool forceRetry})? onLoadAttachment;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final hasText = text != null && text!.isNotEmpty;
    final hasAttachments = attachments.isNotEmpty;

    return LayoutBuilder(
      builder: (context, constraints) {
        final maxWidth = min<double>(520, constraints.maxWidth * 0.82);
        return Align(
          alignment: Alignment.centerRight,
          child: ConstrainedBox(
            constraints: BoxConstraints(maxWidth: maxWidth),
            child: Container(
              padding: hasText
                  ? const EdgeInsets.symmetric(horizontal: 15, vertical: 10)
                  : const EdgeInsets.all(8),
              decoration: BoxDecoration(
                color: c.field,
                borderRadius: BorderRadius.circular(18),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.end,
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  if (hasAttachments)
                    SelectionContainer.disabled(
                      child: Wrap(
                        spacing: 6,
                        runSpacing: 6,
                        alignment: WrapAlignment.end,
                        children: <Widget>[
                          for (final ref in attachments)
                            UserAttachmentThumbnail(
                              attachment: ref,
                              cacheEntry: attachmentCache[ref.id],
                              single: attachments.length == 1,
                              onLoad: onLoadAttachment,
                            ),
                        ],
                      ),
                    ),
                  if (hasAttachments && hasText) const SizedBox(height: 8),
                  if (hasText)
                    Text(
                      text!,
                      style: TextStyle(
                        fontSize: 15,
                        height: 22 / 15,
                        fontWeight: FontWeight.w400,
                        color: c.textPrimary,
                      ),
                    ),
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}

class _AssistantMessageView extends StatefulWidget {
  const _AssistantMessageView({
    super.key,
    required this.turnKey,
    required this.text,
    required this.timestamp,
    this.onDistill,
  });

  final String turnKey;
  final String text;
  final String timestamp;
  final VoidCallback? onDistill;

  @override
  State<_AssistantMessageView> createState() => _AssistantMessageViewState();
}

class _AssistantMessageViewState extends State<_AssistantMessageView> {
  bool _copied = false;
  Timer? _resetTimer;

  @override
  void dispose() {
    _resetTimer?.cancel();
    super.dispose();
  }

  Future<void> _copyMessage() async {
    await Clipboard.setData(ClipboardData(text: widget.text));
    if (!mounted) {
      return;
    }
    setState(() {
      _copied = true;
    });
    _resetTimer?.cancel();
    _resetTimer = Timer(const Duration(seconds: 2), () {
      if (mounted) {
        setState(() {
          _copied = false;
        });
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final formattedTime = formatTimestampShort(widget.timestamp);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: <Widget>[
        GptMarkdown(
          widget.text,
          style: TextStyle(
            fontSize: 15,
            height: 24 / 15,
            fontWeight: FontWeight.w400,
            color: c.textBody,
          ),
          styleSheet: c.markdownStyleSheet(),
          codeBuilder: (context, name, code, closed) =>
              _PigcodeCodeBlock(language: name, code: code),
        ),
        const SizedBox(height: 6),
        SelectionContainer.disabled(
          child: Row(
            children: <Widget>[
              InkWell(
                onTap: () => unawaited(_copyMessage()),
                borderRadius: BorderRadius.circular(6),
                child: Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 4,
                    vertical: 3,
                  ),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: <Widget>[
                      Icon(
                        _copied ? Icons.check_rounded : Icons.copy_rounded,
                        size: 13.5,
                        color: _copied ? c.success : c.textMuted,
                      ),
                      const SizedBox(width: 4),
                      Text(
                        _copied ? '已复制' : '复制',
                        style: TextStyle(
                          fontSize: 11.5,
                          color: _copied ? c.success : c.textMuted,
                        ),
                      ),
                    ],
                  ),
                ),
              ),
              if (widget.onDistill != null) ...<Widget>[
                const SizedBox(width: 8),
                InkWell(
                  key: ValueKey<String>('thread-distill-turn-${widget.turnKey}'),
                  onTap: widget.onDistill,
                  borderRadius: BorderRadius.circular(6),
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 4,
                      vertical: 3,
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: <Widget>[
                        Icon(
                          Icons.library_add_outlined,
                          size: 13.5,
                          color: c.textMuted,
                        ),
                        const SizedBox(width: 4),
                        Text(
                          '沉淀到知识库',
                          style: TextStyle(
                            fontSize: 11.5,
                            color: c.textMuted,
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
              ],
              if (formattedTime.isNotEmpty) ...<Widget>[
                const SizedBox(width: 10),
                Text(
                  formattedTime,
                  style: TextStyle(fontSize: 11, color: c.textMuted),
                ),
              ],
            ],
          ),
        ),
      ],
    );
  }
}

class _CheckpointDivider extends StatelessWidget {
  const _CheckpointDivider({
    super.key,
    required this.label,
    required this.phase,
  });

  final String? label;
  final CheckpointPhase phase;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final caption = (label != null && label!.trim().isNotEmpty)
        ? '检查点 · ${label!.trim()}'
        : '检查点 · ${phase.wireValue}';

    return SelectionContainer.disabled(
      child: Padding(
        padding: const EdgeInsets.symmetric(vertical: 4),
        child: Row(
          children: <Widget>[
            const Expanded(child: PigcodeHairline()),
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 10),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  Icon(
                    Icons.bookmark_border_rounded,
                    size: 12.5,
                    color: c.textMuted,
                  ),
                  const SizedBox(width: 4),
                  Text(
                    caption,
                    style: TextStyle(fontSize: 11.5, color: c.textMuted),
                  ),
                ],
              ),
            ),
            const Expanded(child: PigcodeHairline()),
          ],
        ),
      ),
    );
  }
}

class _PlanView extends StatelessWidget {
  const _PlanView({required this.steps});

  final List<PlanStep> steps;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return Container(
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: c.canvas,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: c.hairline, width: 0.5),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          SelectionContainer.disabled(
            child: Row(
              children: <Widget>[
                Icon(Icons.checklist_rounded, size: 15, color: c.textSecondary),
                const SizedBox(width: 6),
                Text(
                  '执行计划',
                  style: TextStyle(
                    fontSize: 12.5,
                    fontWeight: FontWeight.w500,
                    color: c.textPrimary,
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 8),
          for (var i = 0; i < steps.length; i++) ...<Widget>[
            if (i > 0) const SizedBox(height: 6),
            Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Padding(
                  padding: const EdgeInsets.only(top: 2),
                  child: Icon(
                    switch (steps[i].status) {
                      PlanStepStatus.completed => Icons.check_circle_outline,
                      PlanStepStatus.inProgress => Icons.radio_button_checked,
                      PlanStepStatus.skipped => Icons.remove_circle_outline,
                      PlanStepStatus.pending ||
                      PlanStepStatus.unknown => Icons.radio_button_unchecked,
                    },
                    size: 14,
                    color: switch (steps[i].status) {
                      PlanStepStatus.completed => c.success,
                      PlanStepStatus.inProgress => c.textPrimary,
                      _ => c.textMuted,
                    },
                  ),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    steps[i].title,
                    style: TextStyle(
                      fontSize: 13,
                      height: 1.4,
                      color: steps[i].status == PlanStepStatus.completed
                          ? c.textSecondary
                          : c.textPrimary,
                    ),
                  ),
                ),
              ],
            ),
          ],
        ],
      ),
    );
  }
}

class _NoticeBanner extends StatelessWidget {
  const _NoticeBanner({super.key, required this.level, required this.message});

  final NoticeLevel level;
  final String message;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final (Color bg, Color border, Color fg, IconData icon) = switch (level) {
      NoticeLevel.error => (
        c.dangerTint,
        c.dangerBorder,
        c.danger,
        Icons.error_outline_rounded,
      ),
      NoticeLevel.warning => (
        c.warningTint,
        c.warningBorder,
        c.warning,
        Icons.info_outline_rounded,
      ),
      NoticeLevel.info || NoticeLevel.unknown => (
        c.field,
        c.hairline,
        c.textSecondary,
        Icons.info_outline_rounded,
      ),
    };
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 9),
      decoration: BoxDecoration(
        color: bg,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: border, width: 0.5),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Padding(
            padding: const EdgeInsets.only(top: 1),
            child: Icon(icon, size: 15, color: fg),
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              message,
              style: TextStyle(fontSize: 13, height: 1.45, color: fg),
            ),
          ),
        ],
      ),
    );
  }
}

class _PigcodeCodeBlock extends StatefulWidget {
  const _PigcodeCodeBlock({required this.language, required this.code});

  final String language;
  final String code;

  @override
  State<_PigcodeCodeBlock> createState() => _PigcodeCodeBlockState();
}

class _PigcodeCodeBlockState extends State<_PigcodeCodeBlock> {
  bool _copied = false;
  Timer? _resetTimer;

  @override
  void dispose() {
    _resetTimer?.cancel();
    super.dispose();
  }

  Future<void> _copy() async {
    await Clipboard.setData(ClipboardData(text: widget.code));
    if (!mounted) {
      return;
    }
    setState(() {
      _copied = true;
    });
    _resetTimer?.cancel();
    _resetTimer = Timer(const Duration(seconds: 2), () {
      if (mounted) {
        setState(() {
          _copied = false;
        });
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final lang = widget.language.trim().isEmpty
        ? 'code'
        : widget.language.trim();
    final trimmedCode = widget.code.endsWith('\n')
        ? widget.code.substring(0, widget.code.length - 1)
        : widget.code;

    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 6),
      child: Container(
        decoration: BoxDecoration(
          color: c.codeInset,
          borderRadius: BorderRadius.circular(10),
          border: Border.all(color: c.hairline, width: 0.5),
        ),
        clipBehavior: Clip.antiAlias,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            SelectionContainer.disabled(
              child: Container(
                padding: const EdgeInsets.fromLTRB(12, 6, 8, 6),
                decoration: BoxDecoration(
                  border: Border(
                    bottom: BorderSide(color: c.hairline, width: 0.5),
                  ),
                ),
                child: Row(
                  children: <Widget>[
                    Text(
                      lang,
                      style: TextStyle(
                        fontSize: 11.5,
                        fontWeight: FontWeight.w500,
                        color: c.textMuted,
                      ),
                    ),
                    const Spacer(),
                    InkWell(
                      onTap: () => unawaited(_copy()),
                      borderRadius: BorderRadius.circular(6),
                      child: Padding(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 6,
                          vertical: 2,
                        ),
                        child: Row(
                          mainAxisSize: MainAxisSize.min,
                          children: <Widget>[
                            Icon(
                              _copied
                                  ? Icons.check_rounded
                                  : Icons.copy_rounded,
                              size: 13.5,
                              color: _copied ? c.success : c.textMuted,
                            ),
                            const SizedBox(width: 4),
                            Text(
                              _copied ? '已复制' : '复制',
                              style: TextStyle(
                                fontSize: 11.5,
                                color: _copied ? c.success : c.textMuted,
                              ),
                            ),
                          ],
                        ),
                      ),
                    ),
                  ],
                ),
              ),
            ),
            Directionality(
              textDirection: TextDirection.ltr,
              child: SingleChildScrollView(
                scrollDirection: Axis.horizontal,
                padding: const EdgeInsets.all(12),
                child: Text(
                  trimmedCode,
                  style: TextStyle(
                    fontFamily: 'monospace',
                    fontSize: 12.5,
                    height: 1.55,
                    color: c.textPrimary,
                  ),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// Legacy single-event helper retained for direct widget rendering if needed.
class StreamingRunView extends StatelessWidget {
  const StreamingRunView({super.key, required this.streaming});

  final StreamingRunBuffer streaming;

  @override
  Widget build(BuildContext context) {
    final turns = buildTimelineTurns(
      const <ThreadEvent>[],
      streaming: streaming,
    );
    if (turns.isEmpty) {
      return const SizedBox.shrink();
    }
    return TimelineTurnTile(
      key: const ValueKey<String>('thread-streaming-view'),
      turn: turns.first,
    );
  }
}
