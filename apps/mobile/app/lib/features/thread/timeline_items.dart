import 'package:flutter/material.dart';
import 'package:gpt_markdown/gpt_markdown.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../core/formatters.dart';
import '../../state/thread.dart';

/// Renders a single persisted [ThreadEvent] inside the thread timeline.
class TimelineEventTile extends StatelessWidget {
  const TimelineEventTile({super.key, required this.event});

  final ThreadEvent event;

  @override
  Widget build(BuildContext context) {
    final payload = event.payload;
    return switch (payload) {
      ThreadEventPayloadMessageUser(:final text) => _UserMessageBubble(
        text: text,
        timestamp: event.createdAt,
      ),
      ThreadEventPayloadMessageAssistant(:final text) =>
        _AssistantMessageBubble(text: text, timestamp: event.createdAt),
      ThreadEventPayloadReasoning(:final text) => _ReasoningCard(text: text),
      ThreadEventPayloadToolStarted() => _ToolStartedCard(payload: payload),
      ThreadEventPayloadToolCompleted() => _ToolCompletedCard(payload: payload),
      ThreadEventPayloadSubagentStarted(:final name, :final prompt) =>
        _StatusChipRow(
          icon: Icons.account_tree_outlined,
          text:
              '子 Agent 开始：${name ?? '未命名'}${prompt != null ? ' · $prompt' : ''}',
        ),
      ThreadEventPayloadSubagentCompleted(:final isError, :final summary) =>
        _StatusChipRow(
          icon: isError ? Icons.error_outline : Icons.check_circle_outline,
          text:
              '子 Agent ${isError ? '失败' : '完成'}${summary != null ? '：$summary' : ''}',
          isError: isError,
        ),
      ThreadEventPayloadPlanUpdated(:final steps) => _PlanCard(steps: steps),
      ThreadEventPayloadApprovalRequested(:final approval) => _StatusChipRow(
        icon: Icons.verified_user_outlined,
        text: '请求工具审批：${approval.toolName}',
      ),
      ThreadEventPayloadApprovalResolved(:final decision) => _StatusChipRow(
        icon: decision == ApprovalDecision.deny
            ? Icons.block_outlined
            : Icons.check_circle_outline,
        text: '审批结果：${approvalDecisionLabel(decision)}',
        isError: decision == ApprovalDecision.deny,
      ),
      ThreadEventPayloadQuestionRequested(:final questions) => _StatusChipRow(
        icon: Icons.help_outline,
        text: 'Agent 发起提问（${questions.length} 项）',
      ),
      ThreadEventPayloadQuestionAnswered(:final answers) => _StatusChipRow(
        icon: Icons.forum_outlined,
        text: '已回答提问（${answers.length} 项）',
      ),
      ThreadEventPayloadCheckpointCreated(:final label, :final phase) =>
        _StatusChipRow(
          icon: Icons.bookmark_added_outlined,
          text:
              '已创建检查点（${phase.wireValue}）${label != null && label.isNotEmpty ? ' · $label' : ''}',
        ),
      ThreadEventPayloadNotice(:final level, :final message) => _NoticeBanner(
        level: level ?? NoticeLevel.info,
        message: message,
      ),
      ThreadEventPayloadRunQueued() => const _StatusChipRow(
        icon: Icons.schedule,
        text: '运行已入队，等待主机调度',
      ),
      ThreadEventPayloadRunStarted(:final modelId) => _StatusChipRow(
        icon: Icons.play_arrow_rounded,
        text: modelId != null && modelId.isNotEmpty ? '开始运行（$modelId）' : '开始运行',
      ),
      ThreadEventPayloadRunCompleted() => const _StatusChipRow(
        icon: Icons.check_circle_outline,
        text: '本轮运行已完成',
      ),
      ThreadEventPayloadRunFailed(:final message) => _NoticeBanner(
        level: NoticeLevel.error,
        message: '运行失败：$message',
      ),
      ThreadEventPayloadRunInterrupted(:final reason) => _NoticeBanner(
        level: NoticeLevel.warning,
        message: reason != null && reason.isNotEmpty
            ? '运行已中断：$reason'
            : '运行已中断',
      ),
      ThreadEventPayloadUnknown(:final rawKind) => _StatusChipRow(
        icon: Icons.info_outline,
        text: '未识别事件（$rawKind）',
      ),
    };
  }
}

