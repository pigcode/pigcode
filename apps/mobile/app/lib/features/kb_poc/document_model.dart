import 'package:flutter/foundation.dart';

import 'markdown_parser.dart';
import 'utf_offset.dart';

/// Viewing/editing mode matching ADR-0002 three-state Live Preview architecture.
enum ViewMode {
  livePreview('live_preview'),
  source('source'),
  reading('reading');

  const ViewMode(this.wireName);
  final String wireName;

  static ViewMode fromWireName(String name) {
    return switch (name) {
      'live_preview' => ViewMode.livePreview,
      'source' => ViewMode.source,
      'reading' => ViewMode.reading,
      _ => throw ArgumentError('Unknown ViewMode: $name'),
    };
  }
}

/// Top-level Markdown block categories matching `fixtures/kb_live_preview` schema v1.
enum BlockKind {
  paragraph('paragraph'),
  heading('heading'),
  listItem('list_item'),
  blockquote('blockquote'),
  callout('callout'),
  codeFence('code_fence'),
  mermaidBlock('mermaid_block'),
  table('table'),
  mathBlock('math_block'),
  embedBlock('embed_block'),
  thematicBreak('thematic_break');

  const BlockKind(this.wireName);
  final String wireName;
}

/// Horizontal alignment for a GFM table column.
enum TableAlign { none, left, center, right }

/// Inline AST node types parsed within textual blocks.
enum InlineKind {
  bold,
  italic,
  strikethrough,
  highlight,
  inlineCode,
  wikilink,
  embed,
  link,
  bareUrl,
  tag,
  mathInline,
  escape,
}

/// Half-open `[start, end)` range in UTF-16 code units (or UTF-8 bytes when
/// converted for golden fixture comparison).
@immutable
class SourceRange {
  const SourceRange(this.start, this.end) : assert(start >= 0 && end >= start);

  final int start;
  final int end;

  int get length => end - start;
  bool get isCollapsed => start == end;
  bool get isEmpty => start == end;

  /// Closed-interval intersection `[a, b] ∩ [start, end] != ∅` per LP-2 §2.2:
  /// touching either boundary expands the inline syntax node.
  bool intersectsClosed(int selStart, int selEnd) {
    final lo = selStart <= selEnd ? selStart : selEnd;
    final hi = selStart <= selEnd ? selEnd : selStart;
    return lo <= end && start <= hi;
  }

  bool overlaps(SourceRange other) => start < other.end && other.start < end;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is SourceRange && start == other.start && end == other.end;

  @override
  int get hashCode => Object.hash(start, end);

  @override
  String toString() => 'SourceRange($start, $end)';
}

/// Parsed inline syntax node inside a block's [BlockNode.source].
@immutable
class InlineNode {
  const InlineNode({
    required this.kind,
    required this.range,
    required this.contentRange,
    this.target,
    this.alias,
    this.pipeRange,
    this.isImageEmbed = false,
    this.children = const <InlineNode>[],
  });

  final InlineKind kind;

  /// Full syntax range including delimiters (e.g. `**word**` or `[[a|b]]`).
  final SourceRange range;

  /// Inner display/content range (e.g. `word`, `b`, or link label).
  final SourceRange contentRange;

  /// Target for wikilink, embed, link, bareUrl, or tag name.
  final String? target;

  /// Optional display alias for `[[target|alias]]` / `![[target|alias]]`.
  final String? alias;

  /// Exact pipe separator range (`|` or `\|` in GFM table) for aliased wikilinks/embeds.
  final SourceRange? pipeRange;

  final bool isImageEmbed;

  /// Nested inline children (e.g. italic inside bold `**_text_**`).
  final List<InlineNode> children;
}

/// Isolated top-of-file YAML frontmatter matching `fixtures/kb_live_preview` schema v1.
@immutable
class FrontmatterData {
  const FrontmatterData({
    required this.raw,
    required this.yaml,
    required this.lineCount,
    required this.fields,
    required this.trailingNewline,
  });

  /// Exact source bytes from byte 0 through closing delimiter line (excluding `\n`).
  final String raw;

  /// Inner YAML lines between opening and closing delimiters.
  final String yaml;

  /// Total line count including opening and closing delimiter lines.
  final int lineCount;

  /// Parsed top-level key-value fields for UI display.
  final Map<String, String> fields;

  /// Whether a `'\n'` followed the closing delimiter line in original Markdown.
  final bool trailingNewline;
}

