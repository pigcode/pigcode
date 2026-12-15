import 'dart:async';

import 'package:flutter/material.dart';

import '../../app/theme.dart';
import '../kb_poc/document_model.dart';
import '../kb_poc/utf_offset.dart';

typedef KbTextHit = ({int index, TextRange range});

/// A find session belongs to one open editor. It searches the live blocks,
/// including unsaved changes, without changing Markdown or the IME selection.
class KbNoteFind {
  KbNoteFind(this.onChange) {
    input.addListener(_schedule);
  }
  final ValueChanged<bool> onChange;
  final input = TextEditingController();
  final focus = FocusNode(debugLabel: 'kb-note-find');
  final scroll = ScrollController();
  final hits = <KbTextHit>[];
  final ranges = <int, List<TextRange>>{};
  bool visible = false;
  bool caseSensitive = false;
  bool onlyHeadings = false;
  bool listOpen = false;
  int index = 0;
  Timer? _debounce;
  DocumentBuffer? _doc;
  String _needle = '';
  int _revision = -1;

  KbTextHit? get current => hits.isEmpty ? null : hits[index];
  bool get composing => !input.value.composing.isCollapsed;
  String get label => _needle.isEmpty
      ? ''
      : hits.isEmpty
      ? '无匹配'
      : '${index + 1} / ${hits.length}';

  void dispose() {
    _debounce?.cancel();
    input.dispose();
    focus.dispose();
    scroll.dispose();
  }

  void show(DocumentBuffer doc) {
    _doc = doc;
    final selected = doc.selection.isMultiBlock ? '' : doc.selectedMarkdown();
    if (selected.isNotEmpty &&
        selected.length <= 128 &&
        !selected.contains('\n')) {
      input.text = selected;
    }
    input.selection = TextSelection(
      baseOffset: 0,
      extentOffset: input.text.length,
    );
    visible = true;
    listOpen = false;
    _scan(reset: true);
    focus.requestFocus();
  }

  void hide({bool reset = false}) {
    visible = false;
    listOpen = false;
    _debounce?.cancel();
    _doc = null;
    index = 0;
    _needle = '';
    hits.clear();
    ranges.clear();
    if (reset) {
      input.clear();
      onlyHeadings = caseSensitive = false;
    }
  }

  void follow(DocumentBuffer doc) {
    if (!visible || (_doc == doc && _revision == doc.editRevision)) return;
    _doc = doc;
    _debounce?.cancel();
    _debounce = Timer(Duration.zero, () => _scan(reset: false));
  }

  void _schedule() {
    if (!visible) return;
    _debounce?.cancel();
    if (composing || _needle == input.text) return;
    _debounce = Timer(
      const Duration(milliseconds: 80),
      () => _scan(reset: true),
    );
  }

  void _scan({required bool reset}) {
    _debounce?.cancel();
    final doc = _doc;
    if (!visible || doc == null || composing) return;
    _revision = doc.editRevision;
    _needle = input.text;
    hits.clear();
    ranges.clear();
    if (_needle.isNotEmpty) {
      final String text = _needle;
      final Pattern pattern =
          caseSensitive || text.toLowerCase() == text.toUpperCase()
          ? text
          : RegExp(RegExp.escape(text), caseSensitive: false, unicode: true);
      for (var i = 0; i < doc.blockCount; i++) {
        final block = doc.blockAt(i);
        if (onlyHeadings && block.kind != BlockKind.heading) continue;
        final raw = block.source;
        if (raw.isEmpty || raw.length < text.length) continue;
        for (final match in pattern.allMatches(raw)) {
          final range = TextRange(start: match.start, end: match.end);
          hits.add((index: i, range: range));
          (ranges[block.id] ??= <TextRange>[]).add(range);
        }
      }
    }
    index = reset || hits.isEmpty ? 0 : index.clamp(0, hits.length - 1);
    if (hits.isEmpty) listOpen = false;
    onChange(reset);
  }

  void clear() {
    input.clear();
    _scan(reset: true);
    focus.requestFocus();
  }

