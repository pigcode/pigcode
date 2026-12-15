part of 'kb_note_find.dart';

/// All positions are relative to this editor's current Markdown, including
/// unsaved edits. Nothing is sent to the host until the normal save path runs.
extension KbNoteActions on KbNoteFind {
  int? sourceLine(int at) {
    final doc = _doc;
    if (doc == null || at < 0 || at >= hits.length) return null;
    final hit = hits[at];
    if (hit.index >= doc.blockCount) return null;
    return doc.lineOf(
      DocPos(blockId: doc.blockAt(hit.index).id, utf16Offset: hit.range.start),
    );
  }

  void showLine(DocumentBuffer doc, int firstVisible) {
    if (composing) return;
    if (!jumping) resumeFind = visible;
    jumping = visible = true;
    _doc = doc;
    clearFeedback();
    _debounce?.cancel();
    final row =
        sourceLine(index) ??
        doc.lineOf(
          DocPos(
            blockId: doc.blockAt(firstVisible.clamp(0, doc.blockCount - 1)).id,
            utf16Offset: 0,
          ),
        ) ??
        doc.firstBodyLine;
    final number = row.clamp(0, doc.lineCount).toString();
    line.value = TextEditingValue(
      text: number,
      selection: TextSelection(baseOffset: 0, extentOffset: number.length),
    );
    onChange(false);
    lineFocus.requestFocus();
  }

  DocPos? get destination {
    final number = int.tryParse(line.text.trim());
    return number == null ? null : _doc?.startOfLine(number);
  }

  String get linePreview {
    final doc = _doc;
    if (doc == null) return '';
    final pos = destination;
    if (pos == null) {
      if (doc.lineCount < doc.firstBodyLine) return '笔记只有属性，还没有可跳转的正文';
      final n = int.tryParse(line.text.trim());
      if (n != null && n >= 1 && n < doc.firstBodyLine) {
        return '这一行是笔记属性，请在属性面板查看';
      }
      return '请输入 ${doc.firstBodyLine} 至 ${doc.lineCount} 之间的行号';
    }
    final text = doc.blockById(pos.blockId)!.source;
    final end = text.indexOf('\n', pos.utf16Offset);
    final preview = text
        .substring(pos.utf16Offset, end < 0 ? null : end)
        .trim();
    return preview.isEmpty ? '空行' : preview;
  }

  bool dismissPanel() {
    if (jumping && resumeFind) {
      jumping = false;
      lineFocus.unfocus();
      if (_needle != input.text || _doc?.editRevision != _revision) {
        _scan(reset: _needle != input.text);
      } else {
        onChange(false);
      }
      return true;
    }
    if (confirmation != null) {
      cancelConfirmation();
      return true;
    }
    return false;
  }

  void toggleReplace() {
    if (composing || jumping) return;
    replacing = !replacing;
    clearFeedback();
    listOpen = false;
    onChange(false);
    (replacing ? replacementFocus : focus).requestFocus();
  }

  void clearFeedback() {
    confirmation = null;
    lastEdit = null;
    status = '';
  }

  void _replacementChanged() {
    if (!visible || !replacing) return;
    if (confirmation != null || status.isNotEmpty) {
      clearFeedback();
      onChange(false);
    }
  }

  void cancelConfirmation() {
    confirmation = null;
    onChange(false);
  }

  bool _canEdit(KbEditorController editor) {
    if (!visible ||
        jumping ||
        !replacing ||
        composing ||
        editor.isComposing ||
        editor.mode == ViewMode.reading ||
        !identical(editor.document, _doc)) {
      return false;
    }
    if (_revision != editor.document.editRevision || _needle != input.text) {
      _scan(reset: true);
      return false;
    }
    return true;
  }

  void preview(KbEditorController editor) {
    if (!_canEdit(editor) || hits.isEmpty) return;
    final doc = editor.document;
    var count = 0;
    int? first, last;
    var heading = false;
    for (final (i, hit) in hits.indexed) {
      final block = doc.blockAt(hit.index);
      if (hit.range.textInside(block.source) == replacement.text) continue;
      first ??= i;
      last = i;
      heading |= block.kind == BlockKind.heading;
      count++;
    }
    if (count == 0) {
      clearFeedback();
      status = '内容相同，未修改';
    } else {
      final a = sourceLine(first!), b = sourceLine(last!);
      final lines = a == b ? '第 $a 行' : '第 $a–$b 行内';
      confirmation = (
        impact: heading ? '$lines · 修改标题可能使章节链接失效' : lines,
        revision: doc.editRevision,
        count: count,
        to: replacement.text,
      );
      listOpen = false;
      focus.unfocus();
      replacementFocus.unfocus();
    }
    onChange(false);
  }

