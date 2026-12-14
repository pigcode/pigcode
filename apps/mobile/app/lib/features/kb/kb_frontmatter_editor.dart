import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import '../../app/theme.dart';
import '../../state/kb.dart';
import 'kb_property_value.dart';

/// Concrete schema-validated value produced by [resolveKbDiagnosticQuickFix]
/// when a diagnostic can be repaired safely without writing host prose into
/// YAML frontmatter.
final class KbDiagnosticQuickFix {
  const KbDiagnosticQuickFix({required this.value});

  final Object value;
}

/// Resolves a concrete, schema-valid 1-tap fix value for [diagnostic] using
/// [field] and [currentValue].
///
/// `pigcode-kb` emits human-readable prose in `diagnostic.suggestedFix` (e.g.
/// `"Choose one of: proposed, accepted, deprecated"` or
/// `"Format as ISO-8601 UTC (e.g. 2026-12-07T10:00:00Z)"`). This resolver NEVER
/// returns unvalidated prose as a YAML value; when no concrete valid value can
/// be derived from [field], it returns `null` so the UI displays `suggestedFix`
/// strictly as a hint and opens the manual property editor instead.
KbDiagnosticQuickFix? resolveKbDiagnosticQuickFix({
  required KbPropertyDiagnostic diagnostic,
  required KbFieldDef? field,
  required Object? currentValue,
}) {
  if (field == null) {
    return null;
  }
  if (diagnostic.kind == KbDiagnosticKind.brokenRelation) {
    return null;
  }

  final validOptions = field.options.map((o) => o.value).toSet();

  if (diagnostic.kind == KbDiagnosticKind.missingRequired) {
    final def = field.defaultValue;
    if (def != null) {
      return KbDiagnosticQuickFix(value: def);
    }
    return switch (field.kind) {
      KbFieldKind.select when field.options.isNotEmpty => KbDiagnosticQuickFix(
        value: field.options.first.value,
      ),
      KbFieldKind.multiSelect when field.options.isNotEmpty =>
        KbDiagnosticQuickFix(value: <String>[field.options.first.value]),
      KbFieldKind.boolean => const KbDiagnosticQuickFix(value: false),
      _ => null,
    };
  }

  switch (field.kind) {
    case KbFieldKind.select:
      if (field.options.isEmpty) {
        return null;
      }
      final suggested = diagnostic.suggestedFix?.trim();
      if (suggested != null && validOptions.contains(suggested)) {
        return KbDiagnosticQuickFix(value: suggested);
      }
      final def = field.defaultValue;
      if (def is String && validOptions.contains(def)) {
        return KbDiagnosticQuickFix(value: def);
      }
      return KbDiagnosticQuickFix(value: field.options.first.value);

    case KbFieldKind.multiSelect:
      if (currentValue is String) {
        final trimmed = currentValue.trim();
        if (trimmed.isNotEmpty &&
            (validOptions.isEmpty || validOptions.contains(trimmed))) {
          return KbDiagnosticQuickFix(value: <String>[trimmed]);
        }
      } else if (currentValue is List<Object?>) {
        final filtered = currentValue
            .whereType<String>()
            .where((s) => validOptions.isEmpty || validOptions.contains(s))
            .toList(growable: false);
        if (filtered.isNotEmpty) {
          return KbDiagnosticQuickFix(value: filtered);
        }
      }
      final def = field.defaultValue;
      if (def is List<Object?>) {
        final filteredDef = def
            .whereType<String>()
            .where((s) => validOptions.isEmpty || validOptions.contains(s))
            .toList(growable: false);
        if (filteredDef.isNotEmpty) {
          return KbDiagnosticQuickFix(value: filteredDef);
        }
      }
      if (field.options.isNotEmpty) {
        return KbDiagnosticQuickFix(value: <String>[field.options.first.value]);
      }
      return null;

    case KbFieldKind.boolean:
      if (currentValue is String) {
        final lower = currentValue.trim().toLowerCase();
        if (lower == 'true' || lower == 'yes' || lower == '1') {
          return const KbDiagnosticQuickFix(value: true);
        }
        if (lower == 'false' || lower == 'no' || lower == '0') {
          return const KbDiagnosticQuickFix(value: false);
        }
      } else if (currentValue is num) {
        return KbDiagnosticQuickFix(value: currentValue != 0);
      }
      if (field.defaultValue is bool) {
        return KbDiagnosticQuickFix(value: field.defaultValue as bool);
      }
      return const KbDiagnosticQuickFix(value: false);

    case KbFieldKind.number:
      if (currentValue is String) {
        final parsed = num.tryParse(currentValue.trim());
        if (parsed != null) {
          return KbDiagnosticQuickFix(value: parsed);
        }
      }
      if (field.defaultValue is num) {
        return KbDiagnosticQuickFix(value: field.defaultValue as num);
      }
      return null;

    case KbFieldKind.text:
      if (diagnostic.kind == KbDiagnosticKind.typeMismatch &&
          currentValue != null) {
        return KbDiagnosticQuickFix(value: currentValue.toString());
      }
      if (field.defaultValue is String) {
        return KbDiagnosticQuickFix(value: field.defaultValue as String);
      }
      return null;

    case KbFieldKind.relation:
      if (field.multiple &&
          diagnostic.kind == KbDiagnosticKind.typeMismatch &&
          currentValue is String &&
          currentValue.trim().isNotEmpty) {
        return KbDiagnosticQuickFix(value: <String>[currentValue.trim()]);
      }
      return null;

    case KbFieldKind.date:
    case KbFieldKind.datetime:
    case KbFieldKind.url:
    case KbFieldKind.unknown:
      return null;
  }
}

