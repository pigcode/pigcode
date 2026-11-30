import 'package:flutter/material.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../core/formatters.dart';

/// Inline tool approval card presented inside a Thread timeline when an Agent
/// run blocks waiting for user permission (`allow-once`, `allow-for-session`,
/// or `deny`).
class InlineApprovalCard extends StatefulWidget {
  const InlineApprovalCard({
    super.key,
    required this.request,
    required this.isSubmitting,
    required this.onDecision,
  });

  final PendingRequestView request;
  final bool isSubmitting;
  final void Function(ApprovalDecision decision) onDecision;

  @override
  State<InlineApprovalCard> createState() => _InlineApprovalCardState();
}

class _InlineApprovalCardState extends State<InlineApprovalCard> {
  bool _showRawInput = false;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final approval = widget.request.approval;
    final toolName = approval?.toolName ?? '未知工具';
    final summary = approval?.summary;
    final command = approval?.command;
    final riskLevel = approval?.riskLevel;
    final formattedInput = formatCompactJson(approval?.input);

    return Card(
      key: ValueKey<String>('approval-card-${widget.request.id}'),
      color: scheme.surfaceContainerLowest,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(14),
        side: BorderSide(color: const Color(0xFFD97706).withValues(alpha: 0.6)),
      ),
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Row(
              children: <Widget>[
                const Icon(
                  Icons.verified_user_outlined,
                  size: 18,
                  color: Color(0xFFD97706),
                ),
                const SizedBox(width: 8),
                Text(
                  '工具审批请求',
                  style: theme.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w600,
                  ),
                ),
                const Spacer(),
                if (riskLevel != null && riskLevel.isNotEmpty)
                  _RiskBadge(level: riskLevel),
              ],
            ),
            const SizedBox(height: 10),
            Wrap(
              spacing: 8,
              runSpacing: 6,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: <Widget>[
                Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 8,
                    vertical: 4,
                  ),
                  decoration: BoxDecoration(
                    color: scheme.secondaryContainer,
                    borderRadius: BorderRadius.circular(8),
                  ),
                  child: Text(
                    toolName,
                    style: theme.textTheme.labelMedium?.copyWith(
                      fontFamily: 'monospace',
                      fontWeight: FontWeight.w600,
                      color: scheme.onSecondaryContainer,
                    ),
                  ),
                ),
                if (approval?.allowsSessionGrant == true)
                  Text(
                    '支持本会话授权',
                    style: theme.textTheme.labelSmall?.copyWith(
                      color: scheme.onSurfaceVariant,
                    ),
                  ),
              ],
            ),
            if (summary != null && summary.trim().isNotEmpty) ...<Widget>[
              const SizedBox(height: 8),
              Text(summary, style: theme.textTheme.bodyMedium),
            ],
            if (command != null && command.trim().isNotEmpty) ...<Widget>[
              const SizedBox(height: 8),
              Container(
                width: double.infinity,
                padding: const EdgeInsets.all(10),
                decoration: BoxDecoration(
                  color: scheme.surfaceContainerHigh,
                  borderRadius: BorderRadius.circular(10),
                ),
                child: SelectableText(
                  command,
                  style: theme.textTheme.bodySmall?.copyWith(
                    fontFamily: 'monospace',
                  ),
                ),
              ),
            ],
            if (formattedInput.isNotEmpty) ...<Widget>[
              const SizedBox(height: 6),
              TextButton.icon(
                style: TextButton.styleFrom(
                  padding: EdgeInsets.zero,
                  minimumSize: const Size(0, 32),
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: () {
                  setState(() {
                    _showRawInput = !_showRawInput;
                  });
                },
                icon: Icon(
                  _showRawInput ? Icons.expand_less : Icons.expand_more,
                  size: 18,
                ),
                label: Text(_showRawInput ? '收起参数详情' : '查看参数详情'),
              ),
              if (_showRawInput)
                Container(
                  width: double.infinity,
                  margin: const EdgeInsets.only(top: 4),
                  padding: const EdgeInsets.all(10),
                  decoration: BoxDecoration(
                    color: scheme.surfaceContainerHigh,
                    borderRadius: BorderRadius.circular(10),
                  ),
                  child: SelectableText(
                    formattedInput,
                    style: theme.textTheme.bodySmall?.copyWith(
                      fontFamily: 'monospace',
                    ),
                  ),
                ),
            ],
            const SizedBox(height: 12),
            if (widget.isSubmitting)
              const Row(
                children: <Widget>[
                  SizedBox(
                    width: 16,
                    height: 16,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  ),
                  SizedBox(width: 8),
                  Text('正在提交审批决定…'),
                ],
              )
            else
              Wrap(
                spacing: 8,
                runSpacing: 8,
                children: <Widget>[
                  FilledButton(
                    key: ValueKey<String>(
                      'approval-allow-once-${widget.request.id}',
                    ),
                    onPressed: () =>
                        widget.onDecision(ApprovalDecision.allowOnce),
                    child: const Text('仅本次允许'),
                  ),
                  FilledButton.tonal(
                    key: ValueKey<String>(
                      'approval-allow-session-${widget.request.id}',
                    ),
                    onPressed: () =>
                        widget.onDecision(ApprovalDecision.allowForSession),
                    child: const Text('本会话允许'),
                  ),
                  OutlinedButton(
                    key: ValueKey<String>('approval-deny-${widget.request.id}'),
                    style: OutlinedButton.styleFrom(
                      foregroundColor: scheme.error,
                      side: BorderSide(
                        color: scheme.error.withValues(alpha: 0.5),
                      ),
                    ),
                    onPressed: () => widget.onDecision(ApprovalDecision.deny),
                    child: const Text('拒绝'),
                  ),
                ],
              ),
          ],
        ),
      ),
    );
  }
}

class _RiskBadge extends StatelessWidget {
  const _RiskBadge({required this.level});

  final String level;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final lower = level.toLowerCase();
    final (String label, Color color) = switch (lower) {
      'high' || 'critical' => ('高风险', scheme.error),
      'medium' => ('中风险', const Color(0xFFD97706)),
      'low' => ('低风险', const Color(0xFF0D9488)),
      _ => (level, scheme.onSurfaceVariant),
    };
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.12),
        borderRadius: BorderRadius.circular(999),
      ),
      child: Text(
        label,
        style: Theme.of(context).textTheme.labelSmall?.copyWith(
          color: color,
          fontWeight: FontWeight.w600,
        ),
      ),
    );
  }
}
