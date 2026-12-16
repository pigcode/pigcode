import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/empty_state.dart';
import '../../app/theme.dart';
import '../../core/agent_accent_badge.dart';
import '../../core/formatters.dart';
import '../../core/image_attachment_picker.dart';
import '../../state/providers.dart';
import '../approval/approval_card.dart';
import '../approval/question_card.dart';
import '../kb/kb_distill_sheet.dart';
import '../kb/kb_mention_picker.dart';
import '../terminal/terminal_page.dart';
import 'attachment_widgets.dart';
import 'composer_images.dart';
import 'timeline_items.dart';

/// Thread conversation view featuring `SelectionArea` native text selection,
/// unboxed Assistant Markdown, quiet user bubbles, collapsible grouped tool
/// traces, anchored approval/question cards, and a floating pill composer.
class ThreadPage extends ConsumerStatefulWidget {
  const ThreadPage({
    super.key,
    required this.threadId,
    this.initialSummary,
    this.initialBotTask,
    this.verifyThreadState = false,
    this.expandWorkByDefault = false,
    this.expandSummaryGroupsByDefault = false,
  });

  final ThreadId threadId;
  final ThreadSummary? initialSummary;
  final BotTaskSummary? initialBotTask;

  /// Deep links can carry a stale summary. Wait for metadata from the current Host to enable input.
  final bool verifyThreadState;

  /// Optional inspection flag to expand Layer-1 `WorkHeader` sections initially.
  final bool expandWorkByDefault;

  /// Optional inspection flag to expand Layer-2 `SummaryGroup`s initially.
  final bool expandSummaryGroupsByDefault;

  @override
  ConsumerState<ThreadPage> createState() => _ThreadPageState();
}

