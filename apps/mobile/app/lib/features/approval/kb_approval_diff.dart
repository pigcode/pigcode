import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';

/// Canonical Knowledge Base write MCP tool names requiring human diff review.
const Set<String> kKbWriteApprovalTools = <String>{
  'kb_propose_batch',
  'kb_write_note',
  'kb_rename_note',
  'kb_delete_note',
  'kb_upsert_schema',
};

/// Returns the normalized short tool name (stripping any `mcp__...__` prefix).
String normalizeKbToolName(String rawToolName) {
  final lower = rawToolName.trim().toLowerCase();
  final idx = lower.lastIndexOf('__');
  return idx >= 0 ? lower.substring(idx + 2) : lower;
}

/// Returns `true` when [toolName] refers to one of the 5 KB write MCP tools.
bool isKbWriteApprovalTool(String toolName) =>
    kKbWriteApprovalTools.contains(normalizeKbToolName(toolName));

/// Single file/schema operation preview inside a Batch KB Diff Approval Card.
final class KbApprovalDiffItem {
  const KbApprovalDiffItem({
    required this.index,
    required this.op,
    required this.relPath,
    this.targetRelPath,
    required this.diff,
    this.diagnostics = const <String>[],
    this.isHighRisk = false,
    this.affectedBacklinks = 0,
    this.addedLines,
    this.removedLines,
  });

  final int index;
  final String op;
  final String relPath;
  final String? targetRelPath;
  final String diff;
  final List<String> diagnostics;
  final bool isHighRisk;
  final int affectedBacklinks;
  final int? addedLines;
  final int? removedLines;

  String get opLabel => switch (op.toLowerCase()) {
    'create_note' || 'create' => '新建',
    'update_note' || 'update' => '更新',
    'patch_properties' => '属性',
    'rename_note' || 'rename' => '重命名',
    'delete_note' || 'delete' => '删除',
    'upsert_type' => '类型',
    'delete_type' => '删除类型',
    'upsert_view' => '视图',
    'delete_view' => '删除视图',
    'upsert_schema' => '结构',
    _ => op,
  };
}

/// Parsed structured Knowledge Base write approval payload decoded from
/// [ApprovalPayload.input].
final class KbApprovalDiffPayload {
  const KbApprovalDiffPayload({
    required this.toolName,
    required this.kbId,
    required this.kbName,
    required this.summary,
    required this.items,
    required this.isHighRisk,
    required this.supportsPartialExclusion,
  });

  final String toolName;
  final String kbId;
  final String kbName;
  final String summary;
  final List<KbApprovalDiffItem> items;
  final bool isHighRisk;
  final bool supportsPartialExclusion;