/// Structural metadata extracted during block parsing.
@immutable
class BlockMetadata {
  const BlockMetadata({
    this.headingLevel = 0,
    this.prefixEndUtf16 = 0,
    this.indent = 0,
    this.listMarker = '',
    this.listOrdered = false,
    this.markerEndUtf16 = 0,
    this.taskChecked,
    this.taskBracketStartUtf16 = 0,
    this.taskBracketEndUtf16 = 0,
    this.calloutType,
    this.calloutTitle,
    this.calloutFold,
    this.calloutHeaderStartUtf16 = 0,
    this.calloutHeaderEndUtf16 = 0,
    this.calloutTitleStartUtf16 = 0,
    this.calloutTitleEndUtf16 = 0,
    this.codeLang = '',
    this.fenceChar = '`',
    this.fenceLength = 3,
    this.fenceClosed = true,
    this.tableRows = const <List<String>>[],
    this.tableAlignments = const <TableAlign>[],
    this.tableHeaderCellRanges = const <SourceRange>[],
    this.tableDelimiterRange,
    this.embedTarget,
    this.embedAlias,
    this.embedPipeRange,
    this.isImageEmbed = false,
    this.quoteDepth = 0,
  });

  final int headingLevel;
  final int prefixEndUtf16;
  final int indent;
  final String listMarker;
  final bool listOrdered;
  final int markerEndUtf16;
  final bool? taskChecked;
  final int taskBracketStartUtf16;
  final int taskBracketEndUtf16;
  final String? calloutType;
  final String? calloutTitle;
  final String? calloutFold;
  final int calloutHeaderStartUtf16;
  final int calloutHeaderEndUtf16;
  final int calloutTitleStartUtf16;
  final int calloutTitleEndUtf16;
  final String codeLang;
  final String fenceChar;
  final int fenceLength;
  final bool fenceClosed;
  final List<List<String>> tableRows;
  final List<TableAlign> tableAlignments;
  final List<SourceRange> tableHeaderCellRanges;
  final SourceRange? tableDelimiterRange;
  final String? embedTarget;
  final String? embedAlias;
  final SourceRange? embedPipeRange;
  final bool isImageEmbed;
  final int quoteDepth;
}

/// Immutable top-level block node with a stable [id] and monotonic [revision].
@immutable
class BlockNode {
  const BlockNode({
    required this.id,
    required this.revision,
    required this.kind,
    required this.source,
    required this.separatorAfter,
    required this.metadata,
    required this.inlineNodes,
  });

  final int id;
  final int revision;
  final BlockKind kind;
  final String source;

  /// Delimiter after this block (`'\n'` between blocks, `''` for last block) so
  /// [DocumentBuffer.toMarkdown] is 100% lossless byte-for-byte.
  final String separatorAfter;

  final BlockMetadata metadata;
  final List<InlineNode> inlineNodes;

  bool get isTaskItem =>
      kind == BlockKind.listItem && metadata.taskChecked != null;

  bool get isMultilineBlock =>
      kind == BlockKind.codeFence ||
      kind == BlockKind.mathBlock ||
      kind == BlockKind.mermaidBlock ||
      kind == BlockKind.table ||
      kind == BlockKind.callout ||
      kind == BlockKind.blockquote;

  BlockNode copyWith({
    int? id,
    int? revision,
    BlockKind? kind,
    String? source,
    String? separatorAfter,
    BlockMetadata? metadata,
    List<InlineNode>? inlineNodes,
  }) {
    return BlockNode(
      id: id ?? this.id,
      revision: revision ?? this.revision,
      kind: kind ?? this.kind,
      source: source ?? this.source,
      separatorAfter: separatorAfter ?? this.separatorAfter,
      metadata: metadata ?? this.metadata,
      inlineNodes: inlineNodes ?? this.inlineNodes,
    );
  }
}

/// Document-level logical coordinate targeting a UTF-16 code unit offset in a block.
@immutable
class DocPos {
  const DocPos({required this.blockId, required this.utf16Offset})
    : assert(utf16Offset >= 0);

  final int blockId;
  final int utf16Offset;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is DocPos &&
          blockId == other.blockId &&
          utf16Offset == other.utf16Offset;

  @override
  int get hashCode => Object.hash(blockId, utf16Offset);

  @override
  String toString() => 'DocPos(blockId: $blockId, utf16: $utf16Offset)';
}

/// Unified single-block or cross-block document selection.
@immutable
class DocSelection {
  const DocSelection({required this.anchor, required this.focus});

  const DocSelection.collapsed(DocPos pos) : anchor = pos, focus = pos;

  final DocPos anchor;
  final DocPos focus;

  bool get isCollapsed => anchor == focus;
  bool get isMultiBlock => anchor.blockId != focus.blockId;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is DocSelection && anchor == other.anchor && focus == other.focus;

  @override
  int get hashCode => Object.hash(anchor, focus);

  @override
  String toString() => 'DocSelection(anchor: $anchor, focus: $focus)';
}

