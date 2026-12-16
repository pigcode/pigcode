import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

import '../../app/theme.dart';
import '../../state/kb.dart';
import 'kb_manual_page.dart';

/// Opens the one-click「沉淀到知识库」modal sheet (`kb.distill.preview` ->
/// `kb.distill.commit`), returning the committed [KbNoteDetail] if saved.
Future<KbNoteDetail?> showKbDistillSheet(
  BuildContext context, {
  required ThreadId threadId,
  RunId? runId,
  int? selectedSeq,
  Map<int, String> answers = const {},
  String? defaultTitle,
}) {
  return showModalBottomSheet<KbNoteDetail?>(
    context: context,
    isScrollControlled: true,
    useSafeArea: true,
    builder: (_) => KbDistillSheet(
      threadId: threadId,
      runId: runId,
      selectedSeq: selectedSeq,
      answers: answers,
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
    this.selectedSeq,
    this.answers = const {},
    this.defaultTitle,
  });

  final ThreadId threadId;
  final RunId? runId;
  final int? selectedSeq;
  final Map<int, String> answers;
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
  static const _plain = ':plain';
  int _kbSelectionSeq = 0;
  int _request = 0;
  late final HostId? _sourceHost;
  late int? _selectedSeq;
  bool _full = false;
  bool _confirmed = false;
  bool _keptBody = false;
  bool _keptPath = false;
  bool _valid = false;
  String _lastNote = '';

  bool get _needsReview =>
      _draft?.source.partial == true || _keptBody || _keptPath;
  bool get _hasPreedit => [
    _titleController,
    _bodyController,
    _relPathController,
    _instructionsController,
  ].any((c) => c.value.isComposingRangeValid && !c.value.composing.isCollapsed);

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
    _selectedSeq = widget.selectedSeq;
    _sourceHost = ref.read(kbProvider).hostId;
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
    if (!mounted) return;
    final notifier = ref.read(kbProvider.notifier);
    var kbState = ref.read(kbProvider);
    if (kbState.kbs.isEmpty && kbState.isOnline) {
      await notifier.refreshKbs();
      if (!mounted) return;
      kbState = ref.read(kbProvider);
    }
    if (!mounted) {
      return;
    }
    final initialKb =
        kbState.activeKbId ??
        (kbState.kbs.isNotEmpty ? kbState.kbs.first.id : null);
    if (initialKb != null && _selectedKbId == null) {
      await _selectTargetKb(initialKb);
    }
  }

  Future<void> _selectTargetKb(KbId kbId) async {
    if (_committing) return;
    final seq = ++_kbSelectionSeq;
    ++_request;
    final notifier = ref.read(kbProvider.notifier);
    setState(() {
      _selectedKbId = kbId;
      _selectedNoteType = null;
      _selectedTemplateSlug = null;
      _kbNoteTypes = const <KbNoteType>[];
      _kbTemplates = const <KbTemplateSummary>[];
      _valid = false;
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
    await _loadPreview();
  }

  /// Update suggestions independently. A user edit or composing range
  /// belongs to the user even if the response was requested earlier.
  bool _suggest(TextEditingController controller, String before, String next) {
    final value = controller.value;
    if (value.isComposingRangeValid && !value.composing.isCollapsed) {
      return false;
    }
    if (value.text != before) return value.text == next;
    if (value.text != next) controller.text = next;
    return true;
  }

  Future<void> _loadPreview() async {
    if (!mounted || _committing) return;
    final kbId = _selectedKbId;
    if (kbId == null) return;
    final request = ++_request;
    final note = _instructionsController.text.trim();
    setState(() {
      _loadingPreview = true;
      _localError = null;
      _valid = false;
      _confirmed = false;
    });
    final draft = await ref
        .read(kbProvider.notifier)
        .previewDistill(
          KbDistillPreviewParams(
            kbId: kbId,
            threadId: widget.threadId,
            runId: widget.runId,
            selectedSeq: _selectedSeq,
            title: _titleController.text.trim().isNotEmpty
                ? _titleController.text.trim()
                : widget.defaultTitle,
            noteType: _selectedNoteType,
            templateSlug: _selectedTemplateSlug == _plain
                ? null
                : _selectedTemplateSlug,
            plain: _selectedTemplateSlug == _plain,
            fullText: _full,
            instructions: note.isEmpty ? null : note,
          ),
        );
    if (!mounted || request != _request || kbId != _selectedKbId) return;
    final state = ref.read(kbProvider);
    setState(() {
      _loadingPreview = false;
      if (draft == null) {
        _localError = state.errorMessage ?? '无法生成摘录，请重试。';
        return;
      }
      if (_sourceHost != state.hostId ||
          draft.source.hostId != _sourceHost ||
          draft.kbId != kbId ||
          draft.source.threadId != widget.threadId ||
          (widget.runId != null && draft.source.runId != widget.runId)) {
        _localError = '来源或主机已变化，请返回原会话重新选择。';
        return;
      }
      if (draft.extraction == null &&
              (_selectedSeq != null ||
                  _selectedTemplateSlug != null ||
                  _full) ||
          (_selectedSeq != null && draft.source.selectedSeq != _selectedSeq)) {
        _localError = '当前主机无法核对所选回复或模板，请升级主机。';
        return;
      }
      final old = _draft;
      final pathOk = _suggest(
        _relPathController,
        old?.suggestedRelPath ?? '',
        draft.suggestedRelPath,
      );
      _keptPath =
          !pathOk &&
          (_keptPath ||
              old?.kbId != kbId ||
              old?.suggestedRelPath != draft.suggestedRelPath);
      _suggest(_titleController, old?.title ?? '', draft.title);
      final bodyOk = _suggest(_bodyController, old?.body ?? '', draft.body);
      _keptBody =
          !bodyOk &&
          (_keptBody || old?.body != draft.body || old?.source != draft.source);
      _lastNote = note;
      _draft = draft;
      _valid = true;
    });
  }

  Future<void> _reviewBody() async {
    final draft = _draft;
    if (draft == null || _hasPreedit) return;
    final replace = await showDialog<bool>(
      context: context,
      builder: (dialog) => AlertDialog(
        title: const Text('主机返回的摘录'),
        content: SingleChildScrollView(child: SelectableText(draft.body)),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(dialog, false),
            child: const Text('保留我的编辑'),
          ),
          TextButton(
            onPressed: () => Navigator.pop(dialog, true),
            child: const Text('替换正文'),
          ),
        ],
      ),
    );
    if (mounted && _draft == draft && replace == true && !_hasPreedit) {
      setState(() {
        _bodyController.text = draft.body;
        _keptBody = false;
        _confirmed = false;
      });
    }
  }

  Future<void> _updateManual() async {
    final draft = _draft;
    if (draft == null || !_valid || _loadingPreview || _committing) return;
    if (_hasPreedit) {
      setState(() => _localError = '请先完成输入法选词。');
      return;
    }
    final state = ref.read(kbProvider);
    if (!state.canMention(draft.kbId, _sourceHost, draft.source.projectId) ||
        _selectedKbId != draft.kbId ||
        draft.source.hostId != _sourceHost) {
      setState(() => _localError = '请选择此会话所属项目可用的知识库。');
      return;
    }
    FocusScope.of(context).unfocus();
    final changed = await Navigator.of(context).push<bool>(
      MaterialPageRoute(
        builder: (_) => KbManualPage(
          library: state.kbs.firstWhere((k) => k.id == draft.kbId),
          source: draft.source,
          editedBody: _bodyController.text == draft.body
              ? null
              : _bodyController.text,
        ),
      ),
    );
    if (mounted && changed == true) Navigator.of(context).pop();
  }

  Future<void> _commit() async {
    final kbId = _selectedKbId;
    final draft = _draft;
    if (kbId == null ||
        draft == null ||
        !_valid ||
        _loadingPreview ||
        _committing ||
        draft.kbId != kbId ||
        ref.read(kbProvider).hostId != _sourceHost) {
      return;
    }
    if (_hasPreedit) {
      setState(() => _localError = '请先完成输入法选词。');
      return;
    }
    final updatePath =
        _titleController.text.trim().isNotEmpty &&
        _titleController.text.trim() != draft.title &&
        _relPathController.text == draft.suggestedRelPath;
    if (updatePath || _instructionsController.text.trim() != _lastNote) {
      await _loadPreview();
      if (mounted && _valid) {
        setState(
          () => _localError = updatePath
              ? '已按新标题更新建议路径，请核对后保存。'
              : '备注已更新，请核对摘录后保存。',
        );
      }
      return;
    }
    if (_needsReview && !_confirmed) return;
    if (_bodyController.text.trim().isEmpty) {
      setState(() => _localError = '请先填写摘录内容。');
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
            confirmPartial: _confirmed,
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
        _localError = ref.read(kbProvider).errorMessage ?? '保存到知识库失败，请检查路径后重试。';
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final colors = PigcodeColors.of(context);
    final kbState = ref.watch(kbProvider);
    // On a cold launch the initial online state can precede the first
    // connected library list. Never replace a selection made in the meantime.
    ref.listen(kbProvider.select((s) => s.activeKbId), (_, id) {
      if (id != null && _selectedKbId == null) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted &&
              _selectedKbId == null &&
              ref.read(kbProvider).hostId == _sourceHost) {
            unawaited(_selectTargetKb(id));
          }
        });
      }
    });
    final attached =
        kbState.hostId == _sourceHost &&
        kbState.kbs.any((k) => k.id == _selectedKbId);
    final draft = _draft;
    final info = draft?.extraction;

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
                      onPressed: _loadingPreview || _committing || !attached
                          ? null
                          : () => unawaited(_loadPreview()),
                      child: const Text('刷新预览'),
                    ),
                  IconButton(
                    onPressed: _committing
                        ? null
                        : () => Navigator.of(context).pop(),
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
                    if (kbState.hostId != _sourceHost)
                      const Text('主机已切换，不能将摘录写入另一台主机。')
                    else if (kbState.kbs.isEmpty)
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
                        initialValue: attached ? _selectedKbId : null,
                        isExpanded: true,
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
                        onChanged: _committing
                            ? null
                            : (next) {
                                if (next != null && next != _selectedKbId) {
                                  unawaited(_selectTargetKb(next));
                                }
                              },
                      ),
                      if (widget.answers.length > 1) ...[
                        const SizedBox(height: 10),
                        DropdownButtonFormField<int>(
                          key: const ValueKey('kb-distill-answer'),
                          initialValue: _selectedSeq,
                          isExpanded: true,
                          decoration: const InputDecoration(
                            labelText: '所选回答',
                            isDense: true,
                          ),
                          items: [
                            for (final answer in widget.answers.entries)
                              DropdownMenuItem(
                                value: answer.key,
                                child: Text(
                                  '#${answer.key} · ${answer.value.trim().replaceAll('\n', ' ')}',
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                ),
                              ),
                          ],
                          onChanged: _committing
                              ? null
                              : (seq) {
                                  setState(() => _selectedSeq = seq);
                                  unawaited(_loadPreview());
                                },
                        ),
                      ],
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
                            isExpanded: true,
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
                            onChanged: _committing
                                ? null
                                : (next) {
                                    setState(() => _selectedNoteType = next);
                                    unawaited(_loadPreview());
                                  },
                          ),
                        ),
                      ],
                      if (_kbTemplates.isNotEmpty ||
                          _selectedNoteType != null) ...<Widget>[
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
                            isExpanded: true,
                            decoration: const InputDecoration(
                              labelText: '套用模板（可选）',
                              isDense: true,
                            ),
                            items: <DropdownMenuItem<String?>>[
                              const DropdownMenuItem<String?>(
                                value: null,
                                child: Text('使用类型默认模板'),
                              ),
                              const DropdownMenuItem<String?>(
                                value: _plain,
                                child: Text('普通摘录（不套模板）'),
                              ),
                              for (final tpl in _kbTemplates)
                                DropdownMenuItem<String?>(
                                  value: tpl.slug,
                                  child: Text(tpl.name),
                                ),
                            ],
                            onChanged: _committing
                                ? null
                                : (next) {
                                    setState(
                                      () => _selectedTemplateSlug = next,
                                    );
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
                        readOnly: _committing,
                        decoration: const InputDecoration(
                          labelText: '摘录备注（可选）',
                          hintText: '备注将出现在摘录开头',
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
                        ),
                      if (draft != null) ...<Widget>[
                        Container(
                          key: const ValueKey<String>(
                            'kb-distill-source-badge',
                          ),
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
                                  '${draft.source.finalSeq == null ? '会话摘录' : '最后回复 #${draft.source.finalSeq}'} · ${draft.source.threadId ?? widget.threadId}',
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
                        if (_valid &&
                            info != null &&
                            draft.source.partial == true)
                          Wrap(
                            crossAxisAlignment: WrapCrossAlignment.center,
                            children: [
                              Text(
                                '省略 ${info.omittedItems} 项，截短 ${info.truncatedItems} 项',
                              ),
                              TextButton(
                                key: const ValueKey('kb-distill-full'),
                                onPressed: _committing
                                    ? null
                                    : () {
                                        _full = true;
                                        unawaited(_loadPreview());
                                      },
                                child: const Text('展开完整内容'),
                              ),
                            ],
                          ),
                        if (_valid && _keptBody)
                          TextButton(
                            key: const ValueKey('kb-distill-review'),
                            onPressed: _committing ? null : _reviewBody,
                            child: const Text('已保留手工修改，查看新预览'),
                          ),
                        if (_valid && _keptPath)
                          const Text('已保留手动路径，请核对目标知识库与相对路径。'),
                        if (_valid && _needsReview)
                          CheckboxListTile(
                            key: const ValueKey('kb-distill-confirm'),
                            dense: true,
                            contentPadding: EdgeInsets.zero,
                            controlAffinity: ListTileControlAffinity.leading,
                            title: const Text('已核对来源与路径，仅保存当前内容'),
                            value: _confirmed,
                            onChanged: _committing
                                ? null
                                : (v) =>
                                      setState(() => _confirmed = v ?? false),
                          ),
                        if (_valid && draft.diagnostics.isNotEmpty)
                          Text(
                            '请检查属性　${draft.diagnostics.map((d) => d.fieldKey).join('、')}',
                          ),
                        const SizedBox(height: 10),
                        TextField(
                          key: const ValueKey<String>('kb-distill-title-input'),
                          controller: _titleController,
                          readOnly: _committing,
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
                          readOnly: _committing,
                          decoration: const InputDecoration(
                            labelText: '保存路径',
                            isDense: true,
                          ),
                        ),
                        const SizedBox(height: 10),
                        TextField(
                          key: const ValueKey<String>('kb-distill-body-input'),
                          controller: _bodyController,
                          readOnly: _committing,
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
                child: Row(
                  children: [
                    if (draft?.extraction != null &&
                        draft?.source.partial != null) ...[
                      Expanded(
                        child: OutlinedButton(
                          key: const ValueKey('kb-distill-update'),
                          onPressed:
                              attached &&
                                  _valid &&
                                  !_loadingPreview &&
                                  !_committing
                              ? _updateManual
                              : null,
                          child: const Text('更新手册'),
                        ),
                      ),
                      const SizedBox(width: 10),
                    ],
                    Expanded(
                      child: FilledButton(
                        key: const ValueKey<String>('kb-distill-commit-button'),
                        onPressed:
                            (attached &&
                                _valid &&
                                (!_needsReview || _confirmed) &&
                                !_loadingPreview &&
                                !_committing)
                            ? () => unawaited(_commit())
                            : null,
                        child: Text(_committing ? '正在写入…' : '新建笔记'),
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}