/// Modal bottom sheet displaying the active note's YAML Frontmatter properties
/// and non-blocking soft schema diagnostics without adding any grey top bar
/// above the reading canvas.
class KbFrontmatterSheet extends ConsumerWidget {
  const KbFrontmatterSheet({
    super.key,
    required this.tabKey,
    required this.readOnly,
  });

  final String tabKey;
  final bool readOnly;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final colors = PigcodeColors.of(context);
    final kbState = ref.watch(kbProvider);
    KbOpenTab? tab;
    for (final candidate in kbState.openTabs) {
      if (candidate.key == tabKey) {
        tab = candidate;
        break;
      }
    }
    if (tab == null) {
      return const SizedBox.shrink();
    }
    final activeTab = tab;
    final diagnostics = activeTab.note.diagnostics;

    return SafeArea(
      top: false,
      child: ConstrainedBox(
        constraints: BoxConstraints(
          maxHeight: MediaQuery.sizeOf(context).height * 0.72,
        ),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Padding(
              padding: const EdgeInsets.fromLTRB(20, 14, 12, 10),
              child: Row(
                children: <Widget>[
                  Text(
                    '笔记属性',
                    style: TextStyle(
                      fontSize: 16,
                      fontWeight: FontWeight.w600,
                      color: colors.textPrimary,
                    ),
                  ),
                  if (diagnostics.isNotEmpty) ...<Widget>[
                    const SizedBox(width: 8),
                    Container(
                      key: const ValueKey<String>('kb-frontmatter-diag-badge'),
                      padding: const EdgeInsets.symmetric(
                        horizontal: 8,
                        vertical: 2,
                      ),
                      decoration: BoxDecoration(
                        color: colors.warningTint,
                        borderRadius: BorderRadius.circular(999),
                        border: Border.all(
                          color: colors.warningBorder,
                          width: 0.5,
                        ),
                      ),
                      child: Text(
                        '${diagnostics.length} 项校验提示',
                        style: TextStyle(
                          fontSize: 11,
                          fontWeight: FontWeight.w500,
                          color: colors.warning,
                        ),
                      ),
                    ),
                  ],
                  const Spacer(),
                  IconButton(
                    key: const ValueKey<String>('kb-frontmatter-sheet-close'),
                    tooltip: '关闭',
                    onPressed: () => Navigator.of(context).pop(),
                    icon: Icon(
                      Icons.close_rounded,
                      size: 20,
                      color: colors.textMuted,
                    ),
                  ),
                ],
              ),
            ),
            const PigcodeHairline(),
            Flexible(
              child: SingleChildScrollView(
                child: KbFrontmatterEditor(
                  tab: activeTab,
                  noteTypes: kbState.noteTypes,
                  readOnly: readOnly,
                  initiallyExpanded: true,
                  embeddedInSheet: true,
                  onSaveProperties: (patch, {noteType}) async {
                    await ref
                        .read(kbProvider.notifier)
                        .updateTabProperties(
                          activeTab.key,
                          propertiesPatch: patch,
                          noteType: noteType,
                        );
                  },
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// Collapsible YAML Frontmatter property editor with strong-typed note-type
/// field controls and non-blocking soft validation diagnostics.
class KbFrontmatterEditor extends StatefulWidget {
  const KbFrontmatterEditor({
    super.key,
    required this.tab,
    required this.noteTypes,
    required this.readOnly,
    required this.onSaveProperties,
    this.initiallyExpanded = false,
    this.embeddedInSheet = false,
  });

  final KbOpenTab tab;
  final List<KbNoteType> noteTypes;
  final bool readOnly;
  final bool initiallyExpanded;
  final bool embeddedInSheet;
  final Future<void> Function(
    Map<String, Object?> propertiesPatch, {
    String? noteType,
  })
  onSaveProperties;

  @override
  State<KbFrontmatterEditor> createState() => _KbFrontmatterEditorState();
}

class _KbFrontmatterEditorState extends State<KbFrontmatterEditor> {
  late bool _expanded;

  @override
  void initState() {
    super.initState();
    _expanded = widget.initiallyExpanded || widget.embeddedInSheet;
  }

  KbNoteType? get _activeTypeDef {
    final slug = widget.tab.workingNoteType;
    if (slug == null || slug.isEmpty) {
      return null;
    }
    for (final t in widget.noteTypes) {
      if (t.slug == slug) {
        return t;
      }
    }
    return null;
  }

  Future<void> _editScalarProperty(
    String key,
    Object? currentValue, {
    String? label,
  }) async {
    final tabKey=widget.tab.key;
    final result = await showDialog<String?>(
      context: context,
      builder: (_) => _EditScalarPropertyDialog(
        propKey: key,
        label: label ?? key,
        initialValue: currentValue == null ? '' : _stringifyValue(currentValue),
      ),
    );
    if (result == null || !mounted || widget.tab.key!=tabKey) return;
    if (result==kbPropertyText(currentValue)) return;
    await _saveText(key,result,currentValue);
  }

  Future<void> _saveText(String key,String raw,Object? original) async {
    try {
      final next=kbPropertyFromText(key,raw,original:original,field:_findSchemaField(_activeTypeDef,key));
      await widget.onSaveProperties(<String, Object?>{key:next});
    } on FormatException catch(e) {
      if(mounted) {
        ScaffoldMessenger.maybeOf(context)?.showSnackBar(SnackBar(content:Text(e.message)));
      }
    }
  }

  Future<void> _addProperty() async {
    final tabKey=widget.tab.key;
    final submitted = await showDialog<({String key, String value})?>(
      context: context,
      builder: (_) => const _AddPropertyDialog(),
    );
    if (submitted == null || !mounted || widget.tab.key!=tabKey) return;
    if (kbInternalPropertyKeys.contains(submitted.key)||widget.tab.workingProperties.containsKey(submitted.key)) {
      ScaffoldMessenger.maybeOf(context)?.showSnackBar(const SnackBar(content:Text('属性名已存在或属于系统保留字段。')));
      return;
    }
    await _saveText(submitted.key,submitted.value,null);
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final props = widget.tab.workingProperties;
    final diagnostics = widget.tab.note.diagnostics;
    final activeType = _activeTypeDef;
    final propCount = widget.tab.userPropertyCount;

    return Container(
      key: const ValueKey<String>('kb-frontmatter-editor'),
      decoration: widget.embeddedInSheet
          ? null
          : BoxDecoration(
              color: colors.field,
              border: Border(
                bottom: BorderSide(color: colors.hairline, width: 0.5),
              ),
            ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          if (!widget.embeddedInSheet)
            InkWell(
              key: const ValueKey<String>('kb-frontmatter-toggle'),
              onTap: () => setState(() => _expanded = !_expanded),
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 16,
                  vertical: 9,
                ),
                child: Row(
                  children: <Widget>[
                    Icon(
                      Icons.tune_rounded,
                      size: 14,
                      color: colors.textSecondary,
                    ),
                    const SizedBox(width: 6),
                    Text(
                      activeType != null
                          ? '属性 · ${activeType.name}（$propCount）'
                          : '属性（$propCount）',
                      style: TextStyle(
                        fontSize: 12.5,
                        fontWeight: FontWeight.w500,
                        color: colors.textPrimary,
                      ),
                    ),
                    if (diagnostics.isNotEmpty) ...<Widget>[
                      const SizedBox(width: 8),
                      Container(
                        key: const ValueKey<String>(
                          'kb-frontmatter-diag-badge',
                        ),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 6,
                          vertical: 2,
                        ),
                        decoration: BoxDecoration(
                          color: colors.warningTint,
                          borderRadius: BorderRadius.circular(999),
                          border: Border.all(
                            color: colors.warningBorder,
                            width: 0.5,
                          ),
                        ),
                        child: Text(
                          '${diagnostics.length} 项校验提示',
                          style: TextStyle(
                            fontSize: 10.5,
                            fontWeight: FontWeight.w500,
                            color: colors.warning,
                          ),
                        ),
                      ),
                    ],
                    const Spacer(),
                    Icon(
                      _expanded
                          ? Icons.expand_less_rounded
                          : Icons.expand_more_rounded,
                      size: 18,
                      color: colors.textMuted,
                    ),
                  ],
                ),
              ),
            ),
          if (_expanded) ...<Widget>[
            if (!widget.embeddedInSheet) const PigcodeHairline(),
            Padding(
              padding: EdgeInsets.fromLTRB(
                widget.embeddedInSheet ? 20 : 16,
                12,
                widget.embeddedInSheet ? 20 : 16,
                20,
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  // Note type selector row (guarded against unknown soft-schema slugs).
                  if (widget.noteTypes.isNotEmpty ||
                      (widget.tab.workingNoteType?.isNotEmpty ?? false)) ...<Widget>[
                    _buildNoteTypeRow(colors),
                    const SizedBox(height: 8),
                  ],
                  // Schema-defined typed fields first.
                  if (activeType != null)
                    for (final field in activeType.fields)
                      _buildTypedFieldRow(
                        colors,
                        field,
                        props[field.key],
                      ),
                  // Additional / freeform user properties (excluding internal system metadata).
                  for (final entry in props.entries)
                    if (!_isSchemaField(activeType, entry.key) &&
                        entry.key != 'type' &&
                        !kbInternalPropertyKeys.contains(entry.key))
                      _buildFreeformPropertyRow(colors, entry.key, entry.value),
                  // Soft diagnostics (non-blocking; never writes host prose into YAML).
                  if (diagnostics.isNotEmpty) ...<Widget>[
                    const SizedBox(height: 8),
                    for (final diag in diagnostics)
                      _buildDiagnosticRow(colors, activeType, props, diag),
                  ],
                  if (!widget.readOnly) ...<Widget>[
                    const SizedBox(height: 8),
                    Align(
                      alignment: Alignment.centerLeft,
                      child: OutlinedButton.icon(
                        key: const ValueKey<String>('kb-add-property-button'),
                        onPressed: _addProperty,
                        style: OutlinedButton.styleFrom(
                          padding: const EdgeInsets.symmetric(
                            horizontal: 10,
                            vertical: 4,
                          ),
                          minimumSize: const Size(0, 30),
                        ),
                        icon: const Icon(Icons.add_rounded, size: 14),
                        label: const Text(
                          '新增属性',
                          style: TextStyle(fontSize: 12),
                        ),
                      ),
                    ),
                  ],
                ],
              ),
            ),
          ],
        ],
      ),
    );
  }

  bool _isSchemaField(KbNoteType? type, String key) {
    if (type == null) {
      return false;
    }
    return type.fields.any((f) => f.key == key);
  }

  KbFieldDef? _findSchemaField(KbNoteType? type, String key) {
    if (type == null) {
      return null;
    }
    for (final field in type.fields) {
      if (field.key == key) {
        return field;
      }
    }
    return null;
  }

  Widget _buildNoteTypeRow(PigcodeColors colors) {
    final currentSlug = widget.tab.workingNoteType ?? '';
    final seenSlugs = <String>{''};
    final items = <DropdownMenuItem<String>>[
      const DropdownMenuItem<String>(
        value: '',
        child: Text('自由笔记（无类型）'),
      ),
    ];
    for (final t in widget.noteTypes) {
      if (seenSlugs.add(t.slug)) {
        items.add(
          DropdownMenuItem<String>(value: t.slug, child: Text(t.name)),
        );
      }
    }
    if (currentSlug.isNotEmpty && seenSlugs.add(currentSlug)) {
      items.add(
        DropdownMenuItem<String>(
          value: currentSlug,
          child: Text('$currentSlug（未定义类型）'),
        ),
      );
    }

    return Row(
      children: <Widget>[
        SizedBox(
          width: 86,
          child: Text(
            '笔记类型',
            style: TextStyle(fontSize: 12, color: colors.textMuted),
          ),
        ),
        Expanded(
          child: DropdownButtonHideUnderline(
            child: DropdownButton<String>(
              key: const ValueKey<String>('kb-prop-type-dropdown'),
              isDense: true,
              value: currentSlug,
              dropdownColor: colors.elevated,
              style: TextStyle(fontSize: 12.5, color: colors.textPrimary),
              items: items,
              onChanged: widget.readOnly
                  ? null
                  : (val) {
                      if (val != null) {
                        widget.onSaveProperties(
                          const <String, Object?>{},
                          noteType: val,
                        );
                      }
                    },
            ),
          ),
        ),
      ],
    );
  }

  Widget _buildDiagnosticRow(
    PigcodeColors colors,
    KbNoteType? activeType,
    Map<String, Object?> props,
    KbPropertyDiagnostic diag,
  ) {
    final field = _findSchemaField(activeType, diag.fieldKey);
    final currentValue = props[diag.fieldKey];
    final quickFix = resolveKbDiagnosticQuickFix(
      diagnostic: diag,
      field: field,
      currentValue: currentValue,
    );
    return _DiagnosticRow(
      colors: colors,
      diagnostic: diag,
      onApplyFix: widget.readOnly || quickFix == null
          ? null
          : () => widget.onSaveProperties(<String, Object?>{
              diag.fieldKey: quickFix.value,
            }),
      onEditManually: widget.readOnly || quickFix != null
          ? null
          : () => _editScalarProperty(
              diag.fieldKey,
              currentValue,
              label: field?.label ?? diag.fieldKey,
            ),
    );
  }

  Widget _buildTypedFieldRow(
    PigcodeColors colors,
    KbFieldDef field,
    Object? value,
  ) {
    Widget editorWidget;
    if (field.kind == KbFieldKind.boolean) {
      final boolVal = value is bool ? value : value?.toString() == 'true';
      editorWidget = Align(
        alignment: Alignment.centerLeft,
        child: Switch.adaptive(
          key: ValueKey<String>('kb-prop-bool-${field.key}'),
          value: boolVal,
          onChanged: widget.readOnly
              ? null
              : (next) => widget.onSaveProperties(<String, Object?>{
                  field.key: next,
                }),
        ),
      );
    } else if (field.kind == KbFieldKind.select && field.options.isNotEmpty) {
      final current = value?.toString();
      final matchesOption = field.options.any((o) => o.value == current);
      editorWidget = DropdownButtonHideUnderline(
        child: DropdownButton<String>(
          key: ValueKey<String>('kb-prop-select-${field.key}'),
          isDense: true,
          value: matchesOption ? current : null,
          hint: Text(
            current ?? '选择${field.label}',
            style: TextStyle(fontSize: 12.5, color: colors.textMuted),
          ),
          dropdownColor: colors.elevated,
          style: TextStyle(fontSize: 12.5, color: colors.textPrimary),
          items: <DropdownMenuItem<String>>[
            for (final opt in field.options)
              DropdownMenuItem<String>(
                value: opt.value,
                child: Text(opt.label),
              ),
          ],
          onChanged: widget.readOnly
              ? null
              : (next) {
                  if (next != null) {
                    widget.onSaveProperties(<String, Object?>{field.key: next});
                  }
                },
        ),
      );
    } else {
      editorWidget = InkWell(
        key: ValueKey<String>('kb-prop-edit-${field.key}'),
        onTap: widget.readOnly
            ? null
            : () => _editScalarProperty(field.key, value, label: field.label),
        child: Padding(
          padding: const EdgeInsets.symmetric(vertical: 4),
          child: Text(
            value == null ? '未设置' : _stringifyValue(value),
            style: TextStyle(
              fontSize: 12.5,
              color: value == null ? colors.textMuted : colors.textPrimary,
            ),
          ),
        ),
      );
    }

    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 3),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.center,
        children: <Widget>[
          SizedBox(
            width: 86,
            child: Text(
              field.required ? '${field.label} *' : field.label,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(fontSize: 12, color: colors.textMuted),
            ),
          ),
          Expanded(child: editorWidget),
        ],
      ),
    );
  }

  Widget _buildFreeformPropertyRow(
    PigcodeColors colors,
    String key,
    Object? value,
  ) {
    final readOnlySystem = key == 'created_at' || key == 'updated_at';
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 3),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.center,
        children: <Widget>[
          SizedBox(
            width: 86,
            child: Text(
              key,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(fontSize: 12, color: colors.textMuted),
            ),
          ),
          Expanded(
            child: InkWell(
              key: ValueKey<String>('kb-prop-row-$key'),
              onTap: widget.readOnly || readOnlySystem
                  ? null
                  : () => _editScalarProperty(key, value),
              child: Padding(
                padding: const EdgeInsets.symmetric(vertical: 3),
                child: Text(
                  _stringifyValue(value),
                  maxLines: 2,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: 12.5,
                    color: readOnlySystem
                        ? colors.textSecondary
                        : colors.textPrimary,
                  ),
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }

  String _stringifyValue(Object? value) => kbPropertyText(value);
}

class _DiagnosticRow extends StatelessWidget {
  const _DiagnosticRow({
    required this.colors,
    required this.diagnostic,
    this.onApplyFix,
    this.onEditManually,
  });

  final PigcodeColors colors;
  final KbPropertyDiagnostic diagnostic;
  final VoidCallback? onApplyFix;
  final VoidCallback? onEditManually;

  @override
  Widget build(BuildContext context) {
    final hint = diagnostic.suggestedFix?.trim();
    return Container(
      margin: const EdgeInsets.only(bottom: 6),
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
      decoration: BoxDecoration(
        color: colors.warningTint,
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: colors.warningBorder, width: 0.5),
      ),
      child: Row(
        children: <Widget>[
          Icon(Icons.warning_amber_rounded, size: 15, color: colors.warning),
          const SizedBox(width: 8),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: <Widget>[
                Text(
                  '${diagnostic.fieldKey}: ${diagnostic.message}',
                  style: TextStyle(fontSize: 12, color: colors.textPrimary),
                ),
                if (hint != null && hint.isNotEmpty) ...<Widget>[
                  const SizedBox(height: 2),
                  Text(
                    '建议：$hint',
                    style: TextStyle(
                      fontSize: 11,
                      color: colors.textSecondary,
                    ),
                  ),
                ],
              ],
            ),
          ),
          if (onApplyFix != null)
            TextButton(
              key: ValueKey<String>('kb-diag-fix-${diagnostic.fieldKey}'),
              onPressed: onApplyFix,
              style: TextButton.styleFrom(
                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
                minimumSize: const Size(0, 26),
              ),
              child: Text(
                '修复',
                style: TextStyle(fontSize: 11.5, color: colors.warning),
              ),
            )
          else if (onEditManually != null)
            TextButton(
              key: ValueKey<String>('kb-diag-edit-${diagnostic.fieldKey}'),
              onPressed: onEditManually,
              style: TextButton.styleFrom(
                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
                minimumSize: const Size(0, 26),
              ),
              child: Text(
                '编辑',
                style: TextStyle(fontSize: 11.5, color: colors.warning),
              ),
            ),
        ],
      ),
    );
  }
}

