import 'document_model.dart';

/// Intermediate parsed block descriptor before `BlockId` / `revision` assignment.
class ParsedBlock {
  const ParsedBlock({
    required this.kind,
    required this.source,
    required this.metadata,
    required this.inlineNodes,
  });

  final BlockKind kind;
  final String source;
  final BlockMetadata metadata;
  final List<InlineNode> inlineNodes;
}

/// Output of parsing an entire Markdown document into frontmatter + blocks.
class ParsedDocument {
  const ParsedDocument({required this.frontmatter, required this.blocks});

  final FrontmatterData? frontmatter;
  final List<ParsedBlock> blocks;
}

/// Pure-Dart incremental Markdown block & inline parser matching the shared
/// `fixtures/kb_live_preview` schema v1 Rust <-> Dart parity contract.
abstract final class MarkdownBlockParser {
  static final RegExp _headingRegex = RegExp(r'^(#{1,6})(?:[ \t]+|$)');
  static final RegExp _taskListRegex = RegExp(
    r'^([ \t]*)([-*+])[ \t]+\[([ xX])\](?:[ \t]+|$)',
  );
  static final RegExp _listItemRegex = RegExp(
    r'^([ \t]*)([-*+]|\d+[.)])(?:[ \t]+|$)',
  );
  static final RegExp _thematicBreakRegex = RegExp(
    r'^[ \t]*([-*_])(?:[ \t]*\1){2,}[ \t]*$',
  );
  static final RegExp _calloutHeaderRegex = RegExp(
    r'^([ \t]*>[ \t]*)(\[![A-Za-z0-9_-]+\][+-]?)(?:([ \t]+)(.*))?$',
  );
  static final RegExp _fenceOpenRegex = RegExp(
    r'^[ \t]{0,3}(`{3,}|~{3,})(.*)$',
  );
  static final RegExp _tableSepRegex = RegExp(
    r'^[ \t]*\|?[ \t]*:?-{3,}:?[ \t]*(?:\|[ \t]*:?-{3,}:?[ \t]*)*\|?[ \t]*$',
  );
  static final RegExp _standaloneEmbedRegex = RegExp(
    r'^[ \t]*!\[\[([^\[\]\n]+)\]\][ \t]*$',
  );
  static final RegExp _imageExtRegex = RegExp(
    r'\.(png|jpe?g|gif|webp|svg|avif|bmp|ico)$',
    caseSensitive: false,
  );

  // Most lines are blank or ordinary text. Keep them off the block-regex
  // path, but retain any potential GFM table header for look-ahead below.
  static final RegExp _blockStart = RegExp(r'^[#>!`~$*+_0-9-]');
  static ParsedBlock _paragraph(String source) => ParsedBlock(
    kind: BlockKind.paragraph,
    source: source,
    metadata: const BlockMetadata(),
    inlineNodes: parseInlineNodes(source),
  );

