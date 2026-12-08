import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';
import '../../core/formatters.dart';
import 'kb_approval_diff.dart';

/// Refined hairline tool approval card anchored cleanly above the composer.
class InlineApprovalCard extends StatefulWidget {
  const InlineApprovalCard({
    super.key,
    required this.request,
    required this.isSubmitting,
    required this.onDecision,
    this.onDecisionWithDetails,
  });

  final PendingRequestView request;
  final bool isSubmitting;
  final void Function(ApprovalDecision decision) onDecision;

  /// Optional rich decision callback carrying structured `reason` metadata
  /// (e.g. `excludedIndices` JSON for `kb_propose_batch` partial exclusion).
  final void Function(ApprovalDecision decision, {String? reason})?
  onDecisionWithDetails;

  @override
  State<InlineApprovalCard> createState() => _InlineApprovalCardState();
}

class _InlineApprovalCardState extends State<InlineApprovalCard> {
  bool _showRawInput = false;
  bool _copiedCommand = false;
  Timer? _copiedResetTimer;

  @override
  void dispose() {
    _copiedResetTimer?.cancel();
    super.dispose();
  }

  Future<void> _copyCommand(String command) async {
    await Clipboard.setData(ClipboardData(text: command));
    if (!mounted) {
      return;
    }
    setState(() {
      _copiedCommand = true;
    });
    _copiedResetTimer?.cancel();
    _copiedResetTimer = Timer(const Duration(seconds: 2), () {
      if (mounted) {
        setState(() {
          _copiedCommand = false;
        });
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final kbDiffPayload = KbApprovalDiffPayload.tryParse(
      widget.request.approval,
    );
    if (kbDiffPayload != null) {
      return KbBatchDiffApprovalCard(
        request: widget.request,
        payload: kbDiffPayload,
        isSubmitting: widget.isSubmitting,
        onDecision: (decision, {String? reason}) {
          final rich = widget.onDecisionWithDetails;
          if (rich != null) {
            rich(decision, reason: reason);
          } else {
            widget.onDecision(decision);
          }
        },
      );
    }

    final c = PigcodeColors.of(context);
    final approval = widget.request.approval;
    final toolName = approval?.toolName ?? '未知工具';
    final summary = approval?.summary;
    final command = approval?.command;
    final riskLevel = approval?.riskLevel;
    final formattedInput = formatCompactJson(approval?.input);
    final hasCommand = command != null && command.trim().isNotEmpty;
    final hasRedactedContent =
        containsMobileRedactedContent(approval?.toolName) ||
        containsMobileRedactedContent(summary) ||
        containsMobileRedactedContent(command) ||
        containsMobileRedactedValue(approval?.input);
    final allowsSessionGrant = approval?.allowsSessionGrant ?? false;

    return Container(
      key: ValueKey<String>('approval-card-${widget.request.id}'),
      decoration: BoxDecoration(
        color: c.elevated,
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: c.controlBorder, width: 0.5),
      ),
      padding: const EdgeInsets.all(14),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisSize: MainAxisSize.min,
        children: <Widget>[
          LayoutBuilder(
            builder: (BuildContext context, BoxConstraints constraints) {
              final maxToolWidth = (constraints.maxWidth * 0.34).clamp(
                48.0,
                140.0,
              );
              return Row(
                children: <Widget>[
                  Icon(Icons.shield_outlined, size: 16, color: c.warning),
                  const SizedBox(width: 7),
                  Expanded(
                    child: Text(
                      hasCommand ? '运行这条命令？' : '确认工具操作？',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 14,
                        fontWeight: FontWeight.w500,
                        color: c.textPrimary,
                      ),
                    ),
                  ),
                  const SizedBox(width: 6),
                  ConstrainedBox(
                    constraints: BoxConstraints(maxWidth: maxToolWidth),
                    child: Container(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 7,
                        vertical: 2,
                      ),
                      decoration: BoxDecoration(
                        color: c.field,
                        borderRadius: BorderRadius.circular(6),
                      ),
                      child: Text(
                        toolName,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 11.5,
                          fontWeight: FontWeight.w500,
                          color: c.textSecondary,
                        ),
                      ),
                    ),
                  ),
                  if (riskLevel != null && riskLevel.isNotEmpty) ...<Widget>[
                    const SizedBox(width: 8),
                    _RiskLabel(level: riskLevel),
                  ],
                ],
              );
            },
          ),
          if (summary != null && summary.trim().isNotEmpty) ...<Widget>[
            const SizedBox(height: 6),
            Text(
              summary,
              style: TextStyle(
                fontSize: 13,
                height: 1.45,
                color: c.textSecondary,
              ),
            ),
          ],
          if (hasCommand) ...<Widget>[
            const SizedBox(height: 10),
            Container(
              width: double.infinity,
              padding: const EdgeInsets.fromLTRB(12, 9, 6, 9),
              decoration: BoxDecoration(
                color: c.codeInset,
                borderRadius: BorderRadius.circular(10),
                border: Border.all(color: c.hairline, width: 0.5),
              ),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Expanded(
                    child: Padding(
                      padding: const EdgeInsets.only(top: 2),
                      child: SelectableText(
                        command,
                        style: TextStyle(
                          fontFamily: 'monospace',
                          fontSize: 12.5,
                          height: 1.5,
                          color: c.textPrimary,
                        ),
                      ),
                    ),
                  ),
                  IconButton(
                    tooltip: _copiedCommand ? '已复制' : '复制命令',
                    visualDensity: VisualDensity.compact,
                    constraints: const BoxConstraints(
                      minWidth: 30,
                      minHeight: 30,
                    ),
                    padding: EdgeInsets.zero,
                    onPressed: () => unawaited(_copyCommand(command)),
                    icon: Icon(
                      _copiedCommand ? Icons.check_rounded : Icons.copy_rounded,
                      size: 15,
                      color: _copiedCommand ? c.success : c.textMuted,
                    ),
                  ),
                ],
              ),
            ),
          ],
          if (formattedInput.isNotEmpty) ...<Widget>[
            const SizedBox(height: 8),
            InkWell(
              onTap: () {
                setState(() {
                  _showRawInput = !_showRawInput;
                });
              },
              borderRadius: BorderRadius.circular(6),
              child: Padding(
                padding: const EdgeInsets.symmetric(vertical: 2),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: <Widget>[
                    Icon(
                      _showRawInput
                          ? Icons.keyboard_arrow_down_rounded
                          : Icons.keyboard_arrow_right_rounded,
                      size: 15,
                      color: c.textMuted,
                    ),
                    const SizedBox(width: 3),
                    Text(
                      _showRawInput ? '收起参数详情' : '查看参数详情',
                      style: TextStyle(fontSize: 12, color: c.textSecondary),
                    ),
                  ],
                ),
              ),
            ),
            if (_showRawInput)
              Container(
                width: double.infinity,
                margin: const EdgeInsets.only(top: 6),
                padding: const EdgeInsets.all(10),
                decoration: BoxDecoration(
                  color: c.codeInset,
                  borderRadius: BorderRadius.circular(8),
                  border: Border.all(color: c.hairline, width: 0.5),
                ),
                child: SelectableText(
                  formattedInput,
                  style: TextStyle(
                    fontFamily: 'monospace',
                    fontSize: 11.5,
                    height: 1.45,
                    color: c.textSecondary,
                  ),
                ),
              ),
          ],
          if (hasRedactedContent) ...<Widget>[
            const SizedBox(height: 10),
            Container(
              key: ValueKey<String>(
                'approval-redacted-notice-${widget.request.id}',
              ),
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
              decoration: BoxDecoration(
                color: c.warningTint,
                borderRadius: BorderRadius.circular(8),
                border: Border.all(color: c.warningBorder, width: 0.5),
              ),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Icon(Icons.privacy_tip_outlined, size: 14, color: c.warning),
                  const SizedBox(width: 6),
                  Expanded(
                    child: Text(
                      '部分本机路径已在手机端脱敏，批准执行需在桌面端核对完整内容（手机端仍可直接拒绝）。',
                      style: TextStyle(
                        fontSize: 12,
                        height: 1.4,
                        color: c.textSecondary,
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ],
          const SizedBox(height: 12),
          if (widget.isSubmitting)
            Row(
              children: <Widget>[
                SizedBox(
                  width: 14,
                  height: 14,
                  child: CircularProgressIndicator(
                    strokeWidth: 1.8,
                    color: c.textPrimary,
                  ),
                ),
                const SizedBox(width: 8),
                Text(
                  '正在提交审批决定…',
                  style: TextStyle(fontSize: 12.5, color: c.textSecondary),
                ),
              ],
            )
          else
            Align(
              alignment: Alignment.centerRight,
              child: Wrap(
                spacing: 8,
                runSpacing: 8,
                alignment: WrapAlignment.end,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  TextButton(
                    key: ValueKey<String>('approval-deny-${widget.request.id}'),
                    style: TextButton.styleFrom(
                      foregroundColor: c.textSecondary,
                      padding: const EdgeInsets.symmetric(
                        horizontal: 10,
                        vertical: 6,
                      ),
                      minimumSize: const Size(0, 32),
                      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    ),
                    onPressed: () => widget.onDecision(ApprovalDecision.deny),
                    child: const Text(
                      '拒绝',
                      style: TextStyle(
                        fontSize: 13,
                        fontWeight: FontWeight.w400,
                      ),
                    ),
                  ),
                  if (allowsSessionGrant)
                    OutlinedButton(
                      key: ValueKey<String>(
                        'approval-allow-session-${widget.request.id}',
                      ),
                      style: OutlinedButton.styleFrom(
                        foregroundColor: c.textPrimary,
                        side: BorderSide(color: c.controlBorder, width: 0.5),
                        shape: const StadiumBorder(),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 6,
                        ),
                        minimumSize: const Size(0, 32),
                        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                      ),
                      onPressed: () =>
                          widget.onDecision(ApprovalDecision.allowForSession),
                      child: const Text(
                        '本会话允许',
                        style: TextStyle(
                          fontSize: 13,
                          fontWeight: FontWeight.w500,
                        ),
                      ),
                    ),
                  FilledButton(
                    key: ValueKey<String>(
                      'approval-allow-once-${widget.request.id}',
                    ),
                    style: FilledButton.styleFrom(
                      backgroundColor: c.primaryBg,
                      foregroundColor: c.primaryFg,
                      shape: const StadiumBorder(),
                      padding: const EdgeInsets.symmetric(
                        horizontal: 14,
                        vertical: 6,
                      ),
                      minimumSize: const Size(0, 32),
                      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    ),
                    onPressed: () =>
                        widget.onDecision(ApprovalDecision.allowOnce),
                    child: const Text(
                      '允许一次',
                      style: TextStyle(
                        fontSize: 13,
                        fontWeight: FontWeight.w500,
                      ),
                    ),
                  ),
                ],
              ),
            ),
        ],
      ),
    );
  }
}

class _RiskLabel extends StatelessWidget {
  const _RiskLabel({required this.level});

  final String level;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final lower = level.toLowerCase();
    final (String label, Color color) = switch (lower) {
      'high' || 'critical' => ('高风险', c.danger),
      'medium' => ('中风险', c.warning),
      'low' => ('低风险', c.textMuted),
      _ => (level, c.textMuted),
    };
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        PigcodeStatusDot(color: color, size: 5),
        const SizedBox(width: 4),
        Text(
          label,
          style: TextStyle(
            fontSize: 11.5,
            fontWeight: FontWeight.w500,
            color: color,
          ),
        ),
      ],
    );
  }
}