  void toggleCase() {
    caseSensitive = !caseSensitive;
    _scan(reset: true);
  }

  void toggleHeadings() {
    onlyHeadings = !onlyHeadings;
    _scan(reset: true);
  }

  void toggleList() {
    if (hits.isEmpty) return;
    listOpen = !listOpen;
    onChange(false);
  }

  void submit() {
    if (composing) return;
    if (_needle != input.text) {
      _scan(reset: true);
    }
    focus.unfocus();
  }

  void move(int delta) {
    if (composing) return;
    if (_needle != input.text) {
      _scan(reset: true);
      return;
    }
    if (hits.isEmpty) return;
    index = (index + delta) % hits.length;
    onChange(true);
  }

  void choose(int at) {
    if (at >= hits.length || composing) return;
    index = at;
    listOpen = false;
    focus.unfocus();
    onChange(true);
  }

  ({String left, String word, String right}) excerpt(int at) {
    final hit = hits[at];
    final source = _doc;
    final block = source != null && hit.index < source.blockCount
        ? source.blockAt(hit.index)
        : null;
    if (block == null || hit.range.end > block.source.length) {
      return (left: '', word: '', right: '');
    }
    final text = block.source;
    final marker = block.metadata.prefixEndUtf16;
    final visibleFrom = marker <= hit.range.start ? marker : 0;
    final start = UtfOffsetConverter.clampUtf16Boundary(
      text,
      (hit.range.start - 11).clamp(visibleFrom, text.length),
    );
    final end = UtfOffsetConverter.clampUtf16Boundary(
      text,
      (hit.range.end + 26).clamp(0, text.length),
    );
    return (
      left:
          (start > visibleFrom ? '…' : '') +
          text.substring(start, hit.range.start).replaceAll('\n', ' '),
      word: text.substring(hit.range.start, hit.range.end),
      right:
          text.substring(hit.range.end, end).replaceAll('\n', ' ') +
          (end < text.length ? '…' : ''),
    );
  }
}