class _EditScalarPropertyDialog extends StatefulWidget {
  const _EditScalarPropertyDialog({
    required this.propKey,
    required this.label,
    required this.initialValue,
  });

  final String propKey;
  final String label;
  final String initialValue;

  @override
  State<_EditScalarPropertyDialog> createState() =>
      _EditScalarPropertyDialogState();
}

class _EditScalarPropertyDialogState extends State<_EditScalarPropertyDialog> {
  late final TextEditingController _controller;

  @override
  void initState() {
    super.initState();
    _controller = TextEditingController(text: widget.initialValue);
  }

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: Text('编辑属性 · ${widget.label}'),
      content: SizedBox(
        width: 300,
        child: TextField(
          key: ValueKey<String>('kb-prop-dialog-input-${widget.propKey}'),
          controller: _controller,
          autofocus: true,
          decoration: InputDecoration(
            hintText: '输入属性值（留空移除）',
            labelText: widget.label,
          ),
        ),
      ),
      actions: <Widget>[
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('取消'),
        ),
        FilledButton(
          key: const ValueKey<String>('kb-prop-dialog-save'),
          onPressed: () => Navigator.of(context).pop(_controller.text),
          child: const Text('保存'),
        ),
      ],
    );
  }
}

class _AddPropertyDialog extends StatefulWidget {
  const _AddPropertyDialog();