  /// Parses a full Markdown document into isolated YAML frontmatter and
  /// `'\n'`-separated body blocks matching `fixtures/kb_live_preview` schema v1.
  /// Only a complete note may have metadata. Horizontal rules delimiting
  /// pasted body text must stay in the body, even on the first pasted line.
  static ParsedDocument parseDocument(
    String markdown, {
    bool allowFrontmatter = true,
  }) {
    final normalized = markdown.replaceAll('\r\n', '\n');
    final lines = normalized.split('\n');
    var lineIdx = 0;
    FrontmatterData? frontmatter;

    // 1. YAML Frontmatter isolation: line 0 is `---` (optional trailing spaces/tabs),
    //    closing delimiter line is `---` or `...`.
    if (allowFrontmatter && lines.isNotEmpty && _isFrontmatterOpen(lines[0])) {
      var closingIdx = -1;
      for (var i = 1; i < lines.length; i++) {
        final trimmed = lines[i].trimRight();
        if (trimmed == '---' || trimmed == '...') {
          closingIdx = i;
          break;
        }
      }
      if (closingIdx > 0) {
        final raw = lines.sublist(0, closingIdx + 1).join('\n');
        final yamlLines = lines.sublist(1, closingIdx);
        final yaml = yamlLines.join('\n');
        final trailingNewline = closingIdx + 1 < lines.length;
        frontmatter = FrontmatterData(
          raw: raw,
          yaml: yaml,
          lineCount: closingIdx + 1,
          fields: _parseFrontmatterFields(yamlLines),
          trailingNewline: trailingNewline,
        );
        lineIdx = closingIdx + 1;
      }
    }

    final blocks = <ParsedBlock>[];
    while (lineIdx < lines.length) {
      final firstText = lines[lineIdx];

      final leading = firstText.trimLeft();
      if (leading.isEmpty ||
          (!_blockStart.hasMatch(leading) && !firstText.contains('|'))) {
        blocks.add(_paragraph(firstText));
        lineIdx += 1;
        continue;
      }

      final startLine = lineIdx;

      // 2. Fenced code block or Mermaid block (``` or ~~~).
      final fenceMatch = _fenceOpenRegex.firstMatch(firstText);
      if (fenceMatch != null) {
        final fence = fenceMatch.group(1)!;
        final fenceChar = fence[0];
        final fenceLen = fence.length;
        lineIdx += 1;
        while (lineIdx < lines.length) {
          if (_isClosingFence(lines[lineIdx].trim(), fenceChar, fenceLen)) {
            lineIdx += 1;
            break;
          }
          lineIdx += 1;
        }
        final src = lines.sublist(startLine, lineIdx).join('\n');
        blocks.add(parseSingleBlock(src));
        continue;
      }

      // 3. Block math (`$$...$$` single-line or multi-line).
      final trimmedFirst = firstText.trim();
      if (trimmedFirst.startsWith(r'$$')) {
        if (trimmedFirst.length >= 4 && trimmedFirst.endsWith(r'$$')) {
          lineIdx += 1;
        } else {
          lineIdx += 1;
          while (lineIdx < lines.length) {
            if (lines[lineIdx].trim().endsWith(r'$$')) {
              lineIdx += 1;
              break;
            }
            lineIdx += 1;
          }
        }
        final src = lines.sublist(startLine, lineIdx).join('\n');
        blocks.add(parseSingleBlock(src));
        continue;
      }

      // 4. GFM Table (header row + separator row + optional body rows).
      if (lineIdx + 1 < lines.length &&
          firstText.contains('|') &&
          _tableSepRegex.hasMatch(lines[lineIdx + 1])) {
        lineIdx += 2;
        while (lineIdx < lines.length &&
            lines[lineIdx].trim().isNotEmpty &&
            lines[lineIdx].contains('|')) {
          lineIdx += 1;
        }
        final src = lines.sublist(startLine, lineIdx).join('\n');
        blocks.add(parseSingleBlock(src));
        continue;
      }

      // 5. Callout (`> [!type]+/- title`) + contiguous `>` lines.
      if (_calloutHeaderRegex.hasMatch(firstText)) {
        lineIdx += 1;
        while (lineIdx < lines.length &&
            lines[lineIdx].trimLeft().startsWith('>')) {
          lineIdx += 1;
        }
        final src = lines.sublist(startLine, lineIdx).join('\n');
        blocks.add(parseSingleBlock(src));
        continue;
      }

      // 6. Blockquote (`> ...`) contiguous `>` lines (not starting a callout).
      if (firstText.trimLeft().startsWith('>')) {
        lineIdx += 1;
        while (lineIdx < lines.length &&
            lines[lineIdx].trimLeft().startsWith('>') &&
            !_calloutHeaderRegex.hasMatch(lines[lineIdx])) {
          lineIdx += 1;
        }
        final src = lines.sublist(startLine, lineIdx).join('\n');
        blocks.add(parseSingleBlock(src));
        continue;
      }

      // 7. All single-line blocks (heading, thematic_break, list_item, embed_block, paragraph).
      lineIdx += 1;
      blocks.add(parseSingleBlock(firstText));
    }

    return ParsedDocument(frontmatter: frontmatter, blocks: blocks);
  }