  String get question {
    final edit = confirmation;
    if (edit == null) return '';
    final scope = onlyHeadings ? '标题中' : '本篇中';
    final group = '$scope ${edit.count} 处「$_needle」';
    return edit.to.isEmpty ? '删除$group？' : '将$group替换为「${edit.to}」？';
  }

  void apply(KbEditorController editor, {required bool all}) {
    if (!_canEdit(editor) || hits.isEmpty) return;
    final doc = editor.document;
    final to = replacement.text;
    final plan = confirmation;
    if (all &&
        (plan == null || plan.revision != doc.editRevision || plan.to != to)) {
      return;
    }
    final ordinal = index;
    final selected = all ? hits : [hits[index]];
    final first = selected.first;
    final last = selected.last;
    if (!all && first.range.textInside(doc.blockAt(first.index).source) == to) {
      clearFeedback();
      status = '内容相同，已跳过';
      move(1);
      return;
    }

    // A single cross-block edit avoids reparsing the entire note once per hit
    // and leaves the previous selection intact in the undo history.
    final buffer = StringBuffer();
    var row = first.index;
    var offset = first.range.start;
    for (final hit in selected) {
      while (row < hit.index) {
        buffer.writeln(doc.blockAt(row).source.substring(offset));
        row++;
        offset = 0;
      }
      buffer
        ..write(doc.blockAt(row).source.substring(offset, hit.range.start))
        ..write(to);
      offset = hit.range.end;
    }
    final affected = DocSelection(
      anchor: DocPos(
        blockId: doc.blockAt(first.index).id,
        utf16Offset: first.range.start,
      ),
      focus: DocPos(
        blockId: doc.blockAt(last.index).id,
        utf16Offset: last.range.end,
      ),
    );
    final old = doc.editRevision;
    editor.replaceSelection(buffer.toString(), range: affected);
    if (old == doc.editRevision) return;
    final cursor = doc.selection.focus;
    final at = doc.indexOfBlock(cursor.blockId);
    _scan(reset: false);
    final next = all
        ? -1
        : hits.indexWhere(
            (h) =>
                h.index > at ||
                (h.index == at && h.range.start >= cursor.utf16Offset),
          );
    index = next < 0 ? 0 : next;
    status = '已替换 ${all ? plan!.count : 1} 处';
    lastEdit = (revision: doc.editRevision, index: ordinal);
    onChange(true);
  }

  void undoReplace(KbEditorController editor) {
    final edit = lastEdit;
    if (edit == null ||
        !_canEdit(editor) ||
        edit.revision != editor.document.editRevision ||
        !editor.undo()) {
      return;
    }
    _scan(reset: false);
    index = hits.isEmpty ? 0 : edit.index.clamp(0, hits.length - 1);
    onChange(true);
  }
}

/// Keep navigation and replacement in the note toolbar. Closing the soft
/// keyboard leaves the underlying result visible and scrollable.
class _LineBar extends StatelessWidget {
  const _LineBar(this.find, this.cancel, this.go);
  final KbNoteFind find;
  final VoidCallback cancel, go;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return ValueListenableBuilder(
      valueListenable: find.line,
      builder: (context, value, _) {
        final valid = find.destination != null && !find.composing;
        final doc = find._doc!;
        return Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(12, 6, 4, 3),
              child: Row(
                children: [
                  Expanded(
                    child: TextField(
                      controller: find.line,
                      focusNode: find.lineFocus,
                      key: const ValueKey('kb-note-line-input'),
                      autocorrect: false,
                      enableSuggestions: false,
                      keyboardType: TextInputType.number,
                      textInputAction: TextInputAction.go,
                      onSubmitted: (_) {
                        if (valid) go();
                      },
                      decoration: _field(
                        c,
                        '输入行号',
                        suffix: '共 ${doc.lineCount} 行',
                      ),
                      style: TextStyle(color: c.textPrimary, fontSize: 15),
                    ),
                  ),
                  _InlineAction('line-jump', '跳转', valid ? go : null),
                  IconButton(
                    key: const ValueKey('kb-note-line-cancel'),
                    tooltip: '取消跳转',
                    onPressed: cancel,
                    icon: const Icon(Icons.close_rounded, size: 19),
                  ),
                ],
              ),
            ),
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 0, 16, 9),
              child: Row(
                children: [
                  Text(
                    valid ? '预览' : '提示',
                    style: TextStyle(fontSize: 12, color: c.textMuted),
                  ),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Text(
                      find.linePreview,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 13,
                        color: valid || value.text.isEmpty
                            ? c.textSecondary
                            : c.danger,
                      ),
                    ),
                  ),
                ],
              ),
            ),
            const PigcodeHairline(),
          ],
        );
      },
    );
  }
}