/// Compact O(changed blocks) patch stored on the unified cross-block Undo/Redo stack.
class _UndoPatch {
  _UndoPatch({
    required this.startIndex,
    required this.oldBlocks,
    required this.newBlocks,
    required this.beforeSelection,
    required this.afterSelection,
    this.coalesceBlockId,
    this.timestampMs = 0,
  });

  final int startIndex;
  final List<BlockNode> oldBlocks;
  final List<BlockNode> newBlocks;
  final DocSelection beforeSelection;
  final DocSelection afterSelection;
  final int? coalesceBlockId;
  final int timestampMs;
}

/// Value snapshot for autosave and immutable tab state. Changing a paragraph
/// replaces just one chunk. Readers materialize a flat string only when they
/// need it, and older in-flight writes keep their original bytes.
final class MarkdownSnapshot {
  MarkdownSnapshot.fromText(String source)
    : _parts = const [],
      _frontmatter = null,
      _text = source;
  MarkdownSnapshot._(this._frontmatter, this._parts);
  final List<_MarkdownPart> _parts;
  final FrontmatterData? _frontmatter;
  String? _text;
  String get text => _text ??= _join();

  String _join() {
    final out = StringBuffer();
    final fm = _frontmatter;
    if (fm != null) {
      out.write(fm.raw);
      if (fm.trailingNewline) out.write('\n');
    }
    out.writeAll(_parts.map((chunk) => chunk.text), '\n');
    return out.toString();
  }
}

/// Immutable string references, independent of the live list. Avoid building
/// a new paragraph group on every keystroke before a save is requested.
final class _MarkdownPart {
  _MarkdownPart(this._lines);
  final List<String> _lines;
  String? _text;
  String get text => _text ??= _lines.join('\n');
}

/// Pure-Dart document model holding isolated YAML frontmatter, stable-ID blocks,
/// unified cross-block [DocSelection], and an O(1)-per-edit Undo/Redo stack.
class DocumentBuffer {
  DocumentBuffer._(
    this._frontmatter,
    this._blocks,
    this._nextBlockId,
    this._nextRevision,
    this._selection,
  ) {
    _rebuildIndex();
  }

  /// Parses [markdown] into isolated YAML frontmatter + top-level [BlockNode]s
  /// with 100% lossless roundtrip serialization.
  factory DocumentBuffer.fromMarkdown(String markdown) {
    final parsed = MarkdownBlockParser.parseDocument(markdown);
    var nextId = 1;
    var nextRev = 1;
    final blocks = <BlockNode>[];
    for (var i = 0; i < parsed.blocks.length; i++) {
      final raw = parsed.blocks[i];
      blocks.add(
        BlockNode(
          id: nextId++,
          revision: nextRev++,
          kind: raw.kind,
          source: raw.source,
          separatorAfter: i + 1 < parsed.blocks.length ? '\n' : '',
          metadata: raw.metadata,
          inlineNodes: raw.inlineNodes,
        ),
      );
    }
    if (blocks.isEmpty) {
      blocks.add(
        BlockNode(
          id: nextId++,
          revision: nextRev++,
          kind: BlockKind.paragraph,
          source: '',
          separatorAfter: '',
          metadata: const BlockMetadata(),
          inlineNodes: const <InlineNode>[],
        ),
      );
    }
    return DocumentBuffer._(
      parsed.frontmatter,
      blocks,
      nextId,
      nextRev,
      DocSelection.collapsed(DocPos(blockId: blocks.first.id, utf16Offset: 0)),
    );
  }

  FrontmatterData? _frontmatter;
  final List<BlockNode> _blocks;
  MarkdownSnapshot? _snapshot;
  // Provisional text participates in display and selection only. All
  // serialization, undo/redo and autosave read the committed block sequence.
  ({int index, BlockNode node, DocSelection before})? _preview;

  int _editRevision = 0;
  int get editRevision => _editRevision;
  static const _chunkSize = 128;
  final Map<int, int> _idToIndex = <int, int>{};
  int _nextBlockId;
  int _nextRevision;
  DocSelection _selection;

  final List<_UndoPatch> _undoStack = <_UndoPatch>[];
  final List<_UndoPatch> _redoStack = <_UndoPatch>[];

  FrontmatterData? get frontmatter => _frontmatter;
  String? get frontmatterRaw => _frontmatter?.raw;
  Map<String, String> get frontmatterFields => _frontmatter == null
      ? const <String, String>{}
      : Map<String, String>.unmodifiable(_frontmatter!.fields);

