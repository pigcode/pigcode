import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import '../../app/theme.dart';
import '../../state/kb.dart';

/// Opens the one-click「沉淀到知识库」modal sheet (`kb.distill.preview` ->
/// `kb.distill.commit`), returning the committed [KbNoteDetail] if saved.
Future<KbNoteDetail?> showKbDistillSheet(
  BuildContext context, {
  required ThreadId threadId,
  RunId? runId,
  String? defaultTitle,
}) {
  return showModalBottomSheet<KbNoteDetail?>(
    context: context,
    isScrollControlled: true,
    useSafeArea: true,
    builder: (_) => KbDistillSheet(
      threadId: threadId,
      runId: runId,
      defaultTitle: defaultTitle,
    ),
  );
}

/// Hairline modal sheet assembling a structured Knowledge Base note preview
/// from a Thread or Run (`kb.distill.preview`) with automatic `source`
/// provenance and committing it via `kb.distill.commit`.
class KbDistillSheet extends ConsumerStatefulWidget {
  const KbDistillSheet({
    super.key,
    required this.threadId,
    this.runId,
    this.defaultTitle,
  });

  final ThreadId threadId;
  final RunId? runId;
  final String? defaultTitle;

  @override
  ConsumerState<KbDistillSheet> createState() => _KbDistillSheetState();
}

class _KbDistillSheetState extends ConsumerState<KbDistillSheet> {
  KbId? _selectedKbId;
  String? _selectedNoteType;
  String? _selectedTemplateSlug;
  List<KbNoteType> _kbNoteTypes = const <KbNoteType>[];
  List<KbTemplateSummary> _kbTemplates = const <KbTemplateSummary>[];
  int _kbSelectionSeq = 0;
  KbDistillDraft? _draft;
  bool _loadingPreview = false;
  bool _committing = false;
  String? _localError;

