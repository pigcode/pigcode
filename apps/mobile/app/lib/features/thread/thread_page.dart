import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import '../../state/providers.dart';
import '../approval/approval_card.dart';
import '../approval/question_card.dart';
import 'timeline_items.dart';

/// Thread conversation view featuring `SelectionArea` native text selection,
/// unboxed Assistant Markdown, quiet user bubbles, collapsible grouped tool
/// traces, anchored approval/question cards, and a floating pill composer.
class ThreadPage extends ConsumerStatefulWidget {
  const ThreadPage({
    super.key,
    required this.threadId,
    this.initialSummary,
    this.expandWorkByDefault = false,
    this.expandSummaryGroupsByDefault = false,
  });

  final ThreadId threadId;
  final ThreadSummary? initialSummary;

  /// Optional inspection flag to expand Layer-1 `WorkHeader` sections initially.
  final bool expandWorkByDefault;

  /// Optional inspection flag to expand Layer-2 `SummaryGroup`s initially.
  final bool expandSummaryGroupsByDefault;

  @override
  ConsumerState<ThreadPage> createState() => _ThreadPageState();
}

class _ThreadPageState extends ConsumerState<ThreadPage> {
  late final TextEditingController _composerController;
  late final FocusNode _composerFocusNode;
  late final ScrollController _scrollController;
  late final ThreadNotifier _threadNotifier;
  bool _composerFocused = false;

  @override
  void initState() {
    super.initState();
    _composerController = TextEditingController();
    _composerFocusNode = FocusNode()
      ..addListener(() {
        if (mounted) {
          setState(() {
            _composerFocused = _composerFocusNode.hasFocus;
          });
        }
      });
    _scrollController = ScrollController();
    _threadNotifier = ref.read(threadProvider.notifier);
    Future<void>.microtask(() {
      if (mounted) {
        unawaited(
          _threadNotifier.openThread(
            widget.threadId,
            initialSummary: widget.initialSummary,
          ),
        );
      }
    });
  }

  @override
  void dispose() {
    _composerController.dispose();
    _composerFocusNode.dispose();
    _scrollController.dispose();
    super.dispose();
  }