  /// Incrementally parses a single block's [source] string into kind, metadata,
  /// and inline AST nodes.
  static ParsedBlock parseSingleBlock(String source) {
    if (!source.contains('\n') &&
        !source.contains('|') &&
        !_blockStart.hasMatch(source.trimLeft())) {
      return _paragraph(source);
    }
    final lines = source.split('\n');
    final firstLine = lines.isEmpty ? '' : lines.first;

    // Fenced code / Mermaid.
    final fenceMatch = _fenceOpenRegex.firstMatch(firstLine);
    if (fenceMatch != null) {
      final fence = fenceMatch.group(1)!;
      final fenceChar = fence[0];
      final fenceLen = fence.length;
      final info = fenceMatch.group(2)!.trim();
      final lang = info.isEmpty ? '' : info.split(RegExp(r'\s+')).first;
      final closed =
          lines.length >= 2 &&
          _isClosingFence(lines.last.trim(), fenceChar, fenceLen);
      final isMermaid = lang.toLowerCase() == 'mermaid';
      return ParsedBlock(
        kind: isMermaid ? BlockKind.mermaidBlock : BlockKind.codeFence,
        source: source,
        metadata: BlockMetadata(
          codeLang: lang,
          fenceChar: fenceChar,
          fenceLength: fenceLen,
          fenceClosed: closed,
        ),
        inlineNodes: const <InlineNode>[],
      );
    }

    // Block Math.
    final trimmedFirst = firstLine.trim();
    if (trimmedFirst.startsWith(r'$$')) {
      final singleLineClosed =
          lines.length == 1 &&
          trimmedFirst.length >= 4 &&
          trimmedFirst.endsWith(r'$$');
      final multiLineClosed =
          lines.length >= 2 && lines.last.trim().endsWith(r'$$');
      return ParsedBlock(
        kind: BlockKind.mathBlock,
        source: source,
        metadata: BlockMetadata(
          fenceClosed: singleLineClosed || multiLineClosed,
        ),
        inlineNodes: const <InlineNode>[],
      );
    }

    // GFM Table.
    if (lines.length >= 2 &&
        firstLine.contains('|') &&
        _tableSepRegex.hasMatch(lines[1])) {
      final alignments = _parseTableAlignments(lines[1]);
      final headerCells = _scanTableRowCellRanges(source, 0, firstLine.length);
      final rows = <List<String>>[
        headerCells.map((c) => c.unescapedText).toList(),
      ];
      final headerRanges = headerCells.map((c) => c.trimmedRange).toList();
      final line1Start = firstLine.length + 1;
      final line1End = line1Start + lines[1].length;
      final delimiterRange = SourceRange(line1Start, line1End);

      final inlineNodes = <InlineNode>[];
      // Parse inline nodes in header cells (if any).
      for (final cell in headerCells) {
        if (!cell.trimmedRange.isEmpty) {
          inlineNodes.addAll(
            parseInlineNodes(
              source,
              startOffset: cell.trimmedRange.start,
              endOffset: cell.trimmedRange.end,
              inTableCell: true,
            ),
          );
        }
      }

      var lineOffset = line1End + 1;
      for (var i = 2; i < lines.length; i++) {
        final line = lines[i];
        if (line.trim().isNotEmpty) {
          final cells = _scanTableRowCellRanges(
            source,
            lineOffset,
            lineOffset + line.length,
          );
          rows.add(cells.map((c) => c.unescapedText).toList());
          for (final cell in cells) {
            if (!cell.trimmedRange.isEmpty) {
              inlineNodes.addAll(
                parseInlineNodes(
                  source,
                  startOffset: cell.trimmedRange.start,
                  endOffset: cell.trimmedRange.end,
                  inTableCell: true,
                ),
              );
            }
          }
        }
        lineOffset += line.length + 1;
      }

      return ParsedBlock(
        kind: BlockKind.table,
        source: source,
        metadata: BlockMetadata(
          tableRows: rows,
          tableAlignments: alignments,
          tableHeaderCellRanges: headerRanges,
          tableDelimiterRange: delimiterRange,
        ),
        inlineNodes: inlineNodes,
      );
    }

    // Callout.
    final calloutMatch = _calloutHeaderRegex.firstMatch(firstLine);
    if (calloutMatch != null) {
      final quotePrefix = calloutMatch.group(1)!;
      final headerTag = calloutMatch.group(2)!;
      final spaceAfterTag = calloutMatch.group(3) ?? '';
      final rawTitle = calloutMatch.group(4) ?? '';

      final typeMatch = RegExp(
        r'^\[!([A-Za-z0-9_-]+)\]([+-])?$',
      ).firstMatch(headerTag);
      final type = (typeMatch?.group(1) ?? 'note').toLowerCase();
      final fold = typeMatch?.group(2);
      final headerStart = quotePrefix.length;
      final headerEnd = headerStart + headerTag.length;
      final titleStart = headerEnd + spaceAfterTag.length;
      final titleEnd = firstLine.length;

      return ParsedBlock(
        kind: BlockKind.callout,
        source: source,
        metadata: BlockMetadata(
          calloutType: type,
          calloutTitle: rawTitle.trim().isEmpty
              ? type.toUpperCase()
              : rawTitle.trim(),
          calloutFold: fold,
          prefixEndUtf16: quotePrefix.length,
          calloutHeaderStartUtf16: headerStart,
          calloutHeaderEndUtf16: headerEnd,
          calloutTitleStartUtf16: titleStart,
          calloutTitleEndUtf16: titleEnd,
          quoteDepth: 1,
        ),
        inlineNodes: _parseQuotedInlineNodes(source, startLine: 1),
      );
    }

    // Blockquote.
    if (firstLine.trimLeft().startsWith('>')) {
      final (depth, prefixEnd) = quotePrefixInfoForLine(firstLine);
      return ParsedBlock(
        kind: BlockKind.blockquote,
        source: source,
        metadata: BlockMetadata(quoteDepth: depth, prefixEndUtf16: prefixEnd),
        inlineNodes: _parseQuotedInlineNodes(source, startLine: 0),
      );
    }

    // Single-line blocks.
    if (lines.length == 1) {
      // Heading.
      final headingMatch = _headingRegex.firstMatch(firstLine);
      if (headingMatch != null) {
        final level = headingMatch.group(1)!.length;
        final prefixEnd = headingMatch.end;
        return ParsedBlock(
          kind: BlockKind.heading,
          source: source,
          metadata: BlockMetadata(
            headingLevel: level,
            prefixEndUtf16: prefixEnd,
          ),
          inlineNodes: parseInlineNodes(source, startOffset: prefixEnd),
        );
      }

      // Thematic break.
      if (_thematicBreakRegex.hasMatch(firstLine)) {
        return ParsedBlock(
          kind: BlockKind.thematicBreak,
          source: source,
          metadata: const BlockMetadata(),
          inlineNodes: const <InlineNode>[],
        );
      }

      // Task list item (`kind: list_item`, `taskChecked != null`).
      final taskMatch = _taskListRegex.firstMatch(firstLine);
      if (taskMatch != null) {
        final indentStr = taskMatch.group(1)!;
        final marker = taskMatch.group(2)!;
        final checkChar = taskMatch.group(3)!;
        final bracketStart = firstLine.indexOf('[', indentStr.length);
        final bracketEnd = bracketStart + 3;
        final prefixEnd = taskMatch.end;
        return ParsedBlock(
          kind: BlockKind.listItem,
          source: source,
          metadata: BlockMetadata(
            indent: indentStr.length,
            listMarker: marker,
            markerEndUtf16: bracketEnd,
            taskChecked: checkChar == 'x' || checkChar == 'X',
            taskBracketStartUtf16: bracketStart,
            taskBracketEndUtf16: bracketEnd,
            prefixEndUtf16: prefixEnd,
          ),
          inlineNodes: parseInlineNodes(source, startOffset: prefixEnd),
        );
      }

      // Unordered / ordered list item.
      final listMatch = _listItemRegex.firstMatch(firstLine);
      if (listMatch != null) {
        final indentStr = listMatch.group(1)!;
        final marker = listMatch.group(2)!;
        final isOrdered = marker.endsWith('.') || marker.endsWith(')');
        final markerEnd = indentStr.length + marker.length;
        final prefixEnd = listMatch.end;
        return ParsedBlock(
          kind: BlockKind.listItem,
          source: source,
          metadata: BlockMetadata(
            indent: indentStr.length,
            listMarker: marker,
            listOrdered: isOrdered,
            markerEndUtf16: markerEnd,
            prefixEndUtf16: prefixEnd,
          ),
          inlineNodes: parseInlineNodes(source, startOffset: prefixEnd),
        );
      }

      // Standalone embed (`![[target]]` / `![[target|alias]]`).
      final embedMatch = _standaloneEmbedRegex.firstMatch(firstLine);
      if (embedMatch != null) {
        final openIdx = firstLine.indexOf('![[');
        final closeIdx = firstLine.lastIndexOf(']]');
        final innerStart = openIdx + 3;
        final inner = firstLine.substring(innerStart, closeIdx);
        final pipeIdx = inner.indexOf('|');
        final target = pipeIdx >= 0 ? inner.substring(0, pipeIdx) : inner;
        final alias = pipeIdx >= 0 ? inner.substring(pipeIdx + 1) : null;
        final pipeRange = pipeIdx >= 0
            ? SourceRange(innerStart + pipeIdx, innerStart + pipeIdx + 1)
            : null;
        return ParsedBlock(
          kind: BlockKind.embedBlock,
          source: source,
          metadata: BlockMetadata(
            embedTarget: target,
            embedAlias: alias,
            embedPipeRange: pipeRange,
            isImageEmbed: isImageTarget(target),
          ),
          inlineNodes: const <InlineNode>[],
        );
      }
    }

    return _paragraph(source);
  }