  static KbApprovalDiffPayload? tryParse(ApprovalPayload? approval) {
    if (approval == null) {
      return null;
    }
    final shortTool = normalizeKbToolName(approval.toolName);
    final rawInput = approval.input;
    final map = rawInput is Map<String, Object?>
        ? rawInput
        : (rawInput is Map<Object?, Object?>
              ? rawInput.cast<String, Object?>()
              : null);

    final isExplicitBatchDiff = map?['kind'] == 'kb_batch_diff';
    if (!isKbWriteApprovalTool(shortTool) && !isExplicitBatchDiff) {
      return null;
    }

    final kbId = _readString(map, 'kbId') ?? _readString(map, 'kb_id') ?? '';
    final kbName =
        _readString(map, 'kbName') ??
        _readString(map, 'kb_name') ??
        (kbId.isNotEmpty ? kbId : '知识库');
    final summary =
        _readString(map, 'summary') ??
        approval.summary ??
        _defaultSummaryForTool(shortTool);

    final rawItems = map?['items'] ?? map?['ops'];
    final items = <KbApprovalDiffItem>[];
    if (rawItems is List) {
      for (var i = 0; i < rawItems.length; i++) {
        final rawItem = rawItems[i];
        if (rawItem is! Map) {
          continue;
        }
        final itemMap = rawItem.cast<String, Object?>();
        final idx = _readInt(itemMap, 'index') ?? i;
        final op =
            _readString(itemMap, 'op') ??
            _readString(itemMap, 'kind') ??
            _defaultOpForTool(shortTool);
        final relPath =
            _readString(itemMap, 'relPath') ??
            _readString(itemMap, 'rel_path') ??
            _readString(itemMap, 'fromRelPath') ??
            _readString(itemMap, 'schemaSlug') ??
            _readString(itemMap, 'slug') ??
            'item-$idx';
        final targetRelPath =
            _readString(itemMap, 'targetRelPath') ??
            _readString(itemMap, 'target_rel_path') ??
            _readString(itemMap, 'toRelPath');
        final diff =
            _readString(itemMap, 'diff') ??
            _readString(itemMap, 'unifiedDiff') ??
            '';
        final diagnostics = _readDiagnostics(itemMap['diagnostics']);
        final itemHighRisk =
            itemMap['highRisk'] == true ||
            itemMap['high_risk'] == true ||
            _isHighRiskOp(op);
        items.add(
          KbApprovalDiffItem(
            index: idx,
            op: op,
            relPath: relPath,
            targetRelPath: targetRelPath,
            diff: diff,
            diagnostics: diagnostics,
            isHighRisk: itemHighRisk,
            affectedBacklinks: _readInt(itemMap, 'affectedBacklinks') ?? 0,
            addedLines: _readInt(itemMap, 'addedLines'),
            removedLines: _readInt(itemMap, 'removedLines'),
          ),
        );
      }
    } else if (map != null) {
      final op = _readString(map, 'op') ?? _defaultOpForTool(shortTool);
      final relPath =
          _readString(map, 'relPath') ??
          _readString(map, 'rel_path') ??
          _readString(map, 'fromRelPath') ??
          _readString(map, 'slug') ??
          'note.md';
      final targetRelPath =
          _readString(map, 'targetRelPath') ??
          _readString(map, 'target_rel_path') ??
          _readString(map, 'toRelPath');
      final diff =
          _readString(map, 'diff') ??
          _readString(map, 'unifiedDiff') ??
          '';
      items.add(
        KbApprovalDiffItem(
          index: 0,
          op: op,
          relPath: relPath,
          targetRelPath: targetRelPath,
          diff: diff,
          diagnostics: _readDiagnostics(map['diagnostics']),
          isHighRisk: _isHighRiskOp(op),
        ),
      );
    }

    final riskLower = (approval.riskLevel ?? '').toLowerCase();
    final isHighRisk =
        riskLower == 'high' ||
        riskLower == 'critical' ||
        map?['highRisk'] == true ||
        map?['forcedApproval'] == true ||
        shortTool == 'kb_delete_note' ||
        shortTool == 'kb_upsert_schema' ||
        items.any((it) => it.isHighRisk);

    final allowPartialRaw = map?['allowPartialExclusion'];
    final supportsPartialExclusion = allowPartialRaw is bool
        ? allowPartialRaw && items.length > 1
        : shortTool == 'kb_propose_batch' && items.length > 1;

    return KbApprovalDiffPayload(
      toolName: shortTool,
      kbId: kbId,
      kbName: kbName,
      summary: summary,
      items: List<KbApprovalDiffItem>.unmodifiable(items),
      isHighRisk: isHighRisk,
      supportsPartialExclusion: supportsPartialExclusion,
    );
  }
}

/// Encodes partial-exclusion indices (`excludedIndices`) cleanly inside
/// `RunRespondApprovalParams.reason` as canonical JSON so the host
/// `ApprovalBridge` / `kb_propose_batch` tool skips unchecked items atomically.
String? encodeKbApprovalExclusionReason(List<int> excludedIndices) {
  if (excludedIndices.isEmpty) {
    return null;
  }
  final sorted = List<int>.of(excludedIndices)..sort();
  return jsonEncode(<String, Object?>{'excludedIndices': sorted});
}

/// Monochrome Graphite multi-file Batch KB Diff Approval Card embedded cleanly
/// inside `InlineApprovalCard` for all 5 KB write MCP tools.
class KbBatchDiffApprovalCard extends StatefulWidget {
  const KbBatchDiffApprovalCard({
    super.key,
    required this.request,
    required this.payload,
    required this.isSubmitting,
    required this.onDecision,
  });

