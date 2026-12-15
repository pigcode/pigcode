part of 'document_model.dart';

/// IDs point at a page plus an offset. On split/merge only the touched pages
/// are rebuilt. Following pages keep their immutable Markdown parts and IDs.
class _Page {
  _Page(this.part, this.lines);
  _MarkdownPart part;
  int lines;
  int number = 0;
  int start = 0;
  int line = 0;
  int get end => start + part._lines.length;
}

class _BodyIndex {
  _BodyIndex(List<BlockNode> blocks) {
    _pages.addAll(_pack(blocks, 0, blocks.length));
    _rebase(0);
  }

  static const _capacity = 128;
  final _pages = <_Page>[];
  final _positions = <int, (_Page, int)>{};

  int get lines => _pages.last.line + _pages.last.lines;
  int indexOf(int id) {
    final slot = _positions[id];
    return slot == null ? -1 : slot.$1.start + slot.$2;
  }

  MarkdownSnapshot snapshot(FrontmatterData? header) => MarkdownSnapshot._(
    header,
    List.generate(_pages.length, (i) => _pages[i].part, growable: false),
  );

  static int _lineSpan(String raw) =>
      raw.contains('\n') ? 1 + '\n'.allMatches(raw).length : 1;

  Iterable<_Page> _pack(List<BlockNode> blocks, int start, int end) sync* {
    while (start < end) {
      final left = end - start;
      final count = (left + _capacity - 1) ~/ _capacity;
      final size = (left + count - 1) ~/ count;
      var lines = 0;
      final texts = List.generate(size, (i) {
        final raw = blocks[start + i].source;
        lines += _lineSpan(raw);
        return raw;
      }, growable: false);
      final page = _Page(_MarkdownPart(texts), lines);
      for (var i = 0; i < size; i++) {
        _positions[blocks[start + i].id] = (page, i);
      }
      yield page;
      start += size;
    }
  }

  void _rebase(int first) {
    for (var i = first; i < _pages.length; i++) {
      final page = _pages[i];
      page.number = i;
      page.start = i == 0 ? 0 : _pages[i - 1].end;
      page.line = i == 0 ? 0 : _pages[i - 1].line + _pages[i - 1].lines;
    }
  }

  /// All patches (including undo and redo) come through the same splice.
  void replace(
    List<BlockNode> blocks,
    int start,
    List<BlockNode> removed,
    List<BlockNode> inserted,
  ) {
    if (removed.length == 1 &&
        inserted.length == 1 &&
        removed.first.id == inserted.first.id) {
      final (page, offset) = _positions[removed.first.id]!;
      final text = inserted.first.source;
      final lines = List.of(page.part._lines, growable: false);
      final delta = _lineSpan(text) - _lineSpan(lines[offset]);
      lines[offset] = text;
      page.part = _MarkdownPart(lines);
      blocks[start] = inserted.first;
      if (delta != 0) {
        page.lines += delta;
        _rebase(page.number + 1);
      }
      return;
    }

    assert(removed.isNotEmpty && inserted.isNotEmpty);
    var first = _positions[removed.first.id]!.$1.number;
    var last = _positions[removed.last.id]!.$1.number;
    final delta = inserted.length - removed.length;
    // Merge underfilled pages instead of gradually accumulating tiny ones.
    if (_pages[last].end - _pages[first].start + delta < _capacity ~/ 2) {
      if (last + 1 < _pages.length) {
        last++;
      } else if (first > 0) {
        first--;
      }
    }
    final lo = _pages[first].start, hi = _pages[last].end + delta;
    for (final node in removed) {
      _positions.remove(node.id);
    }
    blocks.replaceRange(start, start + removed.length, inserted);
    _pages.replaceRange(
      first,
      last + 1,
      _pack(blocks, lo, hi).toList(growable: false),
    );
    _rebase(first);
  }

  int? lineOf(DocPos position) {
    final slot = _positions[position.blockId];
    if (slot == null) return null;
    final (page, local) = slot;
    final source = page.part._lines;
    var line = page.line + local;
    if (page.lines != source.length) {
      for (var i = 0; i < local; i++) {
        line += _lineSpan(source[i]) - 1;
      }
      final raw = source[local];
      if (position.utf16Offset > 0 && raw.contains('\n')) {
        for (final br in '\n'.allMatches(raw)) {
          if (br.start >= position.utf16Offset) break;
          line++;
        }
      }
    }
    return line;
  }

  DocPos? startOfLine(List<BlockNode> blocks, int target) {
    if (target < 0 || target >= lines) return null;
    var lo = 0, hi = _pages.length;
    while (lo + 1 < hi) {
      final mid = (lo + hi) ~/ 2;
      if (_pages[mid].line <= target) {
        lo = mid;
      } else {
        hi = mid;
      }
    }
    final page = _pages[lo];
    var relative = target - page.line;
    if (page.lines == page.part._lines.length) {
      return DocPos(blockId: blocks[page.start + relative].id, utf16Offset: 0);
    }
    for (var i = page.start; i < page.end; i++) {
      final block = blocks[i];
      final span = _lineSpan(block.source);
      if (relative < span) {
        final offset = relative == 0
            ? 0
            : '\n'.allMatches(block.source).elementAt(relative - 1).end;
        return DocPos(blockId: block.id, utf16Offset: offset);
      }
      relative -= span;
    }
    return null;
  }
}