  // Only these characters can begin an inline construct. Skip stretches of
  // ordinary prose in the VM instead of checking every rule at every offset.
  static final _opener = RegExp(r'[\x5c\x60$!\[h*~=_#]');

  /// Parses inline syntax nodes inside `[startOffset, endOffset)` of [source].
  static List<InlineNode> parseInlineNodes(
    String source, {
    int startOffset = 0,
    int? endOffset,
    bool inTableCell = false,
  }) {
    final end = endOffset ?? source.length;
    if (startOffset >= end) {
      return const <InlineNode>[];
    }
    final nodes = <InlineNode>[];
    var i = startOffset;

    while (i < end) {
      i = source.indexOf(_opener, i);
      if (i < 0 || i >= end) break;
      final cu = source.codeUnitAt(i);

      // 1. Backslash escape (`\*`, `\|`, `\[`, etc.).
      if (cu == 0x5C /* \ */ && i + 1 < end) {
        final next = source.codeUnitAt(i + 1);
        if (_isEscapablePunctuation(next)) {
          nodes.add(
            InlineNode(
              kind: InlineKind.escape,
              range: SourceRange(i, i + 2),
              contentRange: SourceRange(i + 1, i + 2),
            ),
          );
          i += 2;
          continue;
        }
      }

      // 2. Inline code (`` `...` ``).
      if (cu == 0x60 /* ` */ ) {
        var tickCount = 1;
        while (i + tickCount < end &&
            source.codeUnitAt(i + tickCount) == 0x60) {
          tickCount += 1;
        }
        final closeIdx = _findClosingBackticks(
          source,
          i + tickCount,
          end,
          tickCount,
        );
        if (closeIdx != -1) {
          nodes.add(
            InlineNode(
              kind: InlineKind.inlineCode,
              range: SourceRange(i, closeIdx + tickCount),
              contentRange: SourceRange(i + tickCount, closeIdx),
            ),
          );
          i = closeIdx + tickCount;
          continue;
        }
        i += tickCount;
        continue;
      }

      // 3. Inline math (`$...$`, excluding `$$` and currency like `$10 .. $20`).
      if (cu == 0x24 /* $ */ &&
          (i + 1 >= end || source.codeUnitAt(i + 1) != 0x24)) {
        final closeIdx = _findClosingInlineMath(source, i + 1, end);
        if (closeIdx != -1) {
          nodes.add(
            InlineNode(
              kind: InlineKind.mathInline,
              range: SourceRange(i, closeIdx + 1),
              contentRange: SourceRange(i + 1, closeIdx),
            ),
          );
          i = closeIdx + 1;
          continue;
        }
      }

      // 4. Inline Embed `![[target|alias]]`.
      if (cu == 0x21 /* ! */ &&
          i + 2 < end &&
          source.codeUnitAt(i + 1) == 0x5B &&
          source.codeUnitAt(i + 2) == 0x5B) {
        final closeIdx = _findDoubleBracketClose(source, i + 3, end);
        if (closeIdx != -1 && closeIdx > i + 3) {
          final parsedLink = _splitWikilinkInner(
            source,
            i + 3,
            closeIdx,
            inTableCell: inTableCell,
          );
          nodes.add(
            InlineNode(
              kind: InlineKind.embed,
              range: SourceRange(i, closeIdx + 2),
              contentRange: parsedLink.contentRange,
              target: parsedLink.target,
              alias: parsedLink.alias,
              pipeRange: parsedLink.pipeRange,
              isImageEmbed: isImageTarget(parsedLink.target),
            ),
          );
          i = closeIdx + 2;
          continue;
        }
      }

      // 5. Wikilink `[[target#heading#^block|alias]]` (and `\|` inside tables).
      if (cu == 0x5B /* [ */ &&
          i + 1 < end &&
          source.codeUnitAt(i + 1) == 0x5B) {
        final closeIdx = _findDoubleBracketClose(source, i + 2, end);
        if (closeIdx != -1 && closeIdx > i + 2) {
          final parsedLink = _splitWikilinkInner(
            source,
            i + 2,
            closeIdx,
            inTableCell: inTableCell,
          );
          nodes.add(
            InlineNode(
              kind: InlineKind.wikilink,
              range: SourceRange(i, closeIdx + 2),
              contentRange: parsedLink.contentRange,
              target: parsedLink.target,
              alias: parsedLink.alias,
              pipeRange: parsedLink.pipeRange,
            ),
          );
          i = closeIdx + 2;
          continue;
        }
      }

      // 6. Standard Markdown link `[text](url)`.
      if (cu == 0x5B /* [ */ ) {
        final linkResult = _tryParseMarkdownLink(source, i, end);
        if (linkResult != null) {
          nodes.add(linkResult);
          i = linkResult.range.end;
          continue;
        }
      }

      // 7. Bare URL (`https://...` / `http://...`).
      if (cu == 0x68 /* h */ &&
          (source.startsWith('https://', i) ||
              source.startsWith('http://', i))) {
        final urlEnd = _scanBareUrlEnd(source, i, end);
        if (urlEnd > i + 8) {
          final url = source.substring(i, urlEnd);
          nodes.add(
            InlineNode(
              kind: InlineKind.bareUrl,
              range: SourceRange(i, urlEnd),
              contentRange: SourceRange(i, urlEnd),
              target: url,
            ),
          );
          i = urlEnd;
          continue;
        }
      }

      // 8. Bold `**...**`.
      if (cu == 0x2A /* * */ &&
          i + 1 < end &&
          source.codeUnitAt(i + 1) == 0x2A) {
        final closeIdx = _findClosingDoubleDelimiter(source, i + 2, end, 0x2A);
        if (closeIdx != -1 && closeIdx > i + 2) {
          final children = parseInlineNodes(
            source,
            startOffset: i + 2,
            endOffset: closeIdx,
            inTableCell: inTableCell,
          );
          nodes.add(
            InlineNode(
              kind: InlineKind.bold,
              range: SourceRange(i, closeIdx + 2),
              contentRange: SourceRange(i + 2, closeIdx),
              children: children,
            ),
          );
          i = closeIdx + 2;
          continue;
        }
      }

      // 9. Strikethrough `~~...~~`.
      if (cu == 0x7E /* ~ */ &&
          i + 1 < end &&
          source.codeUnitAt(i + 1) == 0x7E) {
        final closeIdx = _findClosingDoubleDelimiter(source, i + 2, end, 0x7E);
        if (closeIdx != -1 && closeIdx > i + 2) {
          final children = parseInlineNodes(
            source,
            startOffset: i + 2,
            endOffset: closeIdx,
            inTableCell: inTableCell,
          );
          nodes.add(
            InlineNode(
              kind: InlineKind.strikethrough,
              range: SourceRange(i, closeIdx + 2),
              contentRange: SourceRange(i + 2, closeIdx),
              children: children,
            ),
          );
          i = closeIdx + 2;
          continue;
        }
      }

      // 10. Highlight `==...==`.
      if (cu == 0x3D /* = */ &&
          i + 1 < end &&
          source.codeUnitAt(i + 1) == 0x3D) {
        final closeIdx = _findClosingDoubleDelimiter(source, i + 2, end, 0x3D);
        if (closeIdx != -1 && closeIdx > i + 2) {
          final children = parseInlineNodes(
            source,
            startOffset: i + 2,
            endOffset: closeIdx,
            inTableCell: inTableCell,
          );
          nodes.add(
            InlineNode(
              kind: InlineKind.highlight,
              range: SourceRange(i, closeIdx + 2),
              contentRange: SourceRange(i + 2, closeIdx),
              children: children,
            ),
          );
          i = closeIdx + 2;
          continue;
        }
      }

      // 11. Italic `*...*` or `_..._`.
      if (cu == 0x2A /* * */ || cu == 0x5F /* _ */ ) {
        final validUnderscoreStart =
            cu != 0x5F ||
            i == startOffset ||
            !_isWordChar(source.codeUnitAt(i - 1));
        if (validUnderscoreStart) {
          final closeIdx = _findClosingSingleDelimiter(source, i + 1, end, cu);
          if (closeIdx != -1 && closeIdx > i + 1) {
            final children = parseInlineNodes(
              source,
              startOffset: i + 1,
              endOffset: closeIdx,
              inTableCell: inTableCell,
            );
            nodes.add(
              InlineNode(
                kind: InlineKind.italic,
                range: SourceRange(i, closeIdx + 1),
                contentRange: SourceRange(i + 1, closeIdx),
                children: children,
              ),
            );
            i = closeIdx + 1;
            continue;
          }
        }
      }

      // 12. Nested `#tag/subtag` (excluding URL fragments & pure digits).
      if (cu == 0x23 /* # */ ) {
        final atBoundary =
            i == startOffset || _isTagBoundaryBefore(source.codeUnitAt(i - 1));
        if (atBoundary) {
          final tagEnd = _scanTagEnd(source, i + 1, end);
          if (tagEnd > i + 1) {
            final tagName = source.substring(i + 1, tagEnd);
            if (_isValidTagName(tagName)) {
              nodes.add(
                InlineNode(
                  kind: InlineKind.tag,
                  range: SourceRange(i, tagEnd),
                  contentRange: SourceRange(i, tagEnd),
                  target: tagName,
                ),
              );
              i = tagEnd;
              continue;
            }
          }
        }
      }

      i += 1;
    }

    return nodes;
  }