InputDecoration _field(PigcodeColors c, String hint, {String? suffix}) =>
    InputDecoration(
      hintText: hint,
      filled: true,
      fillColor: c.field,
      suffixText: suffix,
      suffixStyle: TextStyle(color: c.textSecondary, fontSize: 12),
      isDense: true,
      contentPadding: const EdgeInsets.symmetric(vertical: 10, horizontal: 10),
      border: OutlineInputBorder(
        borderSide: BorderSide.none,
        borderRadius: BorderRadius.circular(10),
      ),
    );

class _InlineAction extends StatelessWidget {
  const _InlineAction(
    this.id,
    this.title,
    this.onPressed, {
    this.primary = false,
  });
  final String id, title;
  final VoidCallback? onPressed;
  final bool primary;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    return TextButton(
      key: ValueKey('kb-note-$id'),
      onPressed: onPressed,
      style: TextButton.styleFrom(
        minimumSize: const Size(42, 38),
        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
        padding: const EdgeInsets.symmetric(horizontal: 9),
        foregroundColor: c.textPrimary,
        backgroundColor: primary ? c.selected : null,
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
      ),
      child: Text(
        title,
        style: const TextStyle(fontSize: 13, fontWeight: FontWeight.w500),
      ),
    );
  }
}

class _ReplaceBar extends StatelessWidget {
  const _ReplaceBar(this.find, this.editor);
  final KbNoteFind find;
  final KbEditorController editor;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    final ready = find.hits.isNotEmpty && !find.composing;
    final edit = find.confirmation;
    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 0, 4, 6),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          if (edit != null) ...[
            Align(
              alignment: AlignmentDirectional.centerStart,
              child: Padding(
                padding: const EdgeInsets.only(top: 4, right: 10),
                child: Text(
                  find.question,
                  maxLines: 3,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(color: c.textPrimary, fontSize: 14),
                ),
              ),
            ),
            Align(
              alignment: AlignmentDirectional.centerStart,
              child: Padding(
                padding: const EdgeInsets.only(top: 3, right: 10, bottom: 2),
                child: Text(
                  edit.impact,
                  style: TextStyle(fontSize: 12, color: c.textSecondary),
                ),
              ),
            ),
            Row(
              mainAxisAlignment: MainAxisAlignment.end,
              children: [
                _InlineAction('replace-cancel', '取消', find.cancelConfirmation),
                _InlineAction(
                  'replace-confirm',
                  edit.to.isEmpty ? '确认删除' : '确认替换',
                  () => find.apply(editor, all: true),
                  primary: true,
                ),
              ],
            ),
          ] else ...[
            Row(
              children: [
                Expanded(
                  child: TextField(
                    controller: find.replacement,
                    focusNode: find.replacementFocus,
                    key: const ValueKey('kb-note-replace-input'),
                    textInputAction: TextInputAction.done,
                    autocorrect: false,
                    enableSuggestions: false,
                    decoration: _field(c, '替换为，留空则删除'),
                    style: TextStyle(fontSize: 14, color: c.textPrimary),
                  ),
                ),
                ValueListenableBuilder(
                  valueListenable: find.replacement,
                  builder: (context, value, _) {
                    final canApply = ready && value.composing.isCollapsed;
                    return Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        _InlineAction(
                          'replace-one',
                          value.text.isEmpty ? '删除当前' : '替换当前',
                          canApply
                              ? () => find.apply(editor, all: false)
                              : null,
                        ),
                        _InlineAction(
                          'replace-all',
                          value.text.isEmpty ? '全部删除' : '全部替换',
                          canApply ? () => find.preview(editor) : null,
                        ),
                      ],
                    );
                  },
                ),
              ],
            ),
            if (find.status.isNotEmpty)
              Row(
                children: [
                  Expanded(
                    child: Semantics(
                      liveRegion: true,
                      child: Text(
                        find.status,
                        style: TextStyle(fontSize: 13, color: c.textSecondary),
                      ),
                    ),
                  ),
                  if (find.lastEdit != null)
                    _InlineAction(
                      'replace-undo',
                      '撤销',
                      () => find.undoReplace(editor),
                    ),
                ],
              ),
          ],
        ],
      ),
    );
  }
}