  final PendingRequestView request;
  final KbApprovalDiffPayload payload;
  final bool isSubmitting;
  final void Function(ApprovalDecision decision, {String? reason}) onDecision;

  @override
  State<KbBatchDiffApprovalCard> createState() =>
      _KbBatchDiffApprovalCardState();
}

class _KbBatchDiffApprovalCardState extends State<KbBatchDiffApprovalCard> {
  final Set<int> _excludedIndices = <int>{};
  final Set<int> _expandedIndices = <int>{};

  @override
  void initState() {
    super.initState();
    // Auto-expand the first item when there is only 1 change for instant clarity.
    if (widget.payload.items.length == 1) {
      _expandedIndices.add(widget.payload.items.first.index);
    }
  }

  String _headline() {
    return switch (widget.payload.toolName) {
      'kb_delete_note' => '确认移入回收站？',
      'kb_upsert_schema' => '确认修改知识库结构？',
      'kb_rename_note' => '确认重命名笔记并重构双链？',
      'kb_propose_batch' => '审批知识库批量变更',
      _ => '确认写入知识库？',
    };
  }

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final payload = widget.payload;
    final totalCount = payload.items.length;
    final keptCount = payload.items
        .where((it) => !_excludedIndices.contains(it.index))
        .length;
    final canApprove = totalCount == 0 || keptCount > 0;