  static bool isImageTarget(String target) => _imageExtRegex.hasMatch(target);

  /// Serializes GFM table rows and alignments back into valid pipe Markdown.
  static String serializeTable(
    List<List<String>> rows,
    List<TableAlign> alignments,
  ) {
    if (rows.isEmpty) {
      return '';
    }
    final colCount = alignments.length;
    String formatRow(List<String> cells) {
      final padded = List<String>.generate(colCount, (c) {
        final raw = c < cells.length ? cells[c] : '';
        return raw.replaceAll('|', r'\|');
      });
      return '| ${padded.join(' | ')} |';
    }

    final sepCells = alignments.map((a) {
      return switch (a) {
        TableAlign.left => ':---',
        TableAlign.center => ':---:',
        TableAlign.right => '---:',
        TableAlign.none => '---',
      };
    });

    final buf = StringBuffer()
      ..writeln(formatRow(rows.first))
      ..write('| ${sepCells.join(' | ')} |');
    for (var r = 1; r < rows.length; r++) {
      buf
        ..writeln()
        ..write(formatRow(rows[r]));
    }
    return buf.toString();
  }

  /// Extracts `(depth, prefixEndUtf16)` for a blockquote/callout line.
  static (int, int) quotePrefixInfoForLine(String line) {
    var i = 0;
    var depth = 0;
    while (i < line.length) {
      final ch = line[i];
      if (ch == ' ' || ch == '\t') {
        i += 1;
      } else if (ch == '>') {
        depth += 1;
        i += 1;
        if (i < line.length && line[i] == ' ') {
          i += 1;
        }
      } else {
        break;
      }
    }
    return (depth == 0 ? 1 : depth, i);
  }