  /// Adopt host-generated YAML without replacing the live body, caret, IME
  /// state or undo history. A changed body needs a regular document reload.
  bool tryUpdateFrontmatter(String markdown) {
    final old = _frontmatter;
    final prefixLength = old == null
        ? 0
        : old.raw.length + (old.trailingNewline ? 1 : 0);
    final body = toMarkdown().substring(prefixLength);
    if (!markdown.endsWith(body)) return false;
    final prefix = markdown.substring(0, markdown.length - body.length);
    if (prefix.isEmpty) {
      _frontmatter = null;
      _snapshot = null;
      return true;
    }
    final frontmatter = MarkdownBlockParser.parseDocument(prefix).frontmatter;
    if (frontmatter == null ||
        prefix != frontmatter.raw + (frontmatter.trailingNewline ? '\n' : '')) {
      return false;
    }
    _frontmatter = frontmatter;
    _snapshot = null;
    return true;
  }

  List<BlockNode> get blocks => _preview == null
      ? List<BlockNode>.unmodifiable(_blocks)
      : List<BlockNode>.unmodifiable(
          List.generate(blockCount, blockAt, growable: false),
        );
  int get blockCount => _blocks.length;
  DocSelection get selection => _selection;

  bool get canUndo => _undoStack.isNotEmpty;
  bool get canRedo => _redoStack.isNotEmpty;
  int get undoDepth => _undoStack.length;
  int get redoDepth => _redoStack.length;

  BlockNode blockAt(int index) =>
      _preview?.index == index ? _preview!.node : _blocks[index];

  void beginPreedit(int blockId) {
    if (_preview != null) return;
    final i = indexOfBlock(blockId);
    if (i >= 0) _preview = (index: i, node: _blocks[i], before: _selection);
  }

  /// Publish at most one undoable patch. A cancelled candidate never clears
  /// redo, including when the IME deletes its provisional text explicitly.
  bool finishPreedit({required bool commit}) {
    final preview = _preview;
    if (preview == null) return false;
    _preview = null;
    if (!commit) {
      _selection = preview.before;
      return false;
    }
    if (_blocks[preview.index].source == preview.node.source) return false;
    final after = _selection;
    _selection = preview.before;
    _applyPatch(
      startIndex: preview.index,
      removeCount: 1,
      insertBlocks: [preview.node],
      afterSelection: after,
    );
    return true;
  }

  BlockNode? blockById(int blockId) {
    final idx = _idToIndex[blockId];
    if (idx == null || idx < 0 || idx >= _blocks.length) {
      return null;
    }
    return blockAt(idx);
  }

  int indexOfBlock(int blockId) => _idToIndex[blockId] ?? -1;

  (DocPos, DocPos) orderedEndpoints([DocSelection? sel]) {
    final s = sel ?? _selection;
    final aIdx = indexOfBlock(s.anchor.blockId);
    final fIdx = indexOfBlock(s.focus.blockId);
    if (aIdx < fIdx) {
      return (s.anchor, s.focus);
    }
    if (aIdx > fIdx) {
      return (s.focus, s.anchor);
    }
    if (s.anchor.utf16Offset <= s.focus.utf16Offset) {
      return (s.anchor, s.focus);
    }
    return (s.focus, s.anchor);
  }

  SourceRange? selectionRangeInBlock(int blockId, [DocSelection? sel]) {
    final idx = indexOfBlock(blockId);
    if (idx < 0) {
      return null;
    }
    final (start, end) = orderedEndpoints(sel);
    final startIdx = indexOfBlock(start.blockId);
    final endIdx = indexOfBlock(end.blockId);
    if (startIdx < 0 || endIdx < 0 || idx < startIdx || idx > endIdx) {
      return null;
    }
    final blockLen = blockAt(idx).source.length;
    final localStart = idx == startIdx
        ? start.utf16Offset.clamp(0, blockLen)
        : 0;
    final localEnd = idx == endIdx
        ? end.utf16Offset.clamp(0, blockLen)
        : blockLen;
    return SourceRange(localStart, localEnd);
  }

  _MarkdownPart _captureChunk(int chunk) {
    final start = chunk * _chunkSize;
    final count = (_blocks.length - start).clamp(0, _chunkSize);
    return _MarkdownPart(
      List.generate(count, (i) => _blocks[start + i].source, growable: false),
    );
  }

  MarkdownSnapshot snapshot() {
    return _snapshot ??= MarkdownSnapshot._(
      _frontmatter,
      List.generate(
        (_blocks.length + _chunkSize - 1) ~/ _chunkSize,
        _captureChunk,
        growable: false,
      ),
    );
  }

  /// Losslessly reconstructs the full Markdown document string.
  String toMarkdown() => snapshot().text;