/// Renders live incremental `thread.delta` output via `gpt_markdown`.
class StreamingRunView extends StatelessWidget {
  const StreamingRunView({super.key, required this.streaming});

  final StreamingRunBuffer streaming;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;

    return Column(
      key: const ValueKey<String>('thread-streaming-view'),
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (streaming.reasoning.isNotEmpty) ...<Widget>[
          _ReasoningCard(text: streaming.reasoning, initiallyExpanded: true),
          const SizedBox(height: 8),
        ],
        for (final entry in streaming.toolOutputs.entries)
          if (entry.value.isNotEmpty) ...<Widget>[
            Card(
              color: scheme.surfaceContainerLow,
              child: Padding(
                padding: const EdgeInsets.all(12),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Row(
                      children: <Widget>[
                        const SizedBox(
                          width: 14,
                          height: 14,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        ),
                        const SizedBox(width: 8),
                        Text(
                          '工具输出流（${entry.key}）',
                          style: theme.textTheme.labelMedium?.copyWith(
                            fontFamily: 'monospace',
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                      ],
                    ),
                    const SizedBox(height: 8),
                    SelectableText(
                      entry.value,
                      style: theme.textTheme.bodySmall?.copyWith(
                        fontFamily: 'monospace',
                      ),
                    ),
                  ],
                ),
              ),
            ),
            const SizedBox(height: 8),
          ],
        if (streaming.text.isNotEmpty)
          Card(
            key: const ValueKey<String>('streaming-assistant-bubble'),
            color: scheme.surfaceContainerLowest,
            shape: RoundedRectangleBorder(
              borderRadius: BorderRadius.circular(14),
              side: BorderSide(color: scheme.primary.withValues(alpha: 0.35)),
            ),
            child: Padding(
              padding: const EdgeInsets.all(14),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Row(
                    children: <Widget>[
                      Icon(
                        Icons.auto_awesome_outlined,
                        size: 16,
                        color: scheme.primary,
                      ),
                      const SizedBox(width: 6),
                      Text(
                        'Agent · 实时输出中',
                        style: theme.textTheme.labelMedium?.copyWith(
                          color: scheme.primary,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 8),
                  GptMarkdown(
                    streaming.text,
                    style: theme.textTheme.bodyMedium,
                  ),
                ],
              ),
            ),
          ),
      ],
    );
  }
}

class _UserMessageBubble extends StatelessWidget {
  const _UserMessageBubble({required this.text, required this.timestamp});

  final String text;
  final String timestamp;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final formattedTime = formatTimestampShort(timestamp);

    return Align(
      alignment: Alignment.centerRight,
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 520),
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
          decoration: BoxDecoration(
            color: scheme.primaryContainer,
            borderRadius: const BorderRadius.only(
              topLeft: Radius.circular(14),
              topRight: Radius.circular(14),
              bottomLeft: Radius.circular(14),
              bottomRight: Radius.circular(4),
            ),
          ),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.end,
            children: <Widget>[
              SelectableText(
                text,
                style: theme.textTheme.bodyMedium?.copyWith(
                  color: scheme.onPrimaryContainer,
                ),
              ),
              if (formattedTime.isNotEmpty) ...<Widget>[
                const SizedBox(height: 4),
                Text(
                  formattedTime,
                  style: theme.textTheme.labelSmall?.copyWith(
                    color: scheme.onPrimaryContainer.withValues(alpha: 0.7),
                  ),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _AssistantMessageBubble extends StatelessWidget {
  const _AssistantMessageBubble({required this.text, required this.timestamp});

  final String text;
  final String timestamp;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final formattedTime = formatTimestampShort(timestamp);

    return Card(
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Row(
              children: <Widget>[
                Icon(Icons.smart_toy_outlined, size: 16, color: scheme.primary),
                const SizedBox(width: 6),
                Text(
                  'Agent',
                  style: theme.textTheme.labelMedium?.copyWith(
                    fontWeight: FontWeight.w600,
                    color: scheme.primary,
                  ),
                ),
                const Spacer(),
                if (formattedTime.isNotEmpty)
                  Text(
                    formattedTime,
                    style: theme.textTheme.labelSmall?.copyWith(
                      color: scheme.onSurfaceVariant,
                    ),
                  ),
              ],
            ),
            const SizedBox(height: 8),
            GptMarkdown(text, style: theme.textTheme.bodyMedium),
          ],
        ),
      ),
    );
  }
}