  Future<void> _send() async {
    final text = _composerController.text.trim();
    if (text.isEmpty) {
      return;
    }
    final result = await _threadNotifier.sendMessage(text);
    if (result != null && mounted) {
      _composerController.clear();
      setState(() {});
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final scheme = Theme.of(context).colorScheme;
    final threadState = ref.watch(threadProvider);
    final connection = ref.watch(connectionProvider);
    final approvalState = ref.watch(approvalProvider);
    final pendingRequests = approvalState.pendingForThread(widget.threadId);
    final summary = threadState.summary ?? widget.initialSummary;

    final String statusSubtitle;
    final Color statusDotColor;
    final bool statusDotHollow;
    if (pendingRequests.isNotEmpty) {
      statusSubtitle = pendingRequests.first.kind == PendingRequestKind.question
          ? '等待回答提问'
          : '等待工具审批';
      statusDotColor = c.warning;
      statusDotHollow = false;
    } else if (threadState.activeRun != null) {
      statusSubtitle = runStatusLabel(threadState.activeRun!.status);
      statusDotColor = switch (threadState.activeRun!.status) {
        RunStatus.running || RunStatus.queued => c.success,
        RunStatus.waitingApproval || RunStatus.waitingInput => c.warning,
        RunStatus.failed => c.danger,
        _ => c.textMuted,
      };
      statusDotHollow = false;
    } else if (summary != null) {
      statusSubtitle = threadStatusLabel(summary.status);
      statusDotColor = threadStatusColor(summary.status, scheme);
      statusDotHollow = threadStatusDotHollow(summary.status);
    } else {
      statusSubtitle = '';
      statusDotColor = c.textMuted;
      statusDotHollow = true;
    }

    return PopScope(
      onPopInvokedWithResult: (didPop, _) {
        if (didPop) {
          unawaited(
            Future<void>.microtask(
              () => _threadNotifier.closeThreadIfMatches(widget.threadId),
            ),
          );
        }
      },
      child: Scaffold(
        backgroundColor: c.canvas,
        appBar: AppBar(
          backgroundColor: c.canvas,
          surfaceTintColor: Colors.transparent,
          elevation: 0,
          scrolledUnderElevation: 0,
          titleSpacing: Navigator.canPop(context) ? 0 : 16,
          title: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Text(
                summary?.title ?? '会话详情',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  fontSize: 15.5,
                  fontWeight: FontWeight.w600,
                  color: c.textPrimary,
                ),
              ),
              if (statusSubtitle.isNotEmpty) ...<Widget>[
                const SizedBox(height: 1),
                Row(
                  children: <Widget>[
                    PigcodeStatusDot(
                      color: statusDotColor,
                      hollow: statusDotHollow,
                      size: 5.5,
                    ),
                    const SizedBox(width: 5),
                    Flexible(
                      child: Text(
                        statusSubtitle,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(fontSize: 11.5, color: c.textMuted),
                      ),
                    ),
                  ],
                ),
              ],
            ],
          ),
          actions: <Widget>[
            Padding(
              padding: const EdgeInsets.only(right: 12),
              child: ConnectionStatusChip(
                badge: connection.badge,
                showBorder: false,
              ),
            ),
          ],
        ),
        body: Column(
          children: <Widget>[
            if (threadState.errorMessage != null)
              _InlineAlertStrip(
                message: threadState.errorMessage!,
                isError: true,
              ),
            if (approvalState.errorMessage != null)
              _InlineAlertStrip(
                message: approvalState.errorMessage!,
                isError: true,
                onClose: () =>
                    ref.read(approvalProvider.notifier).clearFeedback(),
              )
            else if (approvalState.lastFeedback != null)
              _InlineAlertStrip(
                message: approvalState.lastFeedback!,
                isError: false,
                onClose: () =>
                    ref.read(approvalProvider.notifier).clearFeedback(),
              ),
            Expanded(
              child: threadState.isLoadingInitial && threadState.events.isEmpty
                  ? Center(
                      child: SizedBox(
                        width: 22,
                        height: 22,
                        child: CircularProgressIndicator(
                          strokeWidth: 2,
                          color: c.textPrimary,
                        ),
                      ),
                    )
                  : _buildTimeline(
                      context,
                      threadState: threadState,
                      pendingRequests: pendingRequests,
                    ),
            ),
            if (pendingRequests.isNotEmpty)
              _buildAnchoredPendingDock(
                context,
                approvalState: approvalState,
                pendingRequests: pendingRequests,
              ),
            _buildComposer(
              context,
              threadState: threadState,
              isConnected: connection.isReady,
            ),
          ],
        ),
      ),
    );
  }

  Widget _buildTimeline(
    BuildContext context, {
    required ThreadViewState threadState,
    required List<PendingRequestView> pendingRequests,
  }) {
    final c = PigcodeColors.of(context);
    final turns = buildTimelineTurns(
      threadState.events,
      pendingRequests: pendingRequests,
      streaming: threadState.streaming,
      activeRun: threadState.activeRun,
    );
    final hasNothing = turns.isEmpty && pendingRequests.isEmpty;

    if (hasNothing) {
      return Center(
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 28),
          child: Text(
            '暂无会话记录，输入内容开始新运行',
            textAlign: TextAlign.center,
            style: TextStyle(fontSize: 13.5, color: c.textMuted),
          ),
        ),
      );
    }

    final nowProvider = ref.read(clockProvider);

    return SelectionArea(
      child: ListView(
        key: const ValueKey<String>('thread-timeline-list'),
        controller: _scrollController,
        padding: const EdgeInsets.fromLTRB(16, 16, 16, 16),
        children: <Widget>[
          if (threadState.hasMoreOlder)
            SelectionContainer.disabled(
              child: Padding(
                padding: const EdgeInsets.only(bottom: 16),
                child: Center(
                  child: OutlinedButton.icon(
                    key: const ValueKey<String>('thread-load-older-button'),
                    style: OutlinedButton.styleFrom(
                      foregroundColor: c.textSecondary,
                      side: BorderSide(color: c.hairline, width: 0.5),
                      shape: const StadiumBorder(),
                      padding: const EdgeInsets.symmetric(
                        horizontal: 14,
                        vertical: 6,
                      ),
                      minimumSize: const Size(0, 32),
                    ),
                    onPressed: threadState.isLoadingOlder
                        ? null
                        : () {
                            unawaited(_threadNotifier.loadOlderEvents());
                          },
                    icon: threadState.isLoadingOlder
                        ? SizedBox(
                            width: 13,
                            height: 13,
                            child: CircularProgressIndicator(
                              strokeWidth: 1.8,
                              color: c.textSecondary,
                            ),
                          )
                        : const Icon(Icons.history_rounded, size: 15),
                    label: Text(
                      threadState.isLoadingOlder ? '正在加载更早记录…' : '加载更早记录',
                      style: const TextStyle(fontSize: 12.5),
                    ),
                  ),
                ),
              ),
            ),
          for (var i = 0; i < turns.length; i++) ...<Widget>[
            if (i > 0) const SizedBox(height: 24),
            TimelineTurnTile(
              key: ValueKey<String>('timeline-turn-${turns[i].key}'),
              turn: turns[i],
              nowProvider: nowProvider,
              forceExpandWork: widget.expandWorkByDefault,
              forceExpandSummaryGroups: widget.expandSummaryGroupsByDefault,
            ),
          ],
        ],
      ),
    );
  }

  Widget _buildAnchoredPendingDock(
    BuildContext context, {
    required ApprovalState approvalState,
    required List<PendingRequestView> pendingRequests,
  }) {
    final c = PigcodeColors.of(context);
    final maxDockHeight = MediaQuery.sizeOf(context).height * 0.52;

    return Container(
      decoration: BoxDecoration(
        color: c.canvas,
        border: Border(top: BorderSide(color: c.hairline, width: 0.5)),
      ),
      child: ConstrainedBox(
        constraints: BoxConstraints(maxHeight: maxDockHeight),
        child: SingleChildScrollView(
          key: const ValueKey<String>('thread-pending-dock'),
          padding: const EdgeInsets.fromLTRB(14, 10, 14, 4),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: <Widget>[
              for (var i = 0; i < pendingRequests.length; i++) ...<Widget>[
                if (i > 0) const SizedBox(height: 8),
                if (pendingRequests[i].kind == PendingRequestKind.approval)
                  InlineApprovalCard(
                    request: pendingRequests[i],
                    isSubmitting: approvalState.isSubmitting(
                      pendingRequests[i].id,
                    ),
                    onDecision: (decision) {
                      unawaited(
                        ref
                            .read(approvalProvider.notifier)
                            .respondApproval(
                              requestId: pendingRequests[i].id,
                              decision: decision,
                            ),
                      );
                    },
                  )
                else if (pendingRequests[i].kind == PendingRequestKind.question)
                  InlineQuestionCard(
                    request: pendingRequests[i],
                    isSubmitting: approvalState.isSubmitting(
                      pendingRequests[i].id,
                    ),
                    onSubmit: (answers) {
                      unawaited(
                        ref
                            .read(approvalProvider.notifier)
                            .answerQuestion(
                              requestId: pendingRequests[i].id,
                              answers: answers,
                            ),
                      );
                    },
                  ),
              ],
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildComposer(
    BuildContext context, {
    required ThreadViewState threadState,
    required bool isConnected,
  }) {
    final c = PigcodeColors.of(context);
    final hasText = _composerController.text.trim().isNotEmpty;
    final canSend = isConnected && !threadState.isSending && hasText;
    final showStop = threadState.isRunActive;
    final showSend = !showStop || hasText;

    return SafeArea(
      top: false,
      child: Padding(
        padding: const EdgeInsets.fromLTRB(14, 8, 14, 10),
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 140),
          decoration: BoxDecoration(
            color: c.field,
            borderRadius: BorderRadius.circular(24),
            border: Border.all(
              color: _composerFocused ? c.focusBorder : c.controlBorder,
              width: _composerFocused ? 0.9 : 0.5,
            ),
          ),
          padding: const EdgeInsets.fromLTRB(16, 4, 6, 4),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.end,
            children: <Widget>[
              Expanded(
                child: TextField(
                  key: const ValueKey<String>('thread-composer-input'),
                  controller: _composerController,
                  focusNode: _composerFocusNode,
                  enabled: isConnected && !threadState.isSending,
                  minLines: 1,
                  maxLines: 5,
                  textInputAction: TextInputAction.newline,
                  onChanged: (_) => setState(() {}),
                  style: TextStyle(
                    fontSize: 15,
                    height: 1.4,
                    color: c.textPrimary,
                  ),
                  decoration: InputDecoration(
                    hintText: isConnected ? '接着说…' : '主机离线，等待重连…',
                    hintStyle: TextStyle(fontSize: 15, color: c.textMuted),
                    filled: false,
                    isDense: true,
                    contentPadding: const EdgeInsets.symmetric(vertical: 8),
                    border: InputBorder.none,
                    enabledBorder: InputBorder.none,
                    focusedBorder: InputBorder.none,
                    disabledBorder: InputBorder.none,
                  ),
                ),
              ),
              const SizedBox(width: 8),
              Padding(
                padding: const EdgeInsets.only(bottom: 2),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: <Widget>[
                    if (showStop) ...<Widget>[
                      _ComposerCircleButton(
                        key: const ValueKey<String>('thread-interrupt-button'),
                        tooltip: '中断运行',
                        backgroundColor: c.primaryBg,
                        foregroundColor: c.primaryFg,
                        enabled: !threadState.isInterrupting && isConnected,
                        loading: threadState.isInterrupting,
                        icon: Icons.stop_rounded,
                        iconSize: 16,
                        onTap: () {
                          unawaited(_threadNotifier.interruptRun());
                        },
                      ),
                      if (showSend) const SizedBox(width: 6),
                    ],
                    if (showSend)
                      _ComposerCircleButton(
                        key: const ValueKey<String>('thread-send-button'),
                        tooltip: '发送',
                        backgroundColor: canSend ? c.primaryBg : c.selected,
                        foregroundColor: canSend ? c.primaryFg : c.textMuted,
                        enabled: canSend,
                        loading: threadState.isSending,
                        icon: Icons.arrow_upward_rounded,
                        iconSize: 18,
                        onTap: () => unawaited(_send()),
                      ),
                  ],
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _ComposerCircleButton extends StatelessWidget {
  const _ComposerCircleButton({
    super.key,
    required this.tooltip,
    required this.backgroundColor,
    required this.foregroundColor,
    required this.enabled,
    required this.loading,
    required this.icon,
    required this.iconSize,
    required this.onTap,
  });

  final String tooltip;
  final Color backgroundColor;
  final Color foregroundColor;
  final bool enabled;
  final bool loading;
  final IconData icon;
  final double iconSize;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    return Tooltip(
      message: tooltip,
      child: Material(
        color: backgroundColor,
        shape: const CircleBorder(),
        child: InkWell(
          onTap: enabled ? onTap : null,
          customBorder: const CircleBorder(),
          child: SizedBox(
            width: 34,
            height: 34,
            child: Center(
              child: loading
                  ? SizedBox(
                      width: 15,
                      height: 15,
                      child: CircularProgressIndicator(
                        strokeWidth: 1.8,
                        color: foregroundColor,
                      ),
                    )
                  : Icon(icon, size: iconSize, color: foregroundColor),
            ),
          ),
        ),
      ),
    );
  }
}

class _InlineAlertStrip extends StatelessWidget {
  const _InlineAlertStrip({
    required this.message,
    required this.isError,
    this.onClose,
  });

  final String message;
  final bool isError;
  final VoidCallback? onClose;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final bg = isError ? c.dangerTint : c.field;
    final fg = isError ? c.danger : c.textSecondary;
    return Container(
      decoration: BoxDecoration(
        color: bg,
        border: Border(bottom: BorderSide(color: c.hairline, width: 0.5)),
      ),
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
      child: Row(
        children: <Widget>[
          Icon(
            isError ? Icons.error_outline_rounded : Icons.check_circle_outline,
            size: 15,
            color: fg,
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Text(message, style: TextStyle(fontSize: 12.5, color: fg)),
          ),
          if (onClose != null)
            IconButton(
              visualDensity: VisualDensity.compact,
              constraints: const BoxConstraints(minWidth: 28, minHeight: 28),
              padding: EdgeInsets.zero,
              onPressed: onClose,
              icon: Icon(Icons.close_rounded, size: 15, color: fg),
            ),
        ],
      ),
    );
  }
}