  /// Returns the exact raw Markdown string spanned by [sel] (LP-3).
  String selectedMarkdown([DocSelection? sel]) {
    final s = sel ?? _selection;
    if (s.isCollapsed) {
      return '';
    }
    final (start, end) = orderedEndpoints(s);
    final startIdx = indexOfBlock(start.blockId);
    final endIdx = indexOfBlock(end.blockId);
    if (startIdx < 0 || endIdx < 0) {
      return '';
    }
    if (startIdx == endIdx) {
      final src = _blocks[startIdx].source;
      final a = start.utf16Offset.clamp(0, src.length);
      final b = end.utf16Offset.clamp(a, src.length);
      return src.substring(a, b);
    }
    final buf = StringBuffer();
    for (var i = startIdx; i <= endIdx; i++) {
      final block = _blocks[i];
      if (i == startIdx) {
        final a = start.utf16Offset.clamp(0, block.source.length);
        buf.write(block.source.substring(a));
        buf.write('\n');
      } else if (i == endIdx) {
        final b = end.utf16Offset.clamp(0, block.source.length);
        buf.write(block.source.substring(0, b));
      } else {
        buf.write(block.source);
        buf.write('\n');
      }
    }
    return buf.toString();
  }

  DocPos posFromUtf8(int blockId, int utf8Offset) {
    final block = blockById(blockId);
    if (block == null) {
      return DocPos(blockId: _blocks.first.id, utf16Offset: 0);
    }
    return DocPos(
      blockId: blockId,
      utf16Offset: UtfOffsetConverter.utf8ToUtf16(block.source, utf8Offset),
    );
  }

  int utf8OffsetOf(DocPos pos) {
    final block = blockById(pos.blockId);
    if (block == null) {
      return 0;
    }
    return UtfOffsetConverter.utf16ToUtf8(block.source, pos.utf16Offset);
  }

  void setSelection(DocSelection next) {
    final anchorBlock = blockById(next.anchor.blockId) ?? _blocks.first;
    final focusBlock = blockById(next.focus.blockId) ?? _blocks.first;
    _selection = DocSelection(
      anchor: DocPos(
        blockId: anchorBlock.id,
        utf16Offset: UtfOffsetConverter.clampUtf16Boundary(
          anchorBlock.source,
          next.anchor.utf16Offset,
        ),
      ),
      focus: DocPos(
        blockId: focusBlock.id,
        utf16Offset: UtfOffsetConverter.clampUtf16Boundary(
          focusBlock.source,
          next.focus.utf16Offset,
        ),
      ),
    );
  }

  void selectAll() {
    if (_blocks.isEmpty) {
      return;
    }
    _selection = DocSelection(
      anchor: DocPos(blockId: _blocks.first.id, utf16Offset: 0),
      focus: DocPos(
        blockId: _blocks.last.id,
        utf16Offset: _blocks.last.source.length,
      ),
    );
  }

  void replaceBlockText(
    int blockId,
    int startUtf16,
    int endUtf16,
    String replacement, {
    int? newCaretUtf16,
    bool coalesce = false,
    int? timestampMs,
  }) {
    final idx = indexOfBlock(blockId);
    if (idx < 0) {
      return;
    }
    final oldBlock = blockAt(idx);
    final a = UtfOffsetConverter.clampUtf16Boundary(
      oldBlock.source,
      startUtf16,
    );
    final b = UtfOffsetConverter.clampUtf16Boundary(
      oldBlock.source,
      endUtf16 < a ? a : endUtf16,
    );
    final updatedSource =
        oldBlock.source.substring(0, a) +
        replacement +
        oldBlock.source.substring(b);
    final parsed = MarkdownBlockParser.parseSingleBlock(updatedSource);
    final newBlock = BlockNode(
      id: oldBlock.id,
      revision: _nextRevision++,
      kind: parsed.kind,
      source: updatedSource,
      separatorAfter: oldBlock.separatorAfter,
      metadata: parsed.metadata,
      inlineNodes: parsed.inlineNodes,
    );
    final caret = UtfOffsetConverter.clampUtf16Boundary(
      updatedSource,
      newCaretUtf16 ?? (a + replacement.length),
    );
    final afterSelection = DocSelection.collapsed(
      DocPos(blockId: oldBlock.id, utf16Offset: caret),
    );
    if (_preview case final preview?) {
      assert(preview.index == idx);
      _preview = (index: idx, node: newBlock, before: preview.before);
      _selection = afterSelection;
      return;
    }
    _applyPatch(
      startIndex: idx,
      removeCount: 1,
      insertBlocks: <BlockNode>[newBlock],
      afterSelection: afterSelection,
      coalesceBlockId: coalesce ? oldBlock.id : null,
      timestampMs: timestampMs ?? 0,
    );
  }

