import 'package:flutter/material.dart';
import 'package:pigcode_transport/pigcode_transport.dart';

import '../../app/theme.dart';

/// Refined hairline interactive question card anchored cleanly above the
/// composer for Agent `AskUserQuestion` requests.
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
    final c = PigcodeColors.of(context);

    return Container(
      key: ValueKey<String>('question-card-${widget.request.id}'),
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
          Row(
            children: <Widget>[
              Icon(
                Icons.help_outline_rounded,
                size: 16,
                color: c.textSecondary,
              ),
              const SizedBox(width: 7),
              Text(
                'Agent 提问',
                style: TextStyle(
                  fontSize: 14,
                  fontWeight: FontWeight.w500,
                  color: c.textPrimary,
                ),
              ),
            ],
          ),
          const SizedBox(height: 12),
          for (var i = 0; i < _questions.length; i++) ...<Widget>[
            if (i > 0) ...<Widget>[
              const SizedBox(height: 12),
              const PigcodeHairline(),
              const SizedBox(height: 12),
            ],
            _buildQuestionBlock(context, _questions[i]),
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
                  '正在提交回答…',
                  style: TextStyle(fontSize: 12.5, color: c.textSecondary),
                ),
              ],
            )
          else
            Align(
              alignment: Alignment.centerRight,
              child: FilledButton(
                key: ValueKey<String>('question-submit-${widget.request.id}'),
                style: FilledButton.styleFrom(
                  backgroundColor: c.primaryBg,
                  foregroundColor: c.primaryFg,
                  disabledBackgroundColor: c.selected,
                  disabledForegroundColor: c.textMuted,
                  shape: const StadiumBorder(),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 16,
                    vertical: 7,
                  ),
                  minimumSize: const Size(0, 34),
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: _canSubmit ? _handleSubmit : null,
                child: const Text(
                  '提交回答',
                  style: TextStyle(fontSize: 13, fontWeight: FontWeight.w500),
                ),
              ),
            ),
        ],
      ),
    );
  }

  Widget _buildQuestionBlock(BuildContext context, QuestionItem item) {
    final c = PigcodeColors.of(context);
    final selected = _selectedByQuestion[item.id] ?? const <String>{};
    final controller = _controllers[item.id]!;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: <Widget>[
        if (item.header != null && item.header!.trim().isNotEmpty) ...<Widget>[
          Text(
            '${item.header!} · ${item.multiSelect ? '可多选' : '单选'}',
            style: TextStyle(
              fontSize: 11.5,
              fontWeight: FontWeight.w500,
              color: c.textMuted,
            ),
          ),
          const SizedBox(height: 4),
        ],
        Text(
          item.question,
          style: TextStyle(
            fontSize: 14,
            height: 1.4,
            fontWeight: FontWeight.w500,
            color: c.textPrimary,
          ),
        ),
        if (item.options.isNotEmpty) ...<Widget>[
          const SizedBox(height: 8),
          for (var i = 0; i < item.options.length; i++) ...<Widget>[
            if (i > 0) const SizedBox(height: 6),
            _QuestionOptionTile(
              option: item.options[i],
              multiSelect: item.multiSelect,
              selected: selected.contains(item.options[i].label),
              enabled: !widget.isSubmitting,
              onTap: () => _toggleOption(item, item.options[i].label),
            ),
          ],
        ],
        const SizedBox(height: 8),
        Semantics(
          label: item.question,
          child: TextField(
            key: ValueKey<String>('question-input-${item.id}'),
            controller: controller,
            enabled: !widget.isSubmitting,
            minLines: 1,
            maxLines: 3,
            onChanged: (_) => setState(() {}),
            style: TextStyle(fontSize: 13.5, color: c.textPrimary),
            decoration: InputDecoration(
              isDense: true,
              filled: true,
              fillColor: c.field,
              hintText: item.options.isEmpty ? '请输入回答内容…' : '补充说明（可选）',
              hintStyle: TextStyle(fontSize: 13, color: c.textMuted),
              contentPadding: const EdgeInsets.symmetric(
                horizontal: 12,
                vertical: 9,
              ),
              border: OutlineInputBorder(
                borderRadius: BorderRadius.circular(10),
                borderSide: BorderSide(color: c.hairline, width: 0.5),
              ),
              enabledBorder: OutlineInputBorder(
                borderRadius: BorderRadius.circular(10),
                borderSide: BorderSide(color: c.hairline, width: 0.5),
              ),
              focusedBorder: OutlineInputBorder(
                borderRadius: BorderRadius.circular(10),
                borderSide: BorderSide(color: c.focusBorder, width: 0.9),
              ),
            ),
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
    final c = PigcodeColors.of(context);
    return InkWell(
      onTap: enabled ? onTap : null,
      borderRadius: BorderRadius.circular(10),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 11, vertical: 9),
        decoration: BoxDecoration(
          color: selected ? c.selected : c.canvas,
          borderRadius: BorderRadius.circular(10),
          border: Border.all(
            color: selected ? c.focusBorder : c.hairline,
            width: selected ? 0.9 : 0.5,
          ),
        ),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Padding(
              padding: const EdgeInsets.only(top: 1),
              child: Icon(
                multiSelect
                    ? (selected
                          ? Icons.check_box_rounded
                          : Icons.check_box_outline_blank_rounded)
                    : (selected
                          ? Icons.radio_button_checked_rounded
                          : Icons.radio_button_off_rounded),
                size: 18,
                color: selected ? c.primaryBg : c.textMuted,
              ),
            ),
            const SizedBox(width: 9),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Text(
                    option.label,
                    style: TextStyle(
                      fontSize: 13.5,
                      height: 1.35,
                      fontWeight: selected ? FontWeight.w500 : FontWeight.w400,
                      color: c.textPrimary,
                    ),
                  ),
                  if (option.description != null &&
                      option.description!.trim().isNotEmpty) ...<Widget>[
                    const SizedBox(height: 2),
                    Text(
                      option.description!,
                      style: TextStyle(
                        fontSize: 12,
                        height: 1.35,
                        color: c.textMuted,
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
