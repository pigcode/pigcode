import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import '../../app/theme.dart';
import '../../state/kb.dart';

/// Opens the template picker sheet in create-note mode (`kb.template.apply`
/// with `createNote: true`), returning the newly opened [KbOpenTab] or `null`.
Future<KbOpenTab?> showKbTemplateCreateSheet(
  BuildContext context,
  WidgetRef ref, {
  String? folderPrefix,
}) async {
  return showModalBottomSheet<KbOpenTab?>(
    context: context,
    isScrollControlled: true,
    builder: (_) => _KbTemplateSheet(
      insertMode: false,
      folderPrefix: folderPrefix,
    ),
  );
}

/// Opens the template picker sheet in insert-snippet mode (`kb.template.apply`
/// with `createNote: false`) for editor `/` slash completion, returning the
/// rendered Markdown snippet to insert at the caret.
Future<String?> showKbTemplateInsertSheet(
  BuildContext context,
  WidgetRef ref, {
  required String currentRelPath,
  required String currentTitle,
}) async {
  return showModalBottomSheet<String?>(
    context: context,
    isScrollControlled: true,
    builder: (_) => _KbTemplateSheet(
      insertMode: true,
      currentRelPath: currentRelPath,
      currentTitle: currentTitle,
    ),
  );
}

class _KbTemplateSheet extends ConsumerStatefulWidget {
  const _KbTemplateSheet({
    required this.insertMode,
    this.folderPrefix,
    this.currentRelPath,
    this.currentTitle,
  });

  final bool insertMode;
  final String? folderPrefix;
  final String? currentRelPath;
  final String? currentTitle;

  @override
  ConsumerState<_KbTemplateSheet> createState() => _KbTemplateSheetState();
}