  void splitBlockAt(DocPos pos) {
    final idx = indexOfBlock(pos.blockId);
    if (idx < 0) {
      return;
    }
    final block = _blocks[idx];
    final offset = UtfOffsetConverter.clampUtf16Boundary(
      block.source,
      pos.utf16Offset,
    );

    if (block.isMultilineBlock) {
      final atVeryEnd = offset == block.source.length;
      final canEscape =
          atVeryEnd &&
          (block.kind == BlockKind.table ||
              (block.kind == BlockKind.codeFence &&
                  block.metadata.fenceClosed) ||
              (block.kind == BlockKind.mermaidBlock &&
                  block.metadata.fenceClosed) ||
              (block.kind == BlockKind.mathBlock &&
                  block.metadata.fenceClosed));
      if (!canEscape) {
        replaceBlockText(block.id, offset, offset, '\n');
        return;
      }
      final first = block.copyWith(
        revision: _nextRevision++,
        separatorAfter: '\n',
      );
      final secondId = _nextBlockId++;
      final second = BlockNode(
        id: secondId,
        revision: _nextRevision++,
        kind: BlockKind.paragraph,
        source: '',
        separatorAfter: block.separatorAfter,
        metadata: const BlockMetadata(),
        inlineNodes: const <InlineNode>[],
      );
      _applyPatch(
        startIndex: idx,
        removeCount: 1,
        insertBlocks: <BlockNode>[first, second],
        afterSelection: DocSelection.collapsed(
          DocPos(blockId: secondId, utf16Offset: 0),
        ),
      );
      return;
    }

    final leftText = block.source.substring(0, offset);
    final rightText = block.source.substring(offset);

    final leftParsed = MarkdownBlockParser.parseSingleBlock(leftText);
    final rightParsed = MarkdownBlockParser.parseSingleBlock(rightText);

    final firstBlock = BlockNode(
      id: block.id,
      revision: _nextRevision++,
      kind: leftParsed.kind,
      source: leftText,
      separatorAfter: '\n',
      metadata: leftParsed.metadata,
      inlineNodes: leftParsed.inlineNodes,
    );
    final secondId = _nextBlockId++;
    final secondBlock = BlockNode(
      id: secondId,
      revision: _nextRevision++,
      kind: rightParsed.kind,
      source: rightText,
      separatorAfter: block.separatorAfter,
      metadata: rightParsed.metadata,
      inlineNodes: rightParsed.inlineNodes,
    );

    _applyPatch(
      startIndex: idx,
      removeCount: 1,
      insertBlocks: <BlockNode>[firstBlock, secondBlock],
      afterSelection: DocSelection.collapsed(
        DocPos(blockId: secondId, utf16Offset: 0),
      ),
    );
  }

  bool mergeWithPrevious(int blockId) {
    final idx = indexOfBlock(blockId);
    if (idx <= 0) {
      return false;
    }
    final prev = _blocks[idx - 1];
    final curr = _blocks[idx];
    final joinOffset = prev.source.length;
    final mergedSource = prev.source + curr.source;
    final parsed = MarkdownBlockParser.parseSingleBlock(mergedSource);
    final merged = BlockNode(
      id: prev.id,
      revision: _nextRevision++,
      kind: parsed.kind,
      source: mergedSource,
      separatorAfter: curr.separatorAfter,
      metadata: parsed.metadata,
      inlineNodes: parsed.inlineNodes,
    );
    _applyPatch(
      startIndex: idx - 1,
      removeCount: 2,
      insertBlocks: <BlockNode>[merged],
      afterSelection: DocSelection.collapsed(
        DocPos(blockId: prev.id, utf16Offset: joinOffset),
      ),
    );
    return true;
  }

  bool backspace() {
    if (!_selection.isCollapsed) {
      deleteSelection();
      return true;
    }
    final pos = _selection.focus;
    final block = blockById(pos.blockId);
    if (block == null) {
      return false;
    }
    if (pos.utf16Offset == 0) {
      return mergeWithPrevious(block.id);
    }
    final prevOffset = UtfOffsetConverter.prevCodePointOffset(
      block.source,
      pos.utf16Offset,
    );
    replaceBlockText(block.id, prevOffset, pos.utf16Offset, '');
    return true;
  }

  void deleteSelection() {
    if (_selection.isCollapsed) {
      return;
    }
    replaceSelection('');
  }