  final TextEditingController _relPathController = TextEditingController();
  final TextEditingController _titleController = TextEditingController();
  final TextEditingController _bodyController = TextEditingController();
  final TextEditingController _instructionsController = TextEditingController();

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(_bootstrap);
  }

  @override
  void dispose() {
    _relPathController.dispose();
    _titleController.dispose();
    _bodyController.dispose();
    _instructionsController.dispose();
    super.dispose();
  }

  Future<void> _bootstrap() async {
    final notifier = ref.read(kbProvider.notifier);
    var kbState = ref.read(kbProvider);
    if (kbState.kbs.isEmpty && kbState.isOnline) {
      await notifier.refreshKbs();
      kbState = ref.read(kbProvider);
    }
    if (!mounted) {
      return;
    }
    final initialKb =
        kbState.activeKbId ??
        (kbState.kbs.isNotEmpty ? kbState.kbs.first.id : null);
    if (initialKb != null) {
      await _selectTargetKb(initialKb);
    }
  }

  Future<void> _selectTargetKb(KbId kbId) async {
    final seq = ++_kbSelectionSeq;
    final notifier = ref.read(kbProvider.notifier);
    setState(() {
      _selectedKbId = kbId;
      _selectedNoteType = null;
      _selectedTemplateSlug = null;
      _kbNoteTypes = const <KbNoteType>[];
      _kbTemplates = const <KbTemplateSummary>[];
      _draft = null;
      _loadingPreview = true;
      _localError = null;
    });
    final results = await Future.wait<Object>(<Future<Object>>[
      notifier.fetchTypesForKb(kbId),
      notifier.fetchTemplatesForKb(kbId),
    ]);
    if (!mounted || seq != _kbSelectionSeq) {
      return;
    }
    setState(() {
      _kbNoteTypes = results[0] as List<KbNoteType>;
      _kbTemplates = results[1] as List<KbTemplateSummary>;
    });
    await _loadPreview(expectedSeq: seq);
  }

  Future<void> _loadPreview({int? expectedSeq}) async {
    final kbId = _selectedKbId;
    if (kbId == null) {
      return;
    }
    final seq = expectedSeq ?? _kbSelectionSeq;
    setState(() {
      _loadingPreview = true;
      _localError = null;
    });
    final draft = await ref
        .read(kbProvider.notifier)
        .previewDistill(
          KbDistillPreviewParams(
            kbId: kbId,
            threadId: widget.threadId,
            runId: widget.runId,
            title: _titleController.text.trim().isNotEmpty
                ? _titleController.text.trim()
                : widget.defaultTitle,
            noteType: _selectedNoteType,
            templateSlug: _selectedTemplateSlug,
            instructions: _instructionsController.text.trim().isNotEmpty
                ? _instructionsController.text.trim()
                : null,
          ),
        );
    if (!mounted || seq != _kbSelectionSeq) {
      return;
    }
    if (draft == null) {
      setState(() {
        _loadingPreview = false;
        _localError =
            ref.read(kbProvider).errorMessage ?? '生成沉淀草稿失败，请重试。';
      });
      return;
    }
    setState(() {
      _draft = draft;
      _loadingPreview = false;
      _relPathController.text = draft.suggestedRelPath;
      _titleController.text = draft.title;
      _bodyController.text = draft.body;
    });
  }

  Future<void> _commit() async {
    final kbId = _selectedKbId;
    final draft = _draft;
    if (kbId == null || draft == null || _committing) {
      return;
    }
    var relPath = _relPathController.text.trim();
    if (relPath.isEmpty) {
      relPath = draft.suggestedRelPath;
    }
    if (!relPath.toLowerCase().endsWith('.md')) {
      relPath = '$relPath.md';
    }
    final title = _titleController.text.trim().isEmpty
        ? kbFilenameStem(relPath)
        : _titleController.text.trim();

    setState(() {
      _committing = true;
      _localError = null;
    });
    final committed = await ref
        .read(kbProvider.notifier)
        .commitDistill(
          KbDistillCommitParams(
            kbId: kbId,
            relPath: relPath,
            title: title,
            body: _bodyController.text,
            noteType: _selectedNoteType ?? draft.noteType,
            properties: draft.properties,
            tags: draft.tags,
            source: draft.source,
          ),
        );
    if (!mounted) {
      return;
    }
    if (committed != null) {
      Navigator.of(context).pop(committed);
    } else {
      setState(() {
        _committing = false;
        _localError =
            ref.read(kbProvider).errorMessage ?? '保存到知识库失败，请检查路径后重试。';
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final kbState = ref.watch(kbProvider);

    return Padding(
      key: const ValueKey<String>('kb-distill-sheet'),
      padding: EdgeInsets.only(bottom: MediaQuery.viewInsetsOf(context).bottom),
      child: ConstrainedBox(
        constraints: BoxConstraints(
          maxHeight: MediaQuery.sizeOf(context).height * 0.86,
        ),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Padding(
              padding: const EdgeInsets.fromLTRB(20, 14, 12, 10),
              child: Row(
                children: <Widget>[
                  Expanded(
                    child: Text(
                      '沉淀到知识库',
                      style: TextStyle(
                        fontSize: 16,
                        fontWeight: FontWeight.w600,
                        color: colors.textPrimary,
                      ),
                    ),
                  ),
                  if (_selectedKbId != null)
                    TextButton(
                      key: const ValueKey<String>('kb-distill-refresh-preview'),
                      onPressed: _loadingPreview
                          ? null
                          : () => unawaited(_loadPreview()),
                      child: const Text('重新生成'),
                    ),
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
            ),
            const PigcodeHairline(),
            Flexible(
              child: SingleChildScrollView(
                padding: const EdgeInsets.fromLTRB(20, 12, 20, 16),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    if (kbState.kbs.isEmpty)
                      Padding(
                        padding: const EdgeInsets.symmetric(vertical: 24),
                        child: Text(
                          '当前主机暂无可用知识库',
                          textAlign: TextAlign.center,
                          style: TextStyle(
                            fontSize: 13.5,
                            color: colors.textMuted,
                          ),
                        ),
                      )
                    else ...<Widget>[
                      DropdownButtonFormField<KbId>(
                        key: const ValueKey<String>('kb-distill-kb-dropdown'),
                        initialValue: _selectedKbId,
                        decoration: const InputDecoration(
                          labelText: '目标知识库',
                          isDense: true,
                        ),
                        items: <DropdownMenuItem<KbId>>[
                          for (final kb in kbState.kbs)
                            DropdownMenuItem<KbId>(
                              value: kb.id,
                              child: Text(kb.name),
                            ),
                        ],
                        onChanged: (next) {
                          if (next != null && next != _selectedKbId) {
                            unawaited(_selectTargetKb(next));
                          }
                        },
                      ),
                      if (_kbNoteTypes.isNotEmpty) ...<Widget>[
                        const SizedBox(height: 10),
                        KeyedSubtree(
                          key: ValueKey<String>(
                            'kb-distill-type-scope-${_selectedKbId ?? ''}',
                          ),
                          child: DropdownButtonFormField<String?>(
                            key: const ValueKey<String>(
                              'kb-distill-type-dropdown',
                            ),
                            initialValue: _selectedNoteType,
                            decoration: const InputDecoration(
                              labelText: '笔记类型（可选）',
                              isDense: true,
                            ),
                            items: <DropdownMenuItem<String?>>[
                              const DropdownMenuItem<String?>(
                                value: null,
                                child: Text('普通笔记'),
                              ),
                              for (final t in _kbNoteTypes)
                                DropdownMenuItem<String?>(
                                  value: t.slug,
                                  child: Text(t.name),
                                ),
                            ],
                            onChanged: (next) {
                              setState(() => _selectedNoteType = next);
                              unawaited(_loadPreview());
                            },
                          ),
                        ),
                      ],
                      if (_kbTemplates.isNotEmpty) ...<Widget>[
                        const SizedBox(height: 10),
                        KeyedSubtree(
                          key: ValueKey<String>(
                            'kb-distill-template-scope-${_selectedKbId ?? ''}',
                          ),
                          child: DropdownButtonFormField<String?>(
                            key: const ValueKey<String>(
                              'kb-distill-template-dropdown',
                            ),
                            initialValue: _selectedTemplateSlug,
                            decoration: const InputDecoration(
                              labelText: '套用模板（可选）',
                              isDense: true,
                            ),
                            items: <DropdownMenuItem<String?>>[
                              const DropdownMenuItem<String?>(
                                value: null,
                                child: Text('默认结构'),
                              ),
                              for (final tpl in _kbTemplates)
                                DropdownMenuItem<String?>(
                                  value: tpl.slug,
                                  child: Text(tpl.name),
                                ),
                            ],
                            onChanged: (next) {
                              setState(() => _selectedTemplateSlug = next);
                              unawaited(_loadPreview());
                            },
                          ),
                        ),
                      ],
                      const SizedBox(height: 10),
                      TextField(
                        key: const ValueKey<String>(
                          'kb-distill-instructions-input',
                        ),
                        controller: _instructionsController,
                        decoration: const InputDecoration(
                          labelText: '提炼重点（可选）',
                          hintText: '例如：提炼核心决策与待办事项',
                          isDense: true,
                        ),
                        onSubmitted: (_) => unawaited(_loadPreview()),
                      ),
                      const SizedBox(height: 12),
                      if (_localError != null)
                        Padding(
                          padding: const EdgeInsets.only(bottom: 10),
                          child: Text(
                            _localError!,
                            style: TextStyle(
                              fontSize: 12.5,
                              color: colors.danger,
                            ),
                          ),
                        ),
                      if (_loadingPreview)
                        const Padding(
                          padding: EdgeInsets.symmetric(vertical: 28),
                          child: Center(
                            child: CircularProgressIndicator(strokeWidth: 2),
                          ),
                        )
                      else if (_draft != null) ...<Widget>[
                        Container(
                          key: const ValueKey<String>('kb-distill-source-badge'),
                          padding: const EdgeInsets.symmetric(
                            horizontal: 10,
                            vertical: 7,
                          ),
                          decoration: BoxDecoration(
                            color: colors.field,
                            borderRadius: BorderRadius.circular(8),
                            border: Border.all(
                              color: colors.hairline,
                              width: 0.5,
                            ),
                          ),
                          child: Row(
                            children: <Widget>[
                              Icon(
                                Icons.link_rounded,
                                size: 15,
                                color: colors.textMuted,
                              ),
                              const SizedBox(width: 6),
                              Expanded(
                                child: Text(
                                  '自动附带溯源 · 会话 ${_draft!.source.threadId ?? widget.threadId}'
                                  '${_draft!.source.runId != null ? ' · 运行 ${_draft!.source.runId}' : ''}',
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: TextStyle(
                                    fontSize: 12,
                                    color: colors.textSecondary,
                                  ),
                                ),
                              ),
                            ],
                          ),
                        ),
                        const SizedBox(height: 10),
                        TextField(
                          key: const ValueKey<String>('kb-distill-title-input'),
                          controller: _titleController,
                          decoration: const InputDecoration(
                            labelText: '笔记标题',
                            isDense: true,
                          ),
                        ),
                        const SizedBox(height: 10),
                        TextField(
                          key: const ValueKey<String>(
                            'kb-distill-relpath-input',
                          ),
                          controller: _relPathController,
                          decoration: const InputDecoration(
                            labelText: '保存路径',
                            isDense: true,
                          ),
                        ),
                        const SizedBox(height: 10),
                        TextField(
                          key: const ValueKey<String>('kb-distill-body-input'),
                          controller: _bodyController,
                          minLines: 6,
                          maxLines: 14,
                          style: TextStyle(
                            fontSize: 13.5,
                            height: 1.5,
                            color: colors.textPrimary,
                          ),
                          decoration: const InputDecoration(
                            labelText: '沉淀内容预览',
                            alignLabelWithHint: true,
                          ),
                        ),
                      ],
                    ],
                  ],
                ),
              ),
            ),
            const PigcodeHairline(),
            SafeArea(
              top: false,
              child: Padding(
                padding: const EdgeInsets.fromLTRB(20, 10, 20, 12),
                child: FilledButton(
                  key: const ValueKey<String>('kb-distill-commit-button'),
                  onPressed: (_draft != null && !_loadingPreview && !_committing)
                      ? () => unawaited(_commit())
                      : null,
                  child: Text(_committing ? '正在写入知识库…' : '保存到知识库'),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}