class KbNoteFindBar extends StatelessWidget {
  const KbNoteFindBar({super.key, required this.find, required this.onClose});
  final KbNoteFind find;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) {
    final c = PigcodeColors.of(context);
    Widget icon(String key, String label, IconData symbol, VoidCallback? tap) =>
        IconButton(
          key: ValueKey('kb-note-find-$key'),
          tooltip: label,
          onPressed: tap,
          style: IconButton.styleFrom(
            foregroundColor: c.textPrimary,
            minimumSize: const Size(38, 42),
            tapTargetSize: MaterialTapTargetSize.shrinkWrap,
          ),
          icon: Icon(symbol, size: 19),
        );
    Widget chip(
      String key,
      String label,
      String hint,
      bool on,
      VoidCallback? tap,
    ) => Semantics(
      selected: on,
      child: Tooltip(
        message: hint,
        child: TextButton(
          key: ValueKey('kb-note-find-$key'),
          onPressed: tap,
          style: TextButton.styleFrom(
            backgroundColor: on ? c.selected : null,
            foregroundColor: on ? c.textPrimary : c.textSecondary,
            minimumSize: const Size(32, 34),
            tapTargetSize: MaterialTapTargetSize.shrinkWrap,
            padding: const EdgeInsets.symmetric(horizontal: 9),
            shape: RoundedRectangleBorder(
              borderRadius: BorderRadius.circular(7),
            ),
          ),
          child: Text(
            label,
            style: const TextStyle(fontSize: 13, fontWeight: FontWeight.w500),
          ),
        ),
      ),
    );
    final enabled = find.hits.isNotEmpty;
    final media = MediaQuery.of(context);
    final available =
        media.size.height - media.viewInsets.bottom - media.padding.top;
    final count = available < 360
        ? 2
        : available < 520
        ? 3
        : 4;
    return Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(12, 6, 4, 3),
          child: Row(
            children: [
              Expanded(
                child: TextField(
                  key: const ValueKey('kb-note-find-input'),
                  controller: find.input,
                  focusNode: find.focus,
                  autofocus: true,
                  textInputAction: TextInputAction.search,
                  autocorrect: false,
                  enableSuggestions: false,
                  onSubmitted: (_) => find.submit(),
                  style: TextStyle(color: c.textPrimary, fontSize: 15),
                  decoration: InputDecoration(
                    hintText: '在笔记中查找',
                    filled: true,
                    fillColor: c.field,
                    prefixIcon: const Icon(Icons.search_rounded, size: 17),
                    prefixIconConstraints: const BoxConstraints(minWidth: 32),
                    suffixIcon: find.input.text.isEmpty
                        ? null
                        : icon(
                            'clear',
                            '清除查找',
                            Icons.cancel_outlined,
                            find.clear,
                          ),
                    suffixIconConstraints: const BoxConstraints(
                      minWidth: 34,
                      maxHeight: 40,
                    ),
                    isDense: true,
                    contentPadding: const EdgeInsets.symmetric(
                      vertical: 10,
                      horizontal: 6,
                    ),
                    border: OutlineInputBorder(
                      borderSide: BorderSide.none,
                      borderRadius: BorderRadius.circular(10),
                    ),
                  ),
                ),
              ),
              icon(
                'previous',
                '上一处',
                Icons.keyboard_arrow_up_rounded,
                enabled ? () => find.move(-1) : null,
              ),
              icon(
                'next',
                '下一处',
                Icons.keyboard_arrow_down_rounded,
                enabled ? () => find.move(1) : null,
              ),
              icon('close', '关闭查找', Icons.close_rounded, onClose),
            ],
          ),
        ),
        Padding(
          padding: const EdgeInsets.fromLTRB(12, 0, 12, 6),
          child: Row(
            children: [
              chip('case', 'Aa', '区分大小写', find.caseSensitive, find.toggleCase),
              chip(
                'headings',
                '仅标题',
                '仅查找章节标题',
                find.onlyHeadings,
                find.toggleHeadings,
              ),
              const SizedBox(width: 6),
              Expanded(
                child: Semantics(
                  liveRegion: true,
                  child: Text(
                    find.label,
                    key: const ValueKey('kb-note-find-counter'),
                    textAlign: TextAlign.right,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(color: c.textSecondary, fontSize: 13),
                  ),
                ),
              ),
              const SizedBox(width: 6),
              chip(
                'list',
                '列表',
                '查看所有匹配',
                find.listOpen,
                enabled ? find.toggleList : null,
              ),
            ],
          ),
        ),
        const PigcodeHairline(),
        if (find.listOpen && enabled)
          SizedBox(
            height: find.hits.length.clamp(1, count) * 44.0,
            child: ListView.builder(
              padding: EdgeInsets.zero,
              itemExtent: 44,
              controller: find.scroll,
              itemCount: find.hits.length,
              itemBuilder: (context, i) {
                final snippet = find.excerpt(i);
                return Material(
                  color: find.index == i ? c.selected : Colors.transparent,
                  child: InkWell(
                    key: ValueKey('kb-note-find-hit-$i'),
                    onTap: () => find.choose(i),
                    child: Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 16),
                      child: Row(
                        children: [
                          SizedBox(
                            width: 38,
                            child: Text(
                              '${i + 1}',
                              style: TextStyle(
                                fontSize: 12,
                                color: c.textSecondary,
                              ),
                            ),
                          ),
                          Expanded(
                            child: Text.rich(
                              TextSpan(
                                children: [
                                  TextSpan(text: snippet.left),
                                  TextSpan(
                                    text: snippet.word,
                                    style: TextStyle(
                                      backgroundColor: c.warning.withValues(
                                        alpha: 0.28,
                                      ),
                                      fontWeight: FontWeight.w600,
                                    ),
                                  ),
                                  TextSpan(text: snippet.right),
                                ],
                              ),
                              style: TextStyle(
                                color: c.textPrimary,
                                fontSize: 14,
                              ),
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
                );
              },
            ),
          ),
        if (find.listOpen && enabled) const PigcodeHairline(),
      ],
    );
  }
}