  static bool _isFrontmatterOpen(String line) {
    final trimmed = line.trimRight();
    return trimmed == '---';
  }

  static bool _isClosingFence(String trimmed, String char, int minLen) {
    if (trimmed.length < minLen) {
      return false;
    }
    for (var i = 0; i < trimmed.length; i++) {
      if (trimmed[i] != char) {
        return false;
      }
    }
    return true;
  }

  static Map<String, String> _parseFrontmatterFields(List<String> lines) {
    final fields = <String, String>{};
    for (final line in lines) {
      final colon = line.indexOf(':');
      if (colon > 0 && !line.startsWith(' ') && !line.startsWith('\t')) {
        final key = line.substring(0, colon).trim();
        final value = line.substring(colon + 1).trim();
        if (key.isNotEmpty) {
          fields[key] = value;
        }
      }
    }
    return fields;
  }

  static List<InlineNode> _parseQuotedInlineNodes(
    String source, {
    required int startLine,
  }) {
    final nodes = <InlineNode>[];
    var offset = 0;
    final lines = source.split('\n');
    for (var lineNo = 0; lineNo < lines.length; lineNo++) {
      final line = lines[lineNo];
      if (lineNo >= startLine) {
        final (_, prefixLen) = quotePrefixInfoForLine(line);
        nodes.addAll(
          parseInlineNodes(
            source,
            startOffset: offset + prefixLen,
            endOffset: offset + line.length,
          ),
        );
      }
      offset += line.length + 1;
    }
    return nodes;
  }

  static List<TableAlign> _parseTableAlignments(String sepLine) {
    final rawCells = _scanTableRowCellRanges(sepLine, 0, sepLine.length);
    return rawCells.map((cell) {
      final t = cell.unescapedText.trim();
      final left = t.startsWith(':');
      final right = t.endsWith(':');
      if (left && right) {
        return TableAlign.center;
      }
      if (left) {
        return TableAlign.left;
      }
      if (right) {
        return TableAlign.right;
      }
      return TableAlign.none;
    }).toList();
  }

  /// Scans cells in a GFM table row within `[lineStart, lineEnd)` of [source],
  /// returning exact trimmed ranges and unescaped display values while honoring
  /// escaped `\|` and inline code spans.
  static List<({SourceRange trimmedRange, String unescapedText})>
  _scanTableRowCellRanges(String source, int lineStart, int lineEnd) {
    var start = lineStart;
    var end = lineEnd;
    while (start < end &&
        (source.codeUnitAt(start) == 0x20 ||
            source.codeUnitAt(start) == 0x09)) {
      start += 1;
    }
    while (end > start &&
        (source.codeUnitAt(end - 1) == 0x20 ||
            source.codeUnitAt(end - 1) == 0x09)) {
      end -= 1;
    }
    if (start < end && source.codeUnitAt(start) == 0x7C /* | */ ) {
      start += 1;
    }
    if (end > start &&
        source.codeUnitAt(end - 1) == 0x7C &&
        (end - 2 < start || source.codeUnitAt(end - 2) != 0x5C)) {
      end -= 1;
    }

    final cells = <({SourceRange trimmedRange, String unescapedText})>[];
    var cellStart = start;
    var i = start;
    var inBacktick = false;

    void flushCell(int cellEnd) {
      var ts = cellStart;
      var te = cellEnd;
      while (ts < te &&
          (source.codeUnitAt(ts) == 0x20 || source.codeUnitAt(ts) == 0x09)) {
        ts += 1;
      }
      while (te > ts &&
          (source.codeUnitAt(te - 1) == 0x20 ||
              source.codeUnitAt(te - 1) == 0x09)) {
        te -= 1;
      }
      final raw = source.substring(ts, te);
      final unescaped = raw.replaceAll(r'\|', '|');
      cells.add((trimmedRange: SourceRange(ts, te), unescapedText: unescaped));
    }

    while (i < end) {
      final cu = source.codeUnitAt(i);
      if (cu == 0x60 /* ` */ ) {
        inBacktick = !inBacktick;
        i += 1;
        continue;
      }
      if (!inBacktick &&
          cu == 0x5C /* \ */ &&
          i + 1 < end &&
          source.codeUnitAt(i + 1) == 0x7C) {
        i += 2;
        continue;
      }
      if (!inBacktick && cu == 0x7C /* | */ ) {
        flushCell(i);
        cellStart = i + 1;
      }
      i += 1;
    }
    flushCell(end);
    return cells;
  }