  void replaceSelection(String text, {bool coalesce = false}) {
    final (start, end) = orderedEndpoints();
    final startIdx = indexOfBlock(start.blockId);
    final endIdx = indexOfBlock(end.blockId);
    if (startIdx < 0 || endIdx < 0) {
      return;
    }

    if (startIdx == endIdx) {
      if (text == '\n') {
        if (!_selection.isCollapsed) {
          replaceBlockText(
            start.blockId,
            start.utf16Offset,
            end.utf16Offset,
            '',
          );
          splitBlockAt(_selection.focus);
          _collapseLastTwoUndoEntries();
        } else {
          splitBlockAt(start);
        }
        return;
      }
      replaceBlockText(
        start.blockId,
        start.utf16Offset,
        end.utf16Offset,
        text,
        coalesce: coalesce,
      );
      return;
    }

    final firstBlock = _blocks[startIdx];
    final lastBlock = _blocks[endIdx];
    final prefix = firstBlock.source.substring(
      0,
      UtfOffsetConverter.clampUtf16Boundary(
        firstBlock.source,
        start.utf16Offset,
      ),
    );
    final suffix = lastBlock.source.substring(
      UtfOffsetConverter.clampUtf16Boundary(lastBlock.source, end.utf16Offset),
    );
    final combined = prefix + text + suffix;

    if (text.contains('\n')) {
      final parsed = MarkdownBlockParser.parseDocument(combined);
      final inserted = <BlockNode>[];
      for (var i = 0; i < parsed.blocks.length; i++) {
        final raw = parsed.blocks[i];
        final isLast = i == parsed.blocks.length - 1;
        inserted.add(
          BlockNode(
            id: i == 0 ? firstBlock.id : _nextBlockId++,
            revision: _nextRevision++,
            kind: raw.kind,
            source: raw.source,
            separatorAfter: isLast ? lastBlock.separatorAfter : '\n',
            metadata: raw.metadata,
            inlineNodes: raw.inlineNodes,
          ),
        );
      }
      final caretBlock = inserted.last;
      final caretOffset = (caretBlock.source.length - suffix.length).clamp(
        0,
        caretBlock.source.length,
      );
      _applyPatch(
        startIndex: startIdx,
        removeCount: endIdx - startIdx + 1,
        insertBlocks: inserted,
        afterSelection: DocSelection.collapsed(
          DocPos(blockId: caretBlock.id, utf16Offset: caretOffset),
        ),
      );
      return;
    }

    final parsed = MarkdownBlockParser.parseSingleBlock(combined);
    final merged = BlockNode(
      id: firstBlock.id,
      revision: _nextRevision++,
      kind: parsed.kind,
      source: combined,
      separatorAfter: lastBlock.separatorAfter,
      metadata: parsed.metadata,
      inlineNodes: parsed.inlineNodes,
    );
    final caretOffset = UtfOffsetConverter.clampUtf16Boundary(
      combined,
      prefix.length + text.length,
    );
    _applyPatch(
      startIndex: startIdx,
      removeCount: endIdx - startIdx + 1,
      insertBlocks: <BlockNode>[merged],
      afterSelection: DocSelection.collapsed(
        DocPos(blockId: firstBlock.id, utf16Offset: caretOffset),
      ),
    );
  }

  bool toggleTaskCheckbox(int blockId) {
    final idx = indexOfBlock(blockId);
    if (idx < 0) {
      return false;
    }
    final block = _blocks[idx];
    if (!block.isTaskItem) {
      return false;
    }
    final start = block.metadata.taskBracketStartUtf16;
    final end = block.metadata.taskBracketEndUtf16;
    if (start < 0 || end > block.source.length || end - start != 3) {
      return false;
    }
    final replacement = block.metadata.taskChecked! ? '[ ]' : '[x]';
    final updatedSource =
        block.source.substring(0, start) +
        replacement +
        block.source.substring(end);
    final parsed = MarkdownBlockParser.parseSingleBlock(updatedSource);
    final updatedBlock = BlockNode(
      id: block.id,
      revision: _nextRevision++,
      kind: parsed.kind,
      source: updatedSource,
      separatorAfter: block.separatorAfter,
      metadata: parsed.metadata,
      inlineNodes: parsed.inlineNodes,
    );
    _applyPatch(
      startIndex: idx,
      removeCount: 1,
      insertBlocks: <BlockNode>[updatedBlock],
      afterSelection: _selection,
    );
    return true;
  }

  bool updateTableCell(int blockId, int rowIndex, int colIndex, String value) {
    final idx = indexOfBlock(blockId);
    if (idx < 0) {
      return false;
    }
    final block = _blocks[idx];
    if (block.kind != BlockKind.table) {
      return false;
    }
    final rows = block.metadata.tableRows.map(List<String>.of).toList();
    if (rowIndex < 0 || rowIndex >= rows.length) {
      return false;
    }
    final targetRow = rows[rowIndex];
    while (targetRow.length <= colIndex) {
      targetRow.add('');
    }
    targetRow[colIndex] = value;

    final colCount = rows.fold<int>(
      block.metadata.tableAlignments.length,
      (acc, r) => r.length > acc ? r.length : acc,
    );
    final alignments = List<TableAlign>.generate(
      colCount,
      (i) => i < block.metadata.tableAlignments.length
          ? block.metadata.tableAlignments[i]
          : TableAlign.none,
    );

    final serialized = MarkdownBlockParser.serializeTable(rows, alignments);
    final parsed = MarkdownBlockParser.parseSingleBlock(serialized);
    final updatedBlock = BlockNode(
      id: block.id,
      revision: _nextRevision++,
      kind: parsed.kind,
      source: serialized,
      separatorAfter: block.separatorAfter,
      metadata: parsed.metadata,
      inlineNodes: parsed.inlineNodes,
    );
    _applyPatch(
      startIndex: idx,
      removeCount: 1,
      insertBlocks: <BlockNode>[updatedBlock],
      afterSelection: _selection,
    );
    return true;
  }

