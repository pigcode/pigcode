import 'package:flutter/material.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import '../../app/theme.dart';
import 'kb_personal.dart';

/// Display labels are local. The host receives the schema's key and typed
/// value, so a mention in the body cannot satisfy an owner filter.
Future<KbSearchProperty?> editKbSearchProperty(
  BuildContext context, {
  required List<KbNoteType> types,
  required String query,
  KbSearchProperty? initial,
}) {
  final fields = <String, KbFieldDef>{
    'owner': const KbFieldDef(
      key: 'owner',
      label: '负责人',
      kind: KbFieldKind.text,
    ),
    for (final type in types)
      for (final field in type.fields) field.key: field,
  };
  return showModalBottomSheet<KbSearchProperty>(
    context: context,
    isScrollControlled: true,
    useSafeArea: true,
    builder: (_) => _Editor(fields: fields, initial: initial, query: query),
  );
}

class _Editor extends StatefulWidget {
  const _Editor({required this.fields, required this.query, this.initial});
  final Map<String, KbFieldDef> fields;
  final KbSearchProperty? initial;
  final String query;
  @override
  State<_Editor> createState() => _EditorState();
}

class _EditorState extends State<_Editor> {
  late KbFieldDef field;
  late final TextEditingController controller;
  String? error;
  @override
  void initState() {
    super.initState();
    final previous = widget.initial?.condition;
    field = widget.fields[previous?.field] ?? widget.fields['owner']!;
    final raw = widget.query.trim();
    final initial =
        previous?.value?.toString() ??
        (raw.runes.length <= 6 && !RegExp(r'[\s#/?？]').hasMatch(raw)
            ? raw
            : '');
    controller = TextEditingController(text: initial);
  }

  @override
  void dispose() {
    controller.dispose();
    super.dispose();
  }

  void apply() {
    if (!controller.value.composing.isCollapsed) return;
    final raw = controller.text.trim();
    final option = field.options
        .where((o) => o.value == raw || o.label == raw)
        .firstOrNull;
    final Object? value = switch (field.kind) {
      KbFieldKind.number => num.tryParse(raw),
      KbFieldKind.boolean => switch (raw) {
        'true' || '是' => true,
        'false' || '否' => false,
        _ => null,
      },
      _ => option?.value ?? raw,
    };
    if (raw.isEmpty || value == null || (value is num && !value.isFinite)) {
      setState(() => error = '请填写有效的${field.label}');
      return;
    }
    final display =
        option?.label ?? (value is bool ? (value ? '是' : '否') : raw);
    Navigator.of(context).pop(
      KbSearchProperty(
        caption: '${field.label} · $display',
        condition: KbFilterExprCondition(
          field: field.key,
          cmp: field.multiple || field.kind == KbFieldKind.multiSelect
              ? KbFilterOp.contains
              : KbFilterOp.eq,
          value: value,
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final options = field.kind == KbFieldKind.boolean
        ? const [
            KbSelectOption(label: '是', value: 'true'),
            KbSelectOption(label: '否', value: 'false'),
          ]
        : field.options;
    return SafeArea(
      top: false,
      child: Padding(
        padding: EdgeInsets.only(
          bottom: MediaQuery.viewInsetsOf(context).bottom,
        ),
        child: SingleChildScrollView(
          padding: const EdgeInsets.fromLTRB(20, 14, 20, 18),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  Expanded(
                    child: Text(
                      '筛选属性',
                      style: TextStyle(
                        fontSize: 16,
                        fontWeight: FontWeight.w600,
                        color: colors.textPrimary,
                      ),
                    ),
                  ),
                  IconButton(
                    tooltip: '取消',
                    onPressed: () => Navigator.pop(context),
                    icon: const Icon(Icons.close_rounded, size: 18),
                  ),
                ],
              ),
              const SizedBox(height: 10),
              DropdownButtonFormField<String>(
                key: const ValueKey('kb-property-field'),
                initialValue: field.key,
                isExpanded: true,
                decoration: const InputDecoration(
                  labelText: '笔记属性',
                  isDense: true,
                ),
                items: [
                  for (final entry in widget.fields.values)
                    DropdownMenuItem(
                      value: entry.key,
                      child: Text(
                        '${entry.label}  ·  ${entry.key}',
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                ],
                onChanged: (key) {
                  if (key == null || key == field.key) return;
                  setState(() {
                    field = widget.fields[key]!;
                    controller.clear();
                    error = null;
                  });
                },
              ),
              const SizedBox(height: 12),
              if (options.isNotEmpty)
                DropdownButtonFormField<String>(
                  key: ValueKey('kb-property-option-${field.key}'),
                  initialValue: options.any((o) => o.value == controller.text)
                      ? controller.text
                      : null,
                  isExpanded: true,
                  items: [
                    for (final option in options)
                      DropdownMenuItem(
                        value: option.value,
                        child: Text(
                          option.label,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                  ],
                  onChanged: (value) => setState(() {
                    controller.text = value ?? '';
                    error = null;
                  }),
                  decoration: InputDecoration(
                    labelText:
                        field.multiple || field.kind == KbFieldKind.multiSelect
                        ? '包含'
                        : '等于',
                    errorText: error,
                    isDense: true,
                  ),
                )
              else
                TextField(
                  key: const ValueKey('kb-property-value'),
                  controller: controller,
                  autofocus: true,
                  decoration: InputDecoration(
                    labelText: field.multiple ? '包含' : '等于',
                    hintText: '输入${field.label}',
                    errorText: error,
                    isDense: true,
                  ),
                  keyboardType: field.kind == KbFieldKind.number
                      ? const TextInputType.numberWithOptions(
                          decimal: true,
                          signed: true,
                        )
                      : TextInputType.text,
                  textInputAction: TextInputAction.search,
                  onSubmitted: (_) => apply(),
                ),
              const SizedBox(height: 16),
              FilledButton(
                key: const ValueKey('kb-property-apply'),
                onPressed: apply,
                child: const Text('应用筛选'),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