  @override
  State<_AddPropertyDialog> createState() => _AddPropertyDialogState();
}

class _AddPropertyDialogState extends State<_AddPropertyDialog> {
  final TextEditingController _keyCtrl = TextEditingController();
  final TextEditingController _valCtrl = TextEditingController();

  @override
  void dispose() {
    _keyCtrl.dispose();
    _valCtrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('新增属性'),
      content: SizedBox(
        width: 300,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: <Widget>[
            TextField(
              key: const ValueKey<String>('kb-add-prop-key'),
              controller: _keyCtrl,
              autofocus: true,
              decoration: const InputDecoration(
                labelText: '属性键名',
                hintText: '例如 status、owner',
              ),
            ),
            const SizedBox(height: 10),
            TextField(
              key: const ValueKey<String>('kb-add-prop-value'),
              controller: _valCtrl,
              decoration: const InputDecoration(
                labelText: '属性值',
                hintText: '输入文本或逗号分隔标签',
              ),
            ),
          ],
        ),
      ),
      actions: <Widget>[
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('取消'),
        ),
        FilledButton(
          key: const ValueKey<String>('kb-add-prop-confirm'),
          onPressed: () {
            final k = _keyCtrl.text.trim();
            if (k.isNotEmpty) {
              Navigator.of(context).pop((key: k, value: _valCtrl.text.trim()));
            }
          },
          child: const Text('添加'),
        ),
      ],
    );
  }
}
