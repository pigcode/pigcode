import 'package:flutter/material.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

/// Inline interactive question card supporting single-select, multi-select,
/// and custom free-text answers for Agent `AskUserQuestion` requests.
class InlineQuestionCard extends StatefulWidget {
  const InlineQuestionCard({
    super.key,
    required this.request,
    required this.isSubmitting,
    required this.onSubmit,
  });

  final PendingRequestView request;
  final bool isSubmitting;
  final void Function(List<QuestionAnswer> answers) onSubmit;

  @override
  State<InlineQuestionCard> createState() => _InlineQuestionCardState();
}

class _InlineQuestionCardState extends State<InlineQuestionCard> {
  final Map<String, Set<String>> _selectedByQuestion = <String, Set<String>>{};
  final Map<String, TextEditingController> _controllers =
      <String, TextEditingController>{};

  List<QuestionItem> get _questions =>
      widget.request.questions ?? const <QuestionItem>[];

  @override
  void initState() {
    super.initState();
    _syncControllers();
  }

  @override
  void didUpdateWidget(covariant InlineQuestionCard oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.request.id != widget.request.id) {
      _selectedByQuestion.clear();
      for (final controller in _controllers.values) {
        controller.dispose();
      }
      _controllers.clear();
    }
    _syncControllers();
  }

  @override
  void dispose() {
    for (final controller in _controllers.values) {
      controller.dispose();
    }
    super.dispose();
  }

  void _syncControllers() {
    for (final item in _questions) {
      _selectedByQuestion.putIfAbsent(item.id, () => <String>{});
      _controllers.putIfAbsent(item.id, TextEditingController.new);
    }
  }

  bool get _canSubmit {
    if (_questions.isEmpty || widget.isSubmitting) {
      return false;
    }
    for (final item in _questions) {
      final selected = _selectedByQuestion[item.id] ?? const <String>{};
      final custom = _controllers[item.id]?.text.trim() ?? '';
      if (selected.isNotEmpty || custom.isNotEmpty) {
        return true;
      }
    }
    return false;
  }

  void _toggleOption(QuestionItem item, String label) {
    setState(() {
      final selected = _selectedByQuestion.putIfAbsent(
        item.id,
        () => <String>{},
      );
      if (item.multiSelect) {
        if (selected.contains(label)) {
          selected.remove(label);
        } else {
          selected.add(label);
        }
      } else {
        selected
          ..clear()
          ..add(label);
      }
    });
  }

  void _handleSubmit() {
    final answers = <QuestionAnswer>[];
    for (final item in _questions) {
      final selected =
          _selectedByQuestion[item.id]?.toList(growable: false) ??
          const <String>[];
      final customText = _controllers[item.id]?.text.trim() ?? '';
      answers.add(
        QuestionAnswer(
          questionId: item.id,
          selected: selected,
          customText: customText.isEmpty ? null : customText,
        ),
      );
    }
    widget.onSubmit(answers);
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;

    return Card(
      key: ValueKey<String>('question-card-${widget.request.id}'),
      color: scheme.surfaceContainerLowest,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(14),
        side: BorderSide(color: scheme.primary.withValues(alpha: 0.45)),
      ),
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Row(
              children: <Widget>[
                Icon(Icons.help_outline, size: 18, color: scheme.primary),
                const SizedBox(width: 8),
                Text(
                  'Agent 提问',
                  style: theme.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ],
            ),
            const SizedBox(height: 12),
            for (var i = 0; i < _questions.length; i++) ...<Widget>[
              if (i > 0) const Divider(height: 24),
              _buildQuestionBlock(context, _questions[i]),
            ],
            const SizedBox(height: 14),
            if (widget.isSubmitting)
              const Row(
                children: <Widget>[
                  SizedBox(
                    width: 16,
                    height: 16,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  ),
                  SizedBox(width: 8),
                  Text('正在提交回答…'),
                ],
              )
            else
              Align(
                alignment: Alignment.centerRight,
                child: FilledButton(
                  key: ValueKey<String>('question-submit-${widget.request.id}'),
                  onPressed: _canSubmit ? _handleSubmit : null,
                  child: const Text('提交回答'),
                ),
              ),
          ],
        ),
      ),
    );
  }

  Widget _buildQuestionBlock(BuildContext context, QuestionItem item) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final selected = _selectedByQuestion[item.id] ?? const <String>{};
    final controller = _controllers[item.id]!;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: <Widget>[
        if (item.header != null && item.header!.trim().isNotEmpty) ...<Widget>[
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
            decoration: BoxDecoration(
              color: scheme.primaryContainer,
              borderRadius: BorderRadius.circular(6),
            ),
            child: Text(
              item.header!,
              style: theme.textTheme.labelSmall?.copyWith(
                color: scheme.onPrimaryContainer,
                fontWeight: FontWeight.w600,
              ),
            ),
          ),
          const SizedBox(height: 6),
        ],
        Text(
          item.question,
          style: theme.textTheme.bodyMedium?.copyWith(
            fontWeight: FontWeight.w600,
          ),
        ),
        if (item.options.isNotEmpty) ...<Widget>[
          const SizedBox(height: 8),
          Text(
            item.multiSelect ? '可多选' : '单选',
            style: theme.textTheme.labelSmall?.copyWith(
              color: scheme.onSurfaceVariant,
            ),
          ),
          const SizedBox(height: 6),
          for (final option in item.options) ...<Widget>[
            _QuestionOptionTile(
              option: option,
              multiSelect: item.multiSelect,
              selected: selected.contains(option.label),
              enabled: !widget.isSubmitting,
              onTap: () => _toggleOption(item, option.label),
            ),
            const SizedBox(height: 6),
          ],
        ],
        const SizedBox(height: 6),
        TextField(
          key: ValueKey<String>('question-input-${item.id}'),
          controller: controller,
          enabled: !widget.isSubmitting,
          minLines: 1,
          maxLines: 3,
          onChanged: (_) => setState(() {}),
          decoration: InputDecoration(
            hintText: item.options.isEmpty ? '请输入回答内容…' : '自定义回答或补充说明（可选）',
          ),
        ),
      ],
    );
  }
}

class _QuestionOptionTile extends StatelessWidget {
  const _QuestionOptionTile({
    required this.option,
    required this.multiSelect,
    required this.selected,
    required this.enabled,
    required this.onTap,
  });

  final QuestionOption option;
  final bool multiSelect;
  final bool selected;
  final bool enabled;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    return InkWell(
      onTap: enabled ? onTap : null,
      borderRadius: BorderRadius.circular(10),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 10),
        decoration: BoxDecoration(
          color: selected
              ? scheme.primaryContainer.withValues(alpha: 0.45)
              : scheme.surfaceContainerLow,
          borderRadius: BorderRadius.circular(10),
          border: Border.all(
            color: selected ? scheme.primary : scheme.outlineVariant,
          ),
        ),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Icon(
              multiSelect
                  ? (selected ? Icons.check_box : Icons.check_box_outline_blank)
                  : (selected
                        ? Icons.radio_button_checked
                        : Icons.radio_button_off),
              size: 20,
              color: selected ? scheme.primary : scheme.onSurfaceVariant,
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Text(
                    option.label,
                    style: theme.textTheme.bodyMedium?.copyWith(
                      fontWeight: selected ? FontWeight.w600 : FontWeight.w500,
                    ),
                  ),
                  if (option.description != null &&
                      option.description!.trim().isNotEmpty) ...<Widget>[
                    const SizedBox(height: 2),
                    Text(
                      option.description!,
                      style: theme.textTheme.bodySmall?.copyWith(
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                  ],
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}