    return Container(
      key: ValueKey<String>('kb-approval-diff-card-${widget.request.id}'),
      decoration: BoxDecoration(
        color: c.elevated,
        borderRadius: BorderRadius.circular(14),
        border: Border.all(
          color: payload.isHighRisk ? c.danger.withValues(alpha: 0.5) : c.controlBorder,
          width: 0.6,
        ),
      ),
      padding: const EdgeInsets.all(14),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisSize: MainAxisSize.min,
        children: <Widget>[
          Row(
            children: <Widget>[
              Icon(
                payload.isHighRisk
                    ? Icons.gpp_maybe_outlined
                    : Icons.library_books_outlined,
                size: 16,
                color: payload.isHighRisk ? c.danger : c.warning,
              ),
              const SizedBox(width: 7),
              Expanded(
                child: Text(
                  _headline(),
                  style: TextStyle(
                    fontSize: 14,
                    fontWeight: FontWeight.w600,
                    color: c.textPrimary,
                  ),
                ),
              ),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
                decoration: BoxDecoration(
                  color: c.field,
                  borderRadius: BorderRadius.circular(6),
                ),
                child: Text(
                  payload.kbName,
                  style: TextStyle(
                    fontSize: 11.5,
                    fontWeight: FontWeight.w500,
                    color: c.textSecondary,
                  ),
                ),
              ),
              if (payload.isHighRisk) ...<Widget>[
                const SizedBox(width: 6),
                Container(
                  key: ValueKey<String>(
                    'kb-approval-high-risk-${widget.request.id}',
                  ),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 6,
                    vertical: 2,
                  ),
                  decoration: BoxDecoration(
                    color: c.dangerTint,
                    borderRadius: BorderRadius.circular(6),
                  ),
                  child: Text(
                    '高风险',
                    style: TextStyle(
                      fontSize: 11,
                      fontWeight: FontWeight.w600,
                      color: c.danger,
                    ),
                  ),
                ),
              ],
            ],
          ),
          if (payload.summary.trim().isNotEmpty) ...<Widget>[
            const SizedBox(height: 6),
            Text(
              payload.summary,
              style: TextStyle(
                fontSize: 13,
                height: 1.45,
                color: c.textSecondary,
              ),
            ),
          ],
          if (payload.items.isNotEmpty) ...<Widget>[
            const SizedBox(height: 10),
            Container(
              decoration: BoxDecoration(
                color: c.canvas,
                borderRadius: BorderRadius.circular(10),
                border: Border.all(color: c.hairline, width: 0.5),
              ),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  for (var i = 0; i < payload.items.length; i++) ...<Widget>[
                    if (i > 0) const PigcodeHairline(),
                    _buildItemRow(c, payload, payload.items[i]),
                  ],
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
            Row(
              children: <Widget>[
                if (payload.supportsPartialExclusion)
                  Expanded(
                    child: Text(
                      '已选 $keptCount / $totalCount 项',
                      key: ValueKey<String>(
                        'kb-approval-selection-count-${widget.request.id}',
                      ),
                      style: TextStyle(fontSize: 12, color: c.textMuted),
                    ),
                  )
                else
                  const Spacer(),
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
                  child: const Text('拒绝', style: TextStyle(fontSize: 13)),
                ),
                const SizedBox(width: 8),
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
                  onPressed: canApprove
                      ? () {
                          final reason = payload.supportsPartialExclusion
                              ? encodeKbApprovalExclusionReason(
                                  _excludedIndices.toList(growable: false),
                                )
                              : null;
                          widget.onDecision(
                            ApprovalDecision.allowOnce,
                            reason: reason,
                          );
                        }
                      : null,
                  child: Text(
                    payload.supportsPartialExclusion &&
                            _excludedIndices.isNotEmpty
                        ? '批准已选 ($keptCount/$totalCount)'
                        : '批准',
                    style: const TextStyle(
                      fontSize: 13,
                      fontWeight: FontWeight.w500,
                    ),
                  ),
                ),
              ],
            ),
        ],
      ),
    );
  }

  Widget _buildItemRow(
    PigcodeColors c,
    KbApprovalDiffPayload payload,
    KbApprovalDiffItem item,
  ) {
    final included = !_excludedIndices.contains(item.index);
    final expanded = _expandedIndices.contains(item.index);
    final pathDisplay = item.targetRelPath != null &&
            item.targetRelPath!.isNotEmpty
        ? '${item.relPath} → ${item.targetRelPath}'
        : item.relPath;

    return Column(
      key: ValueKey<String>('kb-approval-item-${item.index}'),
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        InkWell(
          key: ValueKey<String>('kb-approval-item-expand-${item.index}'),
          onTap: () {
            setState(() {
              if (!_expandedIndices.remove(item.index)) {
                _expandedIndices.add(item.index);
              }
            });
          },
          child: Padding(
            padding: const EdgeInsets.fromLTRB(8, 8, 10, 8),
            child: Row(
              children: <Widget>[
                if (payload.supportsPartialExclusion)
                  SizedBox(
                    width: 28,
                    height: 28,
                    child: Checkbox(
                      key: ValueKey<String>(
                        'kb-approval-item-check-${item.index}',
                      ),
                      value: included,
                      visualDensity: VisualDensity.compact,
                      onChanged: (checked) {
                        setState(() {
                          if (checked == true) {
                            _excludedIndices.remove(item.index);
                          } else {
                            _excludedIndices.add(item.index);
                          }
                        });
                      },
                    ),
                  )
                else
                  const SizedBox(width: 4),
                Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 6,
                    vertical: 2,
                  ),
                  decoration: BoxDecoration(
                    color: item.isHighRisk ? c.dangerTint : c.field,
                    borderRadius: BorderRadius.circular(5),
                  ),
                  child: Text(
                    item.opLabel,
                    style: TextStyle(
                      fontSize: 11,
                      fontWeight: FontWeight.w500,
                      color: item.isHighRisk ? c.danger : c.textSecondary,
                    ),
                  ),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    pathDisplay,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontSize: 12.5,
                      color: included ? c.textPrimary : c.textMuted,
                      decoration: included
                          ? TextDecoration.none
                          : TextDecoration.lineThrough,
                    ),
                  ),
                ),
                if (item.affectedBacklinks > 0) ...<Widget>[
                  const SizedBox(width: 6),
                  Text(
                    '${item.affectedBacklinks} 反链',
                    style: TextStyle(fontSize: 11, color: c.warning),
                  ),
                ],
                if (item.addedLines != null || item.removedLines != null) ...<Widget>[
                  const SizedBox(width: 6),
                  Text(
                    '+${item.addedLines ?? 0}/-${item.removedLines ?? 0}',
                    style: TextStyle(
                      fontFamily: 'monospace',
                      fontSize: 11,
                      color: c.textMuted,
                    ),
                  ),
                ],
                if (item.diagnostics.isNotEmpty) ...<Widget>[
                  const SizedBox(width: 4),
                  Icon(
                    Icons.info_outline_rounded,
                    size: 14,
                    color: c.warning,
                  ),
                ],
                Icon(
                  expanded
                      ? Icons.expand_less_rounded
                      : Icons.expand_more_rounded,
                  size: 17,
                  color: c.textMuted,
                ),
              ],
            ),
          ),
        ),
        if (expanded) ...<Widget>[
          const PigcodeHairline(),
          Container(
            color: c.codeInset,
            padding: const EdgeInsets.all(10),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                _KbApprovalUnifiedDiffView(colors: c, diff: item.diff),
                for (final diag in item.diagnostics) ...<Widget>[
                  const SizedBox(height: 6),
                  Text(
                    '校验提示：$diag',
                    style: TextStyle(fontSize: 11.5, color: c.warning),
                  ),
                ],
              ],
            ),
          ),
        ],
      ],
    );
  }
}