  static ({
    String target,
    String? alias,
    SourceRange contentRange,
    SourceRange? pipeRange,
  })
  _splitWikilinkInner(
    String source,
    int innerStart,
    int innerEnd, {
    required bool inTableCell,
  }) {
    // Inside GFM table cells, `\|` acts as the wikilink alias separator.
    if (inTableCell) {
      for (var i = innerStart; i < innerEnd; i++) {
        if (source.codeUnitAt(i) == 0x5C &&
            i + 1 < innerEnd &&
            source.codeUnitAt(i + 1) == 0x7C) {
          return (
            target: source.substring(innerStart, i),
            alias: source.substring(i + 2, innerEnd),
            contentRange: SourceRange(i + 2, innerEnd),
            pipeRange: SourceRange(i, i + 2),
          );
        }
        if (source.codeUnitAt(i) == 0x7C) {
          return (
            target: source.substring(innerStart, i),
            alias: source.substring(i + 1, innerEnd),
            contentRange: SourceRange(i + 1, innerEnd),
            pipeRange: SourceRange(i, i + 1),
          );
        }
      }
    } else {
      for (var i = innerStart; i < innerEnd; i++) {
        if (source.codeUnitAt(i) == 0x7C) {
          return (
            target: source.substring(innerStart, i),
            alias: source.substring(i + 1, innerEnd),
            contentRange: SourceRange(i + 1, innerEnd),
            pipeRange: SourceRange(i, i + 1),
          );
        }
      }
    }
    return (
      target: source.substring(innerStart, innerEnd),
      alias: null,
      contentRange: SourceRange(innerStart, innerEnd),
      pipeRange: null,
    );
  }

  static int _findClosingBackticks(String s, int from, int end, int count) {
    var i = from;
    while (i < end) {
      if (s.codeUnitAt(i) == 0x60) {
        var run = 1;
        while (i + run < end && s.codeUnitAt(i + run) == 0x60) {
          run += 1;
        }
        if (run == count) {
          return i;
        }
        i += run;
      } else {
        i += 1;
      }
    }
    return -1;
  }

  static int _findClosingInlineMath(String s, int from, int end) {
    if (from >= end ||
        s.codeUnitAt(from) == 0x20 ||
        s.codeUnitAt(from) == 0x09) {
      return -1;
    }
    for (var i = from; i < end; i++) {
      final cu = s.codeUnitAt(i);
      if (cu == 0x0A) {
        return -1;
      }
      if (cu == 0x5C && i + 1 < end) {
        i += 1;
        continue;
      }
      if (cu == 0x24 /* $ */ ) {
        if (i == from) {
          return -1;
        }
        // Reject space right before closing `$` (e.g. `$10 到 $20`).
        if (s.codeUnitAt(i - 1) == 0x20 || s.codeUnitAt(i - 1) == 0x09) {
          return -1;
        }
        // Reject closing `$` immediately followed by a digit (currency).
        if (i + 1 < end && _isDigit(s.codeUnitAt(i + 1))) {
          return -1;
        }
        return i;
      }
    }
    return -1;
  }

  static int _findDoubleBracketClose(String s, int from, int end) {
    for (var i = from; i + 1 < end; i++) {
      final cu = s.codeUnitAt(i);
      if (cu == 0x0A || cu == 0x5B) {
        return -1;
      }
      if (cu == 0x5D && s.codeUnitAt(i + 1) == 0x5D) {
        return i;
      }
    }
    return -1;
  }

  static InlineNode? _tryParseMarkdownLink(String s, int start, int end) {
    var i = start + 1;
    var depth = 0;
    var closeBracket = -1;
    while (i < end) {
      final cu = s.codeUnitAt(i);
      if (cu == 0x5C && i + 1 < end) {
        i += 2;
        continue;
      }
      if (cu == 0x0A) {
        return null;
      }
      if (cu == 0x5B) {
        depth += 1;
      } else if (cu == 0x5D) {
        if (depth == 0) {
          closeBracket = i;
          break;
        }
        depth -= 1;
      }
      i += 1;
    }
    if (closeBracket <= start + 1 ||
        closeBracket + 1 >= end ||
        s.codeUnitAt(closeBracket + 1) != 0x28 /* ( */ ) {
      return null;
    }
    var p = closeBracket + 2;
    var parenDepth = 0;
    var closeParen = -1;
    while (p < end) {
      final cu = s.codeUnitAt(p);
      if (cu == 0x5C && p + 1 < end) {
        p += 2;
        continue;
      }
      if (cu == 0x0A) {
        return null;
      }
      if (cu == 0x28) {
        parenDepth += 1;
      } else if (cu == 0x29) {
        if (parenDepth == 0) {
          closeParen = p;
          break;
        }
        parenDepth -= 1;
      }
      p += 1;
    }
    if (closeParen == -1) {
      return null;
    }
    final target = s.substring(closeBracket + 2, closeParen).trim();
    return InlineNode(
      kind: InlineKind.link,
      range: SourceRange(start, closeParen + 1),
      contentRange: SourceRange(start + 1, closeBracket),
      target: target,
    );
  }