  bool undo() {
    if (_undoStack.isEmpty) {
      return false;
    }
    _editRevision++;
    final patch = _undoStack.removeLast();
    _blocks.replaceRange(
      patch.startIndex,
      patch.startIndex + patch.newBlocks.length,
      patch.oldBlocks,
    );
    _rebuildIndex();
    _selection = patch.beforeSelection;
    _redoStack.add(patch);
    return true;
  }

  bool redo() {
    if (_redoStack.isEmpty) {
      return false;
    }
    _editRevision++;
    final patch = _redoStack.removeLast();
    _blocks.replaceRange(
      patch.startIndex,
      patch.startIndex + patch.oldBlocks.length,
      patch.newBlocks,
    );
    _rebuildIndex();
    _selection = patch.afterSelection;
    _undoStack.add(patch);
    return true;
  }

  void _applyPatch({
    required int startIndex,
    required int removeCount,
    required List<BlockNode> insertBlocks,
    required DocSelection afterSelection,
    int? coalesceBlockId,
    int timestampMs = 0,
  }) {
    final beforeSelection = _selection;
    _editRevision++;
    final removed = _blocks.sublist(startIndex, startIndex + removeCount);
    _blocks.replaceRange(startIndex, startIndex + removeCount, insertBlocks);
    if (removeCount == 1 &&
        insertBlocks.length == 1 &&
        removed.first.id == insertBlocks.first.id) {
      // Paths for ordinary input keep the index and all untouched chunks.
      if (_snapshot case final previous?) {
        final i = startIndex ~/ _chunkSize;
        final parts = List.of(previous._parts, growable: false);
        final source = List.of(parts[i]._lines, growable: false);
        source[startIndex % _chunkSize] = insertBlocks.single.source;
        parts[i] = _MarkdownPart(source);
        _snapshot = MarkdownSnapshot._(_frontmatter, parts);
      }
    } else {
      _rebuildIndex();
    }
    _selection = afterSelection;
    _redoStack.clear();

    if (coalesceBlockId != null &&
        _undoStack.isNotEmpty &&
        _undoStack.last.coalesceBlockId == coalesceBlockId &&
        _undoStack.last.startIndex == startIndex &&
        _undoStack.last.oldBlocks.length == 1 &&
        insertBlocks.length == 1 &&
        (timestampMs == 0 ||
            (timestampMs - _undoStack.last.timestampMs).abs() < 600)) {
      final prev = _undoStack.removeLast();
      _undoStack.add(
        _UndoPatch(
          startIndex: startIndex,
          oldBlocks: prev.oldBlocks,
          newBlocks: insertBlocks,
          beforeSelection: prev.beforeSelection,
          afterSelection: afterSelection,
          coalesceBlockId: coalesceBlockId,
          timestampMs: timestampMs,
        ),
      );
      return;
    }

    _undoStack.add(
      _UndoPatch(
        startIndex: startIndex,
        oldBlocks: removed,
        newBlocks: insertBlocks,
        beforeSelection: beforeSelection,
        afterSelection: afterSelection,
        coalesceBlockId: coalesceBlockId,
        timestampMs: timestampMs,
      ),
    );
  }

  void _collapseLastTwoUndoEntries() {
    if (_undoStack.length < 2) {
      return;
    }
    final second = _undoStack.removeLast();
    final first = _undoStack.removeLast();
    if (first.startIndex == second.startIndex &&
        first.newBlocks.length == second.oldBlocks.length) {
      _undoStack.add(
        _UndoPatch(
          startIndex: first.startIndex,
          oldBlocks: first.oldBlocks,
          newBlocks: second.newBlocks,
          beforeSelection: first.beforeSelection,
          afterSelection: second.afterSelection,
        ),
      );
    } else {
      _undoStack.add(first);
      _undoStack.add(second);
    }
  }

  void _rebuildIndex() {
    _snapshot = null;
    _idToIndex.clear();
    for (var i = 0; i < _blocks.length; i++) {
      _idToIndex[_blocks[i].id] = i;
    }
  }
}