class _KbApprovalUnifiedDiffView extends StatelessWidget {
  const _KbApprovalUnifiedDiffView({
    required this.colors,
    required this.diff,
  });

  final PigcodeColors colors;
  final String diff;

  @override
  Widget build(BuildContext context) {
    final lines = diff.trim().isEmpty
        ? const <String>['（无正文差异预览）']
        : diff.split('\n');
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        for (final line in lines.take(80))
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 1),
            color: line.startsWith('+') && !line.startsWith('+++')
                ? colors.success.withValues(alpha: 0.12)
                : (line.startsWith('-') && !line.startsWith('---')
                      ? colors.danger.withValues(alpha: 0.12)
                      : Colors.transparent),
            child: Text(
              line,
              style: TextStyle(
                fontFamily: 'monospace',
                fontSize: 11.5,
                height: 1.45,
                color: line.startsWith('@@')
                    ? colors.textMuted
                    : (line.startsWith('+') && !line.startsWith('+++')
                          ? colors.success
                          : (line.startsWith('-') && !line.startsWith('---')
                                ? colors.danger
                                : colors.textPrimary)),
              ),
            ),
          ),
      ],
    );
  }
}

String? _readString(Map<String, Object?>? map, String key) {
  final raw = map?[key];
  return raw is String ? raw : null;
}

int? _readInt(Map<String, Object?>? map, String key) {
  final raw = map?[key];
  if (raw is int) return raw;
  if (raw is num) return raw.toInt();
  return null;
}

List<String> _readDiagnostics(Object? raw) {
  if (raw is! List) {
    return const <String>[];
  }
  final out = <String>[];
  for (final entry in raw) {
    if (entry is String && entry.trim().isNotEmpty) {
      out.add(entry.trim());
    } else if (entry is Map) {
      final msg = entry['message'];
      if (msg is String && msg.trim().isNotEmpty) {
        out.add(msg.trim());
      }
    }
  }
  return out;
}

bool _isHighRiskOp(String op) {
  final lower = op.toLowerCase();
  return lower.contains('delete') ||
      lower.contains('schema') ||
      lower.contains('upsert_type') ||
      lower.contains('upsert_view');
}

String _defaultOpForTool(String tool) => switch (tool) {
  'kb_delete_note' => 'delete_note',
  'kb_rename_note' => 'rename_note',
  'kb_upsert_schema' => 'upsert_schema',
  'kb_propose_batch' => 'update_note',
  _ => 'update_note',
};

String _defaultSummaryForTool(String tool) => switch (tool) {
  'kb_delete_note' => 'Agent 请求将以下笔记移入回收站（可随时恢复）',
  'kb_upsert_schema' => 'Agent 请求新建或修改知识库 Schema 定义',
  'kb_rename_note' => 'Agent 请求重命名笔记并同步重构双链引用',
  'kb_propose_batch' => 'Agent 提议对知识库执行以下批量修改',
  _ => 'Agent 请求写入或更新知识库笔记',
};