  static int _scanBareUrlEnd(String s, int start, int end) {
    var i = start;
    while (i < end) {
      final cu = s.codeUnitAt(i);
      if (cu <= 0x20 ||
          cu >= 0x80 ||
          cu == 0x3C || // <
          cu == 0x3E || // >
          cu == 0x22 || // "
          cu == 0x27 || // '
          cu == 0x29 || // )
          cu == 0x5D) {
        break;
      }
      i += 1;
    }
    while (i > start) {
      final last = s.codeUnitAt(i - 1);
      if (last == 0x2E || last == 0x2C || last == 0x3B || last == 0x3A) {
        i -= 1;
      } else {
        break;
      }
    }
    return i;
  }

  static int _findClosingDoubleDelimiter(String s, int from, int end, int ch) {
    for (var i = from; i + 1 < end; i++) {
      final cu = s.codeUnitAt(i);
      if (cu == 0x5C && i + 1 < end) {
        i += 1;
        continue;
      }
      if (cu == 0x60) {
        final close = _findClosingBackticks(s, i + 1, end, 1);
        if (close != -1) {
          i = close;
          continue;
        }
      }
      if (cu == ch && s.codeUnitAt(i + 1) == ch) {
        return i;
      }
    }
    return -1;
  }

  static int _findClosingSingleDelimiter(String s, int from, int end, int ch) {
    for (var i = from; i < end; i++) {
      final cu = s.codeUnitAt(i);
      if (cu == 0x5C && i + 1 < end) {
        i += 1;
        continue;
      }
      if (cu == 0x60) {
        final close = _findClosingBackticks(s, i + 1, end, 1);
        if (close != -1) {
          i = close;
          continue;
        }
      }
      if (cu == ch) {
        if (ch == 0x2A && i + 1 < end && s.codeUnitAt(i + 1) == 0x2A) {
          i += 1;
          continue;
        }
        if (ch == 0x5F && i + 1 < end && _isWordChar(s.codeUnitAt(i + 1))) {
          continue;
        }
        return i;
      }
    }
    return -1;
  }

  static bool _isEscapablePunctuation(int cu) {
    return cu == 0x5C || // \
        cu == 0x2A || // *
        cu == 0x5F || // _
        cu == 0x60 || // `
        cu == 0x5B || // [
        cu == 0x5D || // ]
        cu == 0x28 || // (
        cu == 0x29 || // )
        cu == 0x23 || // #
        cu == 0x7E || // ~
        cu == 0x3D || // =
        cu == 0x24 || // $
        cu == 0x7C || // |
        cu == 0x3E || // >
        cu == 0x21; // !
  }

  static bool _isDigit(int cu) => cu >= 0x30 && cu <= 0x39;

  static bool _isWordChar(int cu) {
    return (cu >= 0x30 && cu <= 0x39) ||
        (cu >= 0x41 && cu <= 0x5A) ||
        (cu >= 0x61 && cu <= 0x7A) ||
        cu == 0x5F;
  }

  static bool _isWhitespace(int cu) =>
      cu == 0x20 || cu == 0x09 || cu == 0x0A || cu == 0x0D;

  static bool _isTagBoundaryBefore(int cu) {
    return _isWhitespace(cu) ||
        cu == 0x28 || // (
        cu == 0x2C || // ,
        cu == 0xFF0C || // ，
        cu == 0x3002 || // 。
        cu == 0x3001; // 、
  }

  static int _scanTagEnd(String s, int from, int end) {
    var i = from;
    while (i < end) {
      final cu = s.codeUnitAt(i);
      final ok =
          (cu >= 0x30 && cu <= 0x39) ||
          (cu >= 0x41 && cu <= 0x5A) ||
          (cu >= 0x61 && cu <= 0x7A) ||
          cu == 0x5F || // _
          cu == 0x2D || // -
          cu == 0x2F || // /
          (cu >= 0x4E00 && cu <= 0x9FFF) || // CJK Unified Ideographs
          (cu >= 0x3400 && cu <= 0x4DBF);
      if (!ok) {
        break;
      }
      i += 1;
    }
    while (i > from && s.codeUnitAt(i - 1) == 0x2F) {
      i -= 1;
    }
    return i;
  }

  static bool _isValidTagName(String name) {
    if (name.isEmpty || name.startsWith('/') || name.contains('//')) {
      return false;
    }
    var hasNonDigit = false;
    for (var i = 0; i < name.length; i++) {
      final cu = name.codeUnitAt(i);
      if (cu < 0x30 || cu > 0x39) {
        hasNonDigit = true;
        break;
      }
    }
    return hasNonDigit;
  }
}