class _KbTemplateSheetState extends ConsumerState<_KbTemplateSheet> {
  KbTemplateSummary? _selected;
  final TextEditingController _nameController = TextEditingController();
  final Map<String, TextEditingController> _varControllers =
      <String, TextEditingController>{};
  bool _submitting = false;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() {
      if (mounted) {
        unawaited(ref.read(kbProvider.notifier).loadTemplates());
      }
    });
  }

  @override
  void dispose() {
    _nameController.dispose();
    for (final c in _varControllers.values) {
      c.dispose();
    }
    super.dispose();
  }

  void _selectTemplate(KbTemplateSummary tpl) {
    for (final c in _varControllers.values) {
      c.dispose();
    }
    _varControllers.clear();
    for (final v in tpl.variables) {
      if (v == 'date' || v == 'time' || v == 'title') {
        continue;
      }
      _varControllers[v] = TextEditingController();
    }
    if (!widget.insertMode && _nameController.text.trim().isEmpty) {
      _nameController.text = tpl.name;
    }
    setState(() => _selected = tpl);
  }

  Future<void> _apply() async {
    final tpl = _selected;
    if (tpl == null || _submitting) {
      return;
    }
    setState(() => _submitting = true);
    final notifier = ref.read(kbProvider.notifier);
    final vars = <String, String>{
      for (final entry in _varControllers.entries)
        if (entry.value.text.trim().isNotEmpty)
          entry.key: entry.value.text.trim(),
    };

    try {
      if (widget.insertMode) {
        final rendered = await notifier.renderTemplateSnippet(
          slug: tpl.slug,
          targetRelPath: widget.currentRelPath ?? '未命名.md',
          title: widget.currentTitle,
          variables: vars,
        );
        if (mounted) {
          Navigator.of(context).pop(rendered);
        }
      } else {
        final stem = _nameController.text.trim().isEmpty
            ? tpl.name
            : _nameController.text.trim();
        final prefix = (widget.folderPrefix ?? '').trim().replaceAll(
          RegExp(r'^/+|/+$'),
          '',
        );
        final relPath = prefix.isEmpty ? '$stem.md' : '$prefix/$stem.md';
        final tab = await notifier.applyTemplateCreateNote(
          slug: tpl.slug,
          targetRelPath: relPath,
          title: stem,
          variables: vars,
        );
        if (mounted) {
          Navigator.of(context).pop(tab);
        }
      }
    } finally {
      if (mounted) {
        setState(() => _submitting = false);
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final kbState = ref.watch(kbProvider);
    final templates = kbState.templates;

    return SafeArea(
      top: false,
      child: Padding(
        key: const ValueKey<String>('kb-template-picker-sheet'),
        padding: EdgeInsets.fromLTRB(
          20,
          14,
          20,
          MediaQuery.viewInsetsOf(context).bottom + 16,
        ),
        child: ConstrainedBox(
          constraints: BoxConstraints(
            maxHeight: MediaQuery.sizeOf(context).height * 0.72,
          ),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Row(
                children: <Widget>[
                  Text(
                    widget.insertMode ? '套用模板片段' : '从模板新建笔记',
                    style: TextStyle(
                      fontSize: 16,
                      fontWeight: FontWeight.w600,
                      color: colors.textPrimary,
                    ),
                  ),
                  const Spacer(),
                  IconButton(
                    onPressed: () => Navigator.of(context).pop(),
                    icon: Icon(
                      Icons.close_rounded,
                      size: 19,
                      color: colors.textMuted,
                    ),
                    visualDensity: VisualDensity.compact,
                  ),
                ],
              ),
              const PigcodeHairline(),
              if (templates.isEmpty)
                Padding(
                  padding: const EdgeInsets.symmetric(vertical: 28),
                  child: Text(
                    '当前知识库暂无模板（可在桌面端 `.pigcode-kb/templates/` 中添加）',
                    textAlign: TextAlign.center,
                    style: TextStyle(fontSize: 13, color: colors.textMuted),
                  ),
                )
              else if (_selected == null)
                Flexible(
                  child: ListView.separated(
                    shrinkWrap: true,
                    padding: const EdgeInsets.symmetric(vertical: 6),
                    itemCount: templates.length,
                    separatorBuilder: (_, _) => const PigcodeHairline(),
                    itemBuilder: (_, idx) {
                      final tpl = templates[idx];
                      return ListTile(
                        key: ValueKey<String>('kb-template-item-${tpl.slug}'),
                        contentPadding: EdgeInsets.zero,
                        leading: Icon(
                          Icons.description_outlined,
                          size: 18,
                          color: colors.textMuted,
                        ),
                        title: Text(
                          tpl.name,
                          style: TextStyle(
                            fontSize: 14.5,
                            color: colors.textPrimary,
                          ),
                        ),
                        subtitle: Text(
                          tpl.noteType != null
                              ? '${tpl.slug} · 类型 ${tpl.noteType}'
                              : tpl.slug,
                          style: TextStyle(
                            fontSize: 12,
                            color: colors.textMuted,
                          ),
                        ),
                        trailing: Icon(
                          Icons.chevron_right_rounded,
                          size: 18,
                          color: colors.textMuted,
                        ),
                        onTap: () => _selectTemplate(tpl),
                      );
                    },
                  ),
                )
              else ...<Widget>[
                const SizedBox(height: 10),
                Row(
                  children: <Widget>[
                    Text(
                      '已选模板：${_selected!.name}',
                      style: TextStyle(
                        fontSize: 13.5,
                        fontWeight: FontWeight.w500,
                        color: colors.textPrimary,
                      ),
                    ),
                    const Spacer(),
                    TextButton(
                      onPressed: () => setState(() => _selected = null),
                      child: const Text('更换'),
                    ),
                  ],
                ),
                if (!widget.insertMode) ...<Widget>[
                  const SizedBox(height: 6),
                  TextField(
                    key: const ValueKey<String>('kb-template-note-name-input'),
                    controller: _nameController,
                    autofocus: true,
                    decoration: const InputDecoration(
                      labelText: '笔记标题（文件名）',
                      isDense: true,
                    ),
                  ),
                ],
                for (final entry in _varControllers.entries) ...<Widget>[
                  const SizedBox(height: 8),
                  TextField(
                    key: ValueKey<String>('kb-template-var-${entry.key}'),
                    controller: entry.value,
                    decoration: InputDecoration(
                      labelText: '变量 {{${entry.key}}}',
                      isDense: true,
                    ),
                  ),
                ],
                const SizedBox(height: 16),
                FilledButton(
                  key: const ValueKey<String>('kb-template-apply-button'),
                  onPressed: _submitting ? null : () => unawaited(_apply()),
                  child: Text(
                    _submitting
                        ? '正在应用…'
                        : (widget.insertMode ? '插入模板内容' : '创建并打开'),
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