class _ThreadPageState extends ConsumerState<ThreadPage>
    with ComposerImages<ThreadPage> {
  @override
  ThreadId? get imageThreadId => widget.threadId;

  late final TextEditingController _composerController;
  late final FocusNode _composerFocusNode;
  late final ScrollController _scrollController;
  late final ThreadNotifier _threadNotifier;
  final List<KbMentionRef> _stagedMentions = <KbMentionRef>[];
  bool _composerFocused = false;
  ThreadSummary? _summaryBeforeRestore;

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
            verifyThreadState: widget.verifyThreadState,
          ),
        );
        if (ref.read(kbFeatureEnabledProvider)) {
          _absorbStagedKbMentions();
        }
      }
    });
  }

  void _absorbStagedKbMentions() {
    if (!mounted || composerHost != ref.read(kbProvider).hostId) return;
    final incoming = ref
        .read(kbProvider.notifier)
        .consumeStagedThreadMentions();
    if (incoming.isEmpty || !mounted) {
      return;
    }
    setState(() {
      for (final item in incoming) {
        if (!_stagedMentions.any((m) => m.uniqueKey == item.uniqueKey)) {
          _stagedMentions.add(item);
        }
      }
    });
  }

  ProjectId? get _destinationProject {
    final thread = ref.read(threadProvider);
    return (thread.threadId == widget.threadId
            ? thread.summary?.projectId
            : null) ??
        widget.initialSummary?.projectId ??
        ref.read(sidebarProvider).findThread(widget.threadId)?.projectId;
  }

  Future<void> _pickKbMention() async {
    final picked = await showKbMentionPickerSheet(
      context,
      hostId: composerHost,
      projectId: _destinationProject,
    );
    if (picked == null ||
        !mounted ||
        !targetReady ||
        !ref
            .read(kbProvider)
            .canMention(picked.kbId, composerHost, _destinationProject)) {
      return;
    }
    setState(() {
      if (!_stagedMentions.any((m) => m.uniqueKey == picked.uniqueKey)) {
        _stagedMentions.add(picked);
      }
    });
  }

  Future<void> _distillTurn(TimelineTurn turn, ThreadSummary? summary) async {
    final committed = await showKbDistillSheet(
      context,
      threadId: widget.threadId,
      runId: turn.runId,
      selectedSeq: turn.answerSeq,
      answers: {
        for (final reply in turn.work.whereType<TurnWorkMessage>())
          reply.seq: reply.text,
        ?turn.answerSeq: turn.answer ?? '',
      },
      defaultTitle: summary?.title,
    );
    if (committed != null && mounted) {
      ScaffoldMessenger.of(context)
        ..hideCurrentSnackBar()
        ..showSnackBar(
          SnackBar(
            content: Text(
              '已沉淀到知识库「${kbFilenameStem(committed.summary.relPath)}」',
            ),
            behavior: SnackBarBehavior.floating,
            duration: const Duration(seconds: 2),
          ),
        );
    }
  }

  @override
  void dispose() {
    _composerController.dispose();
    _composerFocusNode.dispose();
    _scrollController.dispose();
    super.dispose();
  }

  Future<void> _send() async {
    if (_stagedMentions.isNotEmpty) {
      final kbState = ref.read(kbProvider);
      final project = _destinationProject;
      if (_stagedMentions.any(
        (item) =>
            item.hostId != composerHost ||
            !kbState.canMention(item.kbId, composerHost, project),
      )) {
        ScaffoldMessenger.of(context).showSnackBar(
          const SnackBar(content: Text('当前会话无法读取引用的知识库，请在桌面端挂载或移除引用。')),
        );
        return;
      }
    }
    final rawText = _composerController.text.trim();
    final sending = List<KbMentionRef>.of(_stagedMentions);
    final text = kbTurnCaption(rawText, sending);
    final uploadedIds = readyImageIds;
    if (uploadedIds == null || (text.isEmpty && uploadedIds.isEmpty)) return;
    final session = ref.read(connectionProvider).rpcSessionId;
    final result = await _threadNotifier.sendMessage(
      text,
      kbRefs: sending.map((m) => m.toWire()).toList(growable: false),
      attachmentIds: uploadedIds,
    );
    if (result != null &&
        mounted &&
        targetReady &&
        session == ref.read(connectionProvider).rpcSessionId) {
      if (_composerController.text.trim() == rawText) {
        _composerController.clear();
      }
      stagedImages.clear();
      imageError = null;
      _stagedMentions.removeWhere(sending.contains);
      setState(() {});
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final scheme = Theme.of(context).colorScheme;
    final kbEnabled = ref.watch(kbFeatureEnabledProvider);
    if (kbEnabled) {
      ref.listen<KbState>(kbProvider, (prev, next) {
        if (next.stagedThreadMentions.isNotEmpty) {
          WidgetsBinding.instance.addPostFrameCallback((_) {
            if (mounted) {
              _absorbStagedKbMentions();
            }
          });
        }
      });
    }
    final threadState = ref.watch(threadProvider);
    final sidebarState = ref.watch(sidebarProvider);
    final connection = ref.watch(connectionProvider);
    watchImageConnection();
    final approvalState = ref.watch(approvalProvider);
    final shouldWatchBots =
        widget.initialBotTask != null || ref.exists(botsProvider);
    final botsState = shouldWatchBots ? ref.watch(botsProvider) : null;
    final summary =
        (threadState.threadId == widget.threadId
            ? threadState.summary
            : null) ??
        widget.initialSummary ??
        sidebarState.findThread(widget.threadId);
    BotTaskSummary? liveBotTask;
    if (botsState != null) {
      for (final tasks in botsState.tasksByBot.values) {
        for (final task in tasks) {
          if (task.threadId == widget.threadId) {
            liveBotTask = task;
            break;
          }
        }
        if (liveBotTask != null) {
          break;
        }
      }
    }
    final botTask = liveBotTask ?? widget.initialBotTask;
    final isBotTaskArchived =
        botTask != null && botTask.state == BotTaskState.archived;
    final isSummaryArchived =
        (summary?.archived ?? false) &&
        !identical(summary, _summaryBeforeRestore);
    final isArchived = isBotTaskArchived || isSummaryArchived;
    final canCompose =
        connection.activeHostId == composerHost &&
        threadState.threadId == widget.threadId &&
        threadState.isSubscribed &&
        (summary != null || botTask != null) &&
        (!widget.verifyThreadState || threadState.summary != null);
    final pendingRequests = canCompose && !isArchived
        ? approvalState.pendingForThread(widget.threadId)
        : const <PendingRequestView>[];
    final isArchivedTopic = botTask?.isArchivedTopic ?? false;
    final isRestoring = botsState?.isArchivingThread(widget.threadId) ?? false;
    final threadInstance = sidebarState.findAgentInstance(
      summary?.defaultInstanceId,
    );
    final instanceLabel = resolveInstanceDisplayLabel(
      instance: threadInstance,
      choices: sidebarState.draftOptions?.instances ?? const [],
      fallbackAgentId: summary?.defaultAgentId,
    );
    final instanceAccentColor = parseHexAccentColor(
      threadInstance?.accentColor,
    );

    final String statusSubtitle;
    final Color statusDotColor;
    final bool statusDotHollow;
    if (isArchived) {
      statusSubtitle = isArchivedTopic ? '历史主话题 · 只读' : '已归档 · 只读';
      statusDotColor = c.textMuted;
      statusDotHollow = true;
    } else if (pendingRequests.isNotEmpty) {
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
      statusSubtitle = threadState.isLoadingInitial ? '正在确认会话状态…' : '';
      statusDotColor = c.textMuted;
      statusDotHollow = true;
    }

    final syncFailed =
        threadState.threadId == widget.threadId &&
        !threadState.isSubscribed &&
        threadState.errorMessage != null;
    final showSyncError = syncFailed && threadState.events.isEmpty;
    final onRetry = connection.isReady && syncFailed
        ? () => unawaited(_threadNotifier.syncNewerEvents())
        : null;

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
                liveBotTask?.title ??
                    summary?.title ??
                    botTask?.title ??
                    '会话详情',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  fontSize: 15.5,
                  fontWeight: FontWeight.w600,
                  color: c.textPrimary,
                ),
              ),
              if (statusSubtitle.isNotEmpty ||
                  instanceLabel.isNotEmpty) ...<Widget>[
                const SizedBox(height: 1),
                Row(
                  children: <Widget>[
                    if (statusSubtitle.isNotEmpty) ...<Widget>[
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
                    if (instanceLabel.isNotEmpty) ...<Widget>[
                      if (statusSubtitle.isNotEmpty)
                        Padding(
                          padding: const EdgeInsets.symmetric(horizontal: 5),
                          child: Text(
                            '·',
                            style: TextStyle(
                              fontSize: 11.5,
                              color: c.textMuted,
                            ),
                          ),
                        ),
                      if (instanceAccentColor != null) ...<Widget>[
                        Container(
                          key: ValueKey<String>(
                            'thread-appbar-accent-${threadInstance!.accentColor!.trim().toLowerCase()}',
                          ),
                          width: 6,
                          height: 6,
                          decoration: BoxDecoration(
                            color: instanceAccentColor,
                            shape: BoxShape.circle,
                          ),
                        ),
                        const SizedBox(width: 4),
                      ],
                      Flexible(
                        child: Text(
                          instanceLabel,
                          key: const ValueKey<String>(
                            'thread-appbar-instance-label',
                          ),
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontSize: 11.5,
                            color: c.textSecondary,
                          ),
                        ),
                      ),
                    ],
                  ],
                ),
              ],
            ],
          ),
          actions: <Widget>[
            if (connection.isReady && summary != null)
              IconButton(
                key: const ValueKey<String>('thread-terminal-button'),
                tooltip: '远程终端',
                visualDensity: VisualDensity.compact,
                onPressed: () {
                  unawaited(
                    Navigator.of(context).push<void>(
                      MaterialPageRoute<void>(
                        builder: (_) => TerminalPage(
                          initialProjectId: summary.projectId,
                          initialWorktreeId: summary.worktreeId,
                        ),
                      ),
                    ),
                  );
                },
                icon: Icon(
                  Icons.terminal_rounded,
                  size: 19,
                  color: c.textSecondary,
                ),
              ),
            Padding(
              padding: const EdgeInsets.only(right: 12),
              child: ConnectionStatusChip(
                badge: connection.badge,
                showBorder: false,
              ),
            ),
          ],
        ),
        body: LayoutBuilder(
          builder: (context, space) {
            final notices = <Widget>[
              if (threadState.errorMessage != null && !showSyncError)
                _InlineAlertStrip(
                  message: threadState.errorMessage!,
                  isError: true,
                  onRetry: onRetry,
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
            ];
            // The scaffold has already subtracted the app bar and keyboard.
            // Reserve space for the conversation even on a short landscape
            // screen with a multi-line draft, attachments and feedback.
            final footerLimits = BoxConstraints(
              maxHeight: space.maxHeight * 0.65,
            );
            return Column(
              children: [
                if (notices.isNotEmpty)
                  ConstrainedBox(
                    constraints: BoxConstraints(
                      maxHeight: space.maxHeight * 0.25,
                    ),
                    child: SingleChildScrollView(
                      primary: false,
                      child: Column(children: notices),
                    ),
                  ),
                Expanded(
                  child: showSyncError
                      ? PigcodeEmptyState(
                          icon: Icons.sync_problem_rounded,
                          title: '会话尚未同步',
                          message: threadState.errorMessage!,
                          action: onRetry == null
                              ? null
                              : FilledButton.icon(
                                  onPressed: onRetry,
                                  icon: const Icon(
                                    Icons.refresh_rounded,
                                    size: 17,
                                  ),
                                  label: const Text('重新同步'),
                                ),
                        )
                      : _buildConversation(
                          context,
                          threadState: threadState,
                          approvalState: approvalState,
                          pendingRequests: pendingRequests,
                          canCompose: canCompose && !isArchived,
                          summary: summary,
                          kbEnabled: kbEnabled,
                          isConnected: connection.isReady,
                        ),
                ),
                if (isArchived || canCompose)
                  ConstrainedBox(
                    constraints: footerLimits,
                    child: SingleChildScrollView(
                      primary: false,
                      reverse: true,
                      child: isArchived
                          ? _buildArchivedReadOnlyBar(
                              context,
                              botTask: botTask,
                              isArchivedTopic: isArchivedTopic,
                              isConnected: connection.isReady,
                              isRestoring: isRestoring,
                            )
                          : _buildComposer(
                              context,
                              inputLimits: footerLimits,
                              threadState: threadState,
                              isConnected: connection.isReady,
                              kbEnabled: kbEnabled,
                            ),
                    ),
                  ),
              ],
            );
          },
        ),
      ),
    );
  }

  Future<void> _restoreArchivedBotTask(BotTaskSummary task) async {
    final summary = ref.read(threadProvider).summary ?? widget.initialSummary;
    final restored = await ref
        .read(botsProvider.notifier)
        .archiveSideTask(
          botId: task.botId,
          threadId: task.threadId,
          archived: false,
        );
    if (restored != null && mounted) {
      setState(() {
        _summaryBeforeRestore = summary;
      });
    }
  }

  Widget _buildArchivedReadOnlyBar(
    BuildContext context, {
    required BotTaskSummary? botTask,
    required bool isArchivedTopic,
    required bool isConnected,
    required bool isRestoring,
  }) {
    final c = PigcodeColors.of(context);
    final title = isArchivedTopic ? '历史主话题已归档（只读）' : '会话已归档（只读）';
    final subtitle = botTask != null
        ? (isArchivedTopic
              ? '当前为只读回访，恢复为侧线程后可继续输入与发送。'
              : '当前为只读回访，恢复为活跃侧线程后可继续输入与发送。')
        : '该会话已归档，仅支持只读浏览历史记录。';
    final actionLabel = isRestoring
        ? '恢复中…'
        : (isArchivedTopic ? '恢复为侧线程' : '恢复侧线程');

    return SafeArea(
      top: false,
      child: Container(
        key: const ValueKey<String>('thread-archived-readonly-banner'),
        width: double.infinity,
        padding: const EdgeInsets.fromLTRB(16, 12, 16, 12),
        decoration: BoxDecoration(
          color: c.canvas,
          border: Border(top: BorderSide(color: c.hairline, width: 0.5)),
        ),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.center,
          children: <Widget>[
            Icon(Icons.inventory_2_outlined, size: 18, color: c.textMuted),
            const SizedBox(width: 10),
            Expanded(
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Text(
                    title,
                    style: TextStyle(
                      fontSize: 13.5,
                      fontWeight: FontWeight.w600,
                      color: c.textPrimary,
                    ),
                  ),
                  const SizedBox(height: 2),
                  Text(
                    subtitle,
                    style: TextStyle(
                      fontSize: 12,
                      color: c.textSecondary,
                      height: 1.35,
                    ),
                  ),
                ],
              ),
            ),
            if (botTask != null) ...<Widget>[
              const SizedBox(width: 10),
              FilledButton.tonal(
                key: const ValueKey<String>('thread-archived-restore-button'),
                onPressed: (isConnected && !isRestoring)
                    ? () => unawaited(_restoreArchivedBotTask(botTask))
                    : null,
                child: Text(actionLabel),
              ),
            ],
          ],
        ),
      ),
    );
  }

  Widget _buildConversation(
    BuildContext context, {
    required ThreadViewState threadState,
    required ApprovalState approvalState,
    required List<PendingRequestView> pendingRequests,
    required bool canCompose,
    required ThreadSummary? summary,
    required bool kbEnabled,
    required bool isConnected,
  }) {
    if (threadState.isLoadingInitial && threadState.events.isEmpty) {
      return Center(
        child: SizedBox(
          width: 22,
          height: 22,
          child: CircularProgressIndicator(
            strokeWidth: 2,
            color: PigcodeColors.of(context).textPrimary,
          ),
        ),
      );
    }
    final timeline = _buildTimeline(
      context,
      threadState: threadState,
      pendingRequests: pendingRequests,
      canCompose: canCompose,
      summary: summary,
      kbEnabled: kbEnabled,
      isConnected: isConnected,
    );
    return LayoutBuilder(
      builder: (context, space) {
        // The keyboard, banners and composer already consumed their space.
        // Keep the dock scrollable inside what remains, even with a tall draft.
        final dockHeight = (MediaQuery.sizeOf(context).height * 0.52)
            .clamp(0.0, space.maxHeight * 0.8)
            .toDouble();
        final conversation = Column(
          children: [
            Expanded(child: timeline),
            if (pendingRequests.isNotEmpty)
              _buildAnchoredPendingDock(
                context,
                maxDockHeight: dockHeight,
                approvalState: approvalState,
                pendingRequests: pendingRequests,
              ),
          ],
        );
        // In landscape there may only be room for a single action above
        // the keyboard. Keep the forms mounted so unfinished answers survive.
        final compact =
            _composerFocused &&
            pendingRequests.isNotEmpty &&
            space.maxHeight < 96;
        return Stack(
          fit: StackFit.expand,
          children: [
            Offstage(offstage: compact, child: conversation),
            if (compact)
              TextButton.icon(
                key: const ValueKey<String>('thread-show-pending'),
                onPressed: _composerFocusNode.unfocus,
                icon: const Icon(Icons.keyboard_hide_outlined, size: 17),
                label: Text(
                  pendingRequests.first.kind == PendingRequestKind.question
                      ? '收起键盘，查看提问'
                      : '收起键盘，查看审批',
                ),
              ),
          ],
        );
      },
    );
  }

  Widget _buildTimeline(
    BuildContext context, {
    required ThreadViewState threadState,
    required bool canCompose,
    required List<PendingRequestView> pendingRequests,
    required ThreadSummary? summary,
    required bool kbEnabled,
    required bool isConnected,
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
            canCompose ? '发送第一条消息，开始会话' : '暂无会话记录',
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
              attachmentCache: threadState.attachmentCache,
              onLoadAttachment: (id, {bool forceRetry = false}) {
                unawaited(
                  _threadNotifier.loadAttachment(id, forceRetry: forceRetry),
                );
              },
              onDistillTurn: (kbEnabled && isConnected)
                  ? (turn) => unawaited(_distillTurn(turn, summary))
                  : null,
            ),
          ],
        ],
      ),
    );
  }

  Widget _buildAnchoredPendingDock(
    BuildContext context, {
    required double maxDockHeight,
    required ApprovalState approvalState,
    required List<PendingRequestView> pendingRequests,
  }) {
    final c = PigcodeColors.of(context);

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
                    key: ValueKey(pendingRequests[i].id),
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
                    onDecisionWithDetails: (decision, {String? reason}) {
                      unawaited(
                        ref
                            .read(approvalProvider.notifier)
                            .respondApproval(
                              requestId: pendingRequests[i].id,
                              decision: decision,
                              reason: reason,
                            ),
                      );
                    },
                  )
                else if (pendingRequests[i].kind == PendingRequestKind.question)
                  InlineQuestionCard(
                    key: ValueKey(pendingRequests[i].id),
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
    required BoxConstraints inputLimits,
    required ThreadViewState threadState,
    required bool isConnected,
    required bool kbEnabled,
  }) {
    final c = PigcodeColors.of(context);
    final hasText =
        _composerController.text.trim().isNotEmpty ||
        _stagedMentions.isNotEmpty;
    final imageIds = readyImageIds;
    final hasReadyAttachments = imageIds?.isNotEmpty == true;
    final canAttach =
        isConnected &&
        !threadState.isSending &&
        stagedImages.length < mobileMaxComposerAttachments;
    final canSend =
        isConnected &&
        !threadState.isSending &&
        imageIds != null &&
        (hasText || hasReadyAttachments);
    final showStop = threadState.isRunActive;
    final showSend = !showStop || hasText || hasReadyAttachments;

    return SafeArea(
      top: false,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          if (imageError != null)
            _InlineAlertStrip(
              message: imageError!,
              isError: true,
              onClose: () => setState(() => imageError = null),
            ),
          if (_stagedMentions.isNotEmpty)
            StagedKbMentionsStrip(
              mentions: _stagedMentions,
              onRemove: (item) {
                setState(() {
                  _stagedMentions.removeWhere(
                    (m) => m.uniqueKey == item.uniqueKey,
                  );
                });
              },
            ),
          if (stagedImages.isNotEmpty)
            StagedAttachmentStrip(
              attachments: stagedImages,
              onRemove: threadState.isSending ? null : removeImage,
              onRetry: targetReady ? retryImage : null,
            ),
          Container(
            constraints: inputLimits,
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
              padding: const EdgeInsets.fromLTRB(6, 4, 6, 4),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.end,
                children: <Widget>[
                  Padding(
                    padding: const EdgeInsets.only(bottom: 2),
                    child: _ComposerCircleButton(
                      key: const ValueKey<String>('thread-attach-image-button'),
                      tooltip: '添加图片',
                      backgroundColor: Colors.transparent,
                      foregroundColor: canAttach
                          ? c.textSecondary
                          : c.textMuted,
                      enabled: canAttach,
                      loading: false,
                      icon: Icons.add_photo_alternate_outlined,
                      iconSize: 20,
                      onTap: () => unawaited(pickImages()),
                    ),
                  ),
                  if (kbEnabled) ...<Widget>[
                    Padding(
                      padding: const EdgeInsets.only(bottom: 2),
                      child: _ComposerCircleButton(
                        key: const ValueKey<String>('thread-kb-mention-button'),
                        tooltip: '引用知识库 (@)',
                        backgroundColor: Colors.transparent,
                        foregroundColor: isConnected && !threadState.isSending
                            ? c.textSecondary
                            : c.textMuted,
                        enabled: isConnected && !threadState.isSending,
                        loading: false,
                        icon: Icons.alternate_email_rounded,
                        iconSize: 19,
                        onTap: () => unawaited(_pickKbMention()),
                      ),
                    ),
                  ],
                  const SizedBox(width: 4),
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
                            key: const ValueKey<String>(
                              'thread-interrupt-button',
                            ),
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
                            foregroundColor: canSend
                                ? c.primaryFg
                                : c.textMuted,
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
        ],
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
    this.onRetry,
    this.onClose,
  });

  final String message;
  final bool isError;
  final VoidCallback? onRetry;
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
          if (onRetry != null)
            TextButton(onPressed: onRetry, child: const Text('重新同步')),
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