class _ReasoningCard extends StatefulWidget {
  const _ReasoningCard({required this.text, this.initiallyExpanded = false});

  final String text;
  final bool initiallyExpanded;

  @override
  State<_ReasoningCard> createState() => _ReasoningCardState();
}

class _ReasoningCardState extends State<_ReasoningCard> {
  late bool _expanded;

  @override
  void initState() {
    super.initState();
    _expanded = widget.initiallyExpanded;
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    return Card(
      color: scheme.surfaceContainerLow,
      child: InkWell(
        onTap: () {
          setState(() {
            _expanded = !_expanded;
          });
        },
        borderRadius: BorderRadius.circular(14),
        child: Padding(
          padding: const EdgeInsets.all(12),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Row(
                children: <Widget>[
                  Icon(
                    Icons.psychology_outlined,
                    size: 16,
                    color: scheme.onSurfaceVariant,
                  ),
                  const SizedBox(width: 6),
                  Text(
                    '思考过程',
                    style: theme.textTheme.labelMedium?.copyWith(
                      color: scheme.onSurfaceVariant,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  const Spacer(),
                  Icon(
                    _expanded ? Icons.expand_less : Icons.expand_more,
                    size: 18,
                    color: scheme.onSurfaceVariant,
                  ),
                ],
              ),
              if (_expanded) ...<Widget>[
                const SizedBox(height: 8),
                SelectableText(
                  widget.text,
                  style: theme.textTheme.bodySmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                  ),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _ToolStartedCard extends StatefulWidget {
  const _ToolStartedCard({required this.payload});

  final ThreadEventPayloadToolStarted payload;

  @override
  State<_ToolStartedCard> createState() => _ToolStartedCardState();
}

class _ToolStartedCardState extends State<_ToolStartedCard> {
  bool _expanded = false;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final formattedInput = formatCompactJson(widget.payload.input);

    return Card(
      color: scheme.surfaceContainerLow,
      child: Padding(
        padding: const EdgeInsets.all(12),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Row(
              children: <Widget>[
                Icon(Icons.build_outlined, size: 16, color: scheme.secondary),
                const SizedBox(width: 6),
                Expanded(
                  child: Text(
                    '调用工具 · ${widget.payload.toolName}',
                    style: theme.textTheme.labelMedium?.copyWith(
                      fontFamily: 'monospace',
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ),
                if (formattedInput.isNotEmpty)
                  IconButton(
                    visualDensity: VisualDensity.compact,
                    onPressed: () {
                      setState(() {
                        _expanded = !_expanded;
                      });
                    },
                    icon: Icon(
                      _expanded ? Icons.expand_less : Icons.expand_more,
                      size: 18,
                    ),
                  ),
              ],
            ),
            if (widget.payload.summary != null &&
                widget.payload.summary!.trim().isNotEmpty) ...<Widget>[
              const SizedBox(height: 4),
              Text(
                widget.payload.summary!,
                style: theme.textTheme.bodySmall?.copyWith(
                  color: scheme.onSurfaceVariant,
                ),
              ),
            ],
            if (_expanded && formattedInput.isNotEmpty) ...<Widget>[
              const SizedBox(height: 8),
              Container(
                width: double.infinity,
                padding: const EdgeInsets.all(8),
                decoration: BoxDecoration(
                  color: scheme.surfaceContainerHighest,
                  borderRadius: BorderRadius.circular(8),
                ),
                child: SelectableText(
                  formattedInput,
                  style: theme.textTheme.bodySmall?.copyWith(
                    fontFamily: 'monospace',
                  ),
                ),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

class _ToolCompletedCard extends StatefulWidget {
  const _ToolCompletedCard({required this.payload});

  final ThreadEventPayloadToolCompleted payload;

  @override
  State<_ToolCompletedCard> createState() => _ToolCompletedCardState();
}

class _ToolCompletedCardState extends State<_ToolCompletedCard> {
  bool _expanded = false;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final output = widget.payload.output?.trim() ?? '';
    final color = widget.payload.isError
        ? scheme.error
        : const Color(0xFF0D9488);

    return Card(
      color: scheme.surfaceContainerLow,
      child: Padding(
        padding: const EdgeInsets.all(12),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Row(
              children: <Widget>[
                Icon(
                  widget.payload.isError
                      ? Icons.error_outline
                      : Icons.check_circle_outline,
                  size: 16,
                  color: color,
                ),
                const SizedBox(width: 6),
                Expanded(
                  child: Text(
                    '${widget.payload.toolName} · ${widget.payload.isError ? '执行失败' : '执行完成'}',
                    style: theme.textTheme.labelMedium?.copyWith(
                      fontFamily: 'monospace',
                      fontWeight: FontWeight.w600,
                      color: color,
                    ),
                  ),
                ),
                if (output.isNotEmpty)
                  IconButton(
                    visualDensity: VisualDensity.compact,
                    onPressed: () {
                      setState(() {
                        _expanded = !_expanded;
                      });
                    },
                    icon: Icon(
                      _expanded ? Icons.expand_less : Icons.expand_more,
                      size: 18,
                    ),
                  ),
              ],
            ),
            if (_expanded && output.isNotEmpty) ...<Widget>[
              const SizedBox(height: 8),
              Container(
                width: double.infinity,
                padding: const EdgeInsets.all(8),
                decoration: BoxDecoration(
                  color: scheme.surfaceContainerHighest,
                  borderRadius: BorderRadius.circular(8),
                ),
                child: SelectableText(
                  output,
                  style: theme.textTheme.bodySmall?.copyWith(
                    fontFamily: 'monospace',
                  ),
                ),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

class _PlanCard extends StatelessWidget {
  const _PlanCard({required this.steps});

  final List<PlanStep> steps;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    return Card(
      color: scheme.surfaceContainerLow,
      child: Padding(
        padding: const EdgeInsets.all(12),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Row(
              children: <Widget>[
                Icon(Icons.checklist_outlined, size: 16, color: scheme.primary),
                const SizedBox(width: 6),
                Text(
                  '计划更新',
                  style: theme.textTheme.labelMedium?.copyWith(
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ],
            ),
            const SizedBox(height: 8),
            for (final step in steps)
              Padding(
                padding: const EdgeInsets.only(bottom: 4),
                child: Row(
                  children: <Widget>[
                    Icon(
                      switch (step.status) {
                        PlanStepStatus.completed => Icons.check_circle,
                        PlanStepStatus.inProgress => Icons.timelapse,
                        PlanStepStatus.skipped => Icons.remove_circle_outline,
                        PlanStepStatus.pending ||
                        PlanStepStatus.unknown => Icons.radio_button_unchecked,
                      },
                      size: 15,
                      color: switch (step.status) {
                        PlanStepStatus.completed => const Color(0xFF16A34A),
                        PlanStepStatus.inProgress => scheme.primary,
                        _ => scheme.onSurfaceVariant,
                      },
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(step.title, style: theme.textTheme.bodySmall),
                    ),
                  ],
                ),
              ),
          ],
        ),
      ),
    );
  }
}

class _NoticeBanner extends StatelessWidget {
  const _NoticeBanner({required this.level, required this.message});

  final NoticeLevel level;
  final String message;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final (Color bg, Color fg, IconData icon) = switch (level) {
      NoticeLevel.error => (
        scheme.errorContainer,
        scheme.onErrorContainer,
        Icons.error_outline,
      ),
      NoticeLevel.warning => (
        const Color(0xFFD97706).withValues(alpha: 0.14),
        const Color(0xFFB45309),
        Icons.warning_amber_outlined,
      ),
      NoticeLevel.info || NoticeLevel.unknown => (
        scheme.surfaceContainerHigh,
        scheme.onSurfaceVariant,
        Icons.info_outline,
      ),
    };
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
      decoration: BoxDecoration(
        color: bg,
        borderRadius: BorderRadius.circular(10),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Icon(icon, size: 16, color: fg),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              message,
              style: Theme.of(context).textTheme.bodySmall?.copyWith(color: fg),
            ),
          ),
        ],
      ),
    );
  }
}

class _StatusChipRow extends StatelessWidget {
  const _StatusChipRow({
    required this.icon,
    required this.text,
    this.isError = false,
  });

  final IconData icon;
  final String text;
  final bool isError;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final color = isError ? scheme.error : scheme.onSurfaceVariant;
    return Row(
      children: <Widget>[
        Icon(icon, size: 15, color: color),
        const SizedBox(width: 6),
        Expanded(
          child: Text(
            text,
            style: Theme.of(
              context,
            ).textTheme.bodySmall?.copyWith(color: color),
          ),
        ),
      ],
    );
  }
}
