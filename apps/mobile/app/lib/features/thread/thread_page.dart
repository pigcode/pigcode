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

/// Thread detail view with pure-`seq` pagination, `gpt_markdown` live streaming,
/// inline approval/question cards, prompt composer, and one-tap run interrupt.
class ThreadPage extends ConsumerStatefulWidget {
  const ThreadPage({super.key, required this.threadId, this.initialSummary});

  final ThreadId threadId;
  final ThreadSummary? initialSummary;

  @override
  ConsumerState<ThreadPage> createState() => _ThreadPageState();
}

class _ThreadPageState extends ConsumerState<ThreadPage> {
  late final TextEditingController _composerController;
  late final ScrollController _scrollController;
  late final ThreadNotifier _threadNotifier;

  @override
  void initState() {
    super.initState();
    _composerController = TextEditingController();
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
    final threadState = ref.watch(threadProvider);
    final connection = ref.watch(connectionProvider);
    final approvalState = ref.watch(approvalProvider);
    final pendingRequests = approvalState.pendingForThread(widget.threadId);
    final summary = threadState.summary ?? widget.initialSummary;
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;

    final String statusSubtitle;
    if (threadState.activeRun != null) {
      statusSubtitle = runStatusLabel(threadState.activeRun!.status);
    } else if (summary != null) {
      statusSubtitle = threadStatusLabel(summary.status);
    } else {
      statusSubtitle = '';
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
        appBar: AppBar(
          title: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Text(
                summary?.title ?? '会话详情',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
              if (statusSubtitle.isNotEmpty)
                Text(
                  statusSubtitle,
                  style: theme.textTheme.labelSmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                  ),
                ),
            ],
          ),
          actions: <Widget>[
            Padding(
              padding: const EdgeInsets.only(right: 12),
              child: ConnectionStatusChip(badge: connection.badge),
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
                  ? const Center(child: CircularProgressIndicator())
                  : _buildTimeline(
                      context,
                      threadState: threadState,
                      approvalState: approvalState,
                      pendingRequests: pendingRequests,
                    ),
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
    required ApprovalState approvalState,
    required List<PendingRequestView> pendingRequests,
  }) {
    final streaming = threadState.streaming;
    final hasStreaming = streaming != null && streaming.hasVisibleContent;
    final hasNothing =
        threadState.events.isEmpty && !hasStreaming && pendingRequests.isEmpty;

    if (hasNothing) {
      return Center(
        child: Text(
          '暂无会话记录，输入内容开始新运行。',
          style: Theme.of(context).textTheme.bodyMedium?.copyWith(
            color: Theme.of(context).colorScheme.onSurfaceVariant,
          ),
        ),
      );
    }

    return ListView(
      key: const ValueKey<String>('thread-timeline-list'),
      controller: _scrollController,
      padding: const EdgeInsets.fromLTRB(16, 12, 16, 16),
      children: <Widget>[
        if (threadState.hasMoreOlder)
          Padding(
            padding: const EdgeInsets.only(bottom: 12),
            child: Center(
              child: OutlinedButton.icon(
                key: const ValueKey<String>('thread-load-older-button'),
                onPressed: threadState.isLoadingOlder
                    ? null
                    : () {
                        unawaited(_threadNotifier.loadOlderEvents());
                      },
                icon: threadState.isLoadingOlder
                    ? const SizedBox(
                        width: 14,
                        height: 14,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.history, size: 18),
                label: Text(
                  threadState.isLoadingOlder ? '正在加载更早记录…' : '加载更早记录',
                ),
              ),
            ),
          ),
        for (final event in threadState.events) ...<Widget>[
          TimelineEventTile(
            key: ValueKey<String>('thread-event-${event.seq}'),
            event: event,
          ),
          const SizedBox(height: 10),
        ],
        if (hasStreaming) ...<Widget>[
          StreamingRunView(streaming: streaming),
          const SizedBox(height: 10),
        ],
        for (final request in pendingRequests) ...<Widget>[
          if (request.kind == PendingRequestKind.approval)
            InlineApprovalCard(
              request: request,
              isSubmitting: approvalState.isSubmitting(request.id),
              onDecision: (decision) {
                unawaited(
                  ref
                      .read(approvalProvider.notifier)
                      .respondApproval(
                        requestId: request.id,
                        decision: decision,
                      ),
                );
              },
            )
          else if (request.kind == PendingRequestKind.question)
            InlineQuestionCard(
              request: request,
              isSubmitting: approvalState.isSubmitting(request.id),
              onSubmit: (answers) {
                unawaited(
                  ref
                      .read(approvalProvider.notifier)
                      .answerQuestion(requestId: request.id, answers: answers),
                );
              },
            ),
          const SizedBox(height: 10),
        ],
      ],
    );
  }

  Widget _buildComposer(
    BuildContext context, {
    required ThreadViewState threadState,
    required bool isConnected,
  }) {
    final scheme = Theme.of(context).colorScheme;
    final canSend =
        isConnected &&
        !threadState.isSending &&
        _composerController.text.trim().isNotEmpty;

    return Container(
      decoration: BoxDecoration(
        color: scheme.surfaceContainerLowest,
        border: Border(top: BorderSide(color: scheme.outlineVariant)),
      ),
      child: SafeArea(
        top: false,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(12, 10, 12, 10),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.end,
            children: <Widget>[
              Expanded(
                child: TextField(
                  key: const ValueKey<String>('thread-composer-input'),
                  controller: _composerController,
                  enabled: isConnected && !threadState.isSending,
                  minLines: 1,
                  maxLines: 4,
                  textInputAction: TextInputAction.newline,
                  onChanged: (_) => setState(() {}),
                  decoration: InputDecoration(
                    hintText: isConnected ? '输入指令发送给 Agent…' : '主机离线，等待重连…',
                  ),
                ),
              ),
              const SizedBox(width: 8),
              if (threadState.isRunActive) ...<Widget>[
                FilledButton.tonalIcon(
                  key: const ValueKey<String>('thread-interrupt-button'),
                  style: FilledButton.styleFrom(
                    backgroundColor: scheme.errorContainer,
                    foregroundColor: scheme.onErrorContainer,
                    padding: const EdgeInsets.symmetric(
                      horizontal: 12,
                      vertical: 12,
                    ),
                  ),
                  onPressed: threadState.isInterrupting || !isConnected
                      ? null
                      : () {
                          unawaited(_threadNotifier.interruptRun());
                        },
                  icon: threadState.isInterrupting
                      ? const SizedBox(
                          width: 16,
                          height: 16,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        )
                      : const Icon(Icons.stop_circle_outlined, size: 18),
                  label: const Text('中断'),
                ),
                const SizedBox(width: 6),
              ],
              IconButton.filled(
                key: const ValueKey<String>('thread-send-button'),
                tooltip: '发送',
                onPressed: canSend ? _send : null,
                icon: threadState.isSending
                    ? const SizedBox(
                        width: 18,
                        height: 18,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.arrow_upward_rounded),
              ),
            ],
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
    final scheme = Theme.of(context).colorScheme;
    final bg = isError ? scheme.errorContainer : scheme.secondaryContainer;
    final fg = isError ? scheme.onErrorContainer : scheme.onSecondaryContainer;
    return Material(
      color: bg,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
        child: Row(
          children: <Widget>[
            Icon(
              isError ? Icons.error_outline : Icons.info_outline,
              size: 16,
              color: fg,
            ),
            const SizedBox(width: 8),
            Expanded(
              child: Text(
                message,
                style: Theme.of(
                  context,
                ).textTheme.bodySmall?.copyWith(color: fg),
              ),
            ),
            if (onClose != null)
              IconButton(
                visualDensity: VisualDensity.compact,
                onPressed: onClose,
                icon: Icon(Icons.close, size: 16, color: fg),
              ),
          ],
        ),
      ),
    );
  }
}
